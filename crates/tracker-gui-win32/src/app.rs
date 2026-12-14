#![allow(unsafe_op_in_unsafe_fn)]

use std::mem;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::HDC;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    LVIF_TEXT, LVN_GETDISPINFOW, LVN_ITEMACTIVATE, NMLISTVIEW, NMLVDISPINFOW,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_UNAWARE, DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED,
    SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BN_CLICKED, CREATESTRUCTW, DefWindowProcW, DestroyWindow, DispatchMessageW, EN_CHANGE,
    GWLP_USERDATA, GetCursorPos, GetDlgCtrlID, GetMessageW, MB_ICONERROR, MB_OK, MSG, MessageBoxW,
    PostMessageW, PostQuitMessage, SetWindowLongPtrW, TranslateMessage, WM_APP, WM_CLOSE,
    WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WM_DESTROY, WM_LBUTTONDBLCLK,
    WM_NOTIFY, WM_RBUTTONUP, WM_SIZE,
};

use crate::settings_window::{open_settings, register_settings_window_class};
use crate::style;
use crate::window::{
    IDC_HEADER_CPU_LOAD, IDC_HEADER_CPU_TEMP, IDC_HEADER_CPU_THROTTLE, IDC_HEADER_RAM,
    IDC_PROCESS_LIST, IDC_SEARCH, IDC_SETTINGS_BUTTON, IDC_SORT_MEMORY, IDC_SORT_NAME,
    IDC_TERMINATE_PROCESS, create_controls, create_main_window, get_control_text, hide_main_window,
    register_main_window_class, selected_process_row, set_label_text, set_virtual_item_count,
    show_main_window, wide,
};
use tracker_core::error::{AppError, AppResult};
use tracker_core::model::{AppSettings, DisplayRow, SortColumn};
use tracker_core::process_list::{ProcessList, mib};
use tracker_platform::monitor::processes::terminate_process;
use tracker_platform::sampler::{Sampler, Snapshot};
use tracker_platform::startup::Startup;
use tracker_platform::tray::{TrayIcons, TrayReadings, WM_TRAYICON};
use tracker_platform::tray_menu::{CMD_EXIT_APP, CMD_OPEN_WINDOW, show_tray_context_menu};

/// Posted by the sampler thread with a boxed [`Snapshot`] in `lParam`.
const WM_APP_SNAPSHOT: u32 = WM_APP + 11;
/// Posted to the main window to quit (e.g. after restarting into the other
/// interface): same path as "Exit" in the tray menu.
pub(crate) const WM_APP_EXIT: u32 = WM_APP + 10;

/// The fixed-pixel layout predates DPI awareness: when the exe manifest
/// (embedded by GPUI) declares per-monitor awareness, let Windows scale this
/// thread's windows instead, as in the Win32-only build. GDI text stays
/// sharp with the GDI-scaled context (Windows 10 1809+).
fn use_system_dpi_scaling() {
    unsafe {
        if SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED).is_null() {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE);
        }
    }
}

pub(crate) struct AppState {
    pub(crate) settings: AppSettings,
    processes: ProcessList,
    /// Latest readings: header labels, tray icons and settings previews.
    pub(crate) readings: TrayReadings,
    /// Background sampling (one tokio task per reading); started with the
    /// window, it posts a [`WM_APP_SNAPSHOT`] every refresh interval.
    sampler: Option<Sampler>,
    tray: TrayIcons,
    pub(crate) settings_window: HWND,
    /// The GPUI interface is compiled in: settings offer to switch to it.
    pub(crate) can_switch_ui: bool,
    notify_text_buf: Vec<u16>,
}

impl AppState {
    fn new(settings: AppSettings, can_switch_ui: bool) -> Self {
        Self {
            settings,
            processes: ProcessList::new(),
            readings: TrayReadings::default(),
            sampler: None,
            tray: TrayIcons::default(),
            settings_window: std::ptr::null_mut(),
            can_switch_ui,
            notify_text_buf: Vec::new(),
        }
    }
}

pub fn run(startup: Startup) -> AppResult<()> {
    use_system_dpi_scaling();
    style::update(startup.settings.theme);

    let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) } as HINSTANCE;
    if hinstance.is_null() {
        return Err(AppError::WinApi("GetModuleHandleW failed"));
    }

    if !register_main_window_class(hinstance, wnd_proc) {
        return Err(AppError::WinApi("RegisterClassW failed"));
    }

    if !register_settings_window_class(hinstance) {
        return Err(AppError::WinApi("RegisterClassW (settings) failed"));
    }

    let boxed_state = Box::new(AppState::new(startup.settings, startup.can_switch_ui));
    let state_ptr = Box::into_raw(boxed_state);

    let hwnd = create_main_window(hinstance, state_ptr as isize);
    if hwnd.is_null() {
        unsafe {
            let _ = Box::from_raw(state_ptr);
        }
        return Err(AppError::WinApi("CreateWindowExW failed"));
    }

    if startup.start_hidden {
        hide_main_window(hwnd);
    }

    let mut msg: MSG = unsafe { mem::zeroed() };
    while unsafe { GetMessageW(&mut msg, 0 as HWND, 0, 0) } > 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    Ok(())
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let cs = lparam as *const CREATESTRUCTW;
            if cs.is_null() {
                return 0;
            }

            let state_ptr = (*cs).lpCreateParams as *mut AppState;
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

            let hinstance = (*cs).hInstance as HINSTANCE;
            create_controls(hwnd, hinstance);
            style::apply_window(hwnd);

            if let Some(state) = get_state_mut(hwnd) {
                // The window handle crosses threads as an integer.
                let target = hwnd as isize;
                state.sampler = Some(Sampler::start(
                    Duration::from_secs(state.settings.refresh_interval_seconds),
                    true,
                    move |snapshot| post_snapshot(target as HWND, snapshot),
                ));
            }

            0
        }
        WM_APP_SNAPSHOT => {
            let snapshot = lparam as *mut Snapshot;
            if !snapshot.is_null() {
                let snapshot = *Box::from_raw(snapshot);
                if let Some(state) = get_state_mut(hwnd) {
                    apply_snapshot(hwnd, state, snapshot);
                }
            }
            0
        }
        WM_NOTIFY => {
            if let Some(result) = style::paint_notification(lparam) {
                return result;
            }
            let nmhdr = lparam as *const windows_sys::Win32::UI::Controls::NMHDR;
            if !nmhdr.is_null() && (*nmhdr).idFrom as i32 == IDC_PROCESS_LIST {
                match (*nmhdr).code {
                    LVN_GETDISPINFOW => {
                        if let Some(state) = get_state_mut(hwnd) {
                            let info = lparam as *mut NMLVDISPINFOW;
                            if !info.is_null() {
                                let item = &mut (*info).item;
                                if item.mask & LVIF_TEXT != 0 {
                                    let text = process_cell_text(state, item.iItem, item.iSubItem);
                                    state.notify_text_buf = wide(&text);
                                    item.pszText = state.notify_text_buf.as_mut_ptr();
                                }
                            }
                        }
                    }
                    // Double-click a group row: expand/collapse its instances.
                    LVN_ITEMACTIVATE => {
                        let item = lparam as *const NMLISTVIEW;
                        if !item.is_null()
                            && (*item).iItem >= 0
                            && let Some(state) = get_state_mut(hwnd)
                            && state.processes.toggle_group((*item).iItem as usize)
                        {
                            render_rows(hwnd, state);
                        }
                    }
                    _ => {}
                }
            }
            0
        }
        WM_COMMAND => {
            let id = loword(wparam as u32) as i32;
            let notify = hiword(wparam as u32);

            match id {
                IDC_SEARCH if notify == EN_CHANGE as u16 => {
                    if let Some(state) = get_state_mut(hwnd) {
                        state
                            .processes
                            .set_search(&get_control_text(hwnd, IDC_SEARCH));
                        render_rows(hwnd, state);
                    }
                }
                IDC_SORT_NAME if notify == BN_CLICKED as u16 => {
                    if let Some(state) = get_state_mut(hwnd) {
                        state.processes.toggle_sort(SortColumn::Name);
                        render_rows(hwnd, state);
                    }
                }
                IDC_SORT_MEMORY if notify == BN_CLICKED as u16 => {
                    if let Some(state) = get_state_mut(hwnd) {
                        state.processes.toggle_sort(SortColumn::Memory);
                        render_rows(hwnd, state);
                    }
                }
                IDC_SETTINGS_BUTTON if notify == BN_CLICKED as u16 => {
                    if let Some(state) = get_state_mut(hwnd) {
                        open_settings(hwnd, state);
                    }
                }
                IDC_TERMINATE_PROCESS if notify == BN_CLICKED as u16 => {
                    terminate_selected_process(hwnd);
                }
                _ => {}
            }

            0
        }
        WM_SIZE => {
            // Hide-to-tray on minimize.
            if wparam as u32 == windows_sys::Win32::UI::WindowsAndMessaging::SIZE_MINIMIZED {
                hide_main_window(hwnd);
            }
            0
        }
        WM_CLOSE => {
            // Keep process alive and only hide window.
            hide_main_window(hwnd);
            0
        }
        WM_APP_EXIT => {
            let _ = DestroyWindow(hwnd);
            0
        }
        WM_TRAYICON => {
            let tray_event = lparam as u32;
            match tray_event {
                WM_LBUTTONDBLCLK => show_main_window(hwnd),
                WM_RBUTTONUP => {
                    let mut pt = POINT { x: 0, y: 0 };
                    let _ = GetCursorPos(&mut pt);
                    let cmd = show_tray_context_menu(hwnd, pt.x, pt.y);
                    if cmd == CMD_OPEN_WINDOW {
                        show_main_window(hwnd);
                    } else if cmd == CMD_EXIT_APP {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                _ => {}
            }
            0
        }
        WM_DESTROY => {
            let state_ptr =
                windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA)
                    as *mut AppState;
            if !state_ptr.is_null() {
                // Stop sampling first: joins the thread, no more snapshots.
                (*state_ptr).sampler = None;
                (*state_ptr).tray.remove_all(hwnd);
                let _ = Box::from_raw(state_ptr);
                let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }

            PostQuitMessage(0);
            0
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_SETTINGCHANGE => {
            if let Some(state) = get_state_mut(hwnd)
                && style::update(state.settings.theme)
            {
                style::apply_window(hwnd);
                style::apply_window(state.settings_window);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_ERASEBKGND => {
            style::erase_background(hwnd, wparam as HDC)
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_CTLCOLOREDIT
        | windows_sys::Win32::UI::WindowsAndMessaging::WM_CTLCOLORLISTBOX
        | WM_CTLCOLORSTATIC
        | WM_CTLCOLORBTN => {
            // Labels on the window background; the throttling warning in red.
            let control = lparam as HWND;
            let warning = !control.is_null() && GetDlgCtrlID(control) == IDC_HEADER_CPU_THROTTLE;
            style::paint_on_background(
                wparam as HDC,
                if warning {
                    style::warning_color()
                } else {
                    style::text_color()
                },
            )
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn loword(value: u32) -> u16 {
    (value & 0xFFFF) as u16
}

fn hiword(value: u32) -> u16 {
    ((value >> 16) & 0xFFFF) as u16
}

fn get_state_mut(hwnd: HWND) -> Option<&'static mut AppState> {
    let ptr = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA)
            as *mut AppState
    };
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &mut *ptr })
    }
}

/// Hands a snapshot from the sampler thread to the UI thread. Dropped
/// when the window is already gone.
fn post_snapshot(hwnd: HWND, snapshot: Snapshot) {
    let boxed = Box::into_raw(Box::new(snapshot));
    if unsafe { PostMessageW(hwnd, WM_APP_SNAPSHOT, 0, boxed as LPARAM) } == 0 {
        drop(unsafe { Box::from_raw(boxed) });
    }
}

/// Shows a refresh tick's readings: header labels, tray icons, process list.
fn apply_snapshot(hwnd: HWND, state: &mut AppState, snapshot: Snapshot) {
    // Name the reason (e.g. "PROCHOT"): which bit fired matters to tell a
    // hot CPU from a platform signal. A single throttled core (or the
    // package, or PROCHOT) since the previous tick lights up the warning.
    let throttle_label = if snapshot.thermal.is_throttling() {
        let mut reasons = snapshot.thermal.reasons;
        reasons.power_limit = false;
        reasons.describe()
    } else {
        String::new()
    };
    set_label_text(hwnd, IDC_HEADER_CPU_THROTTLE, &throttle_label);

    // Average core temperature: only available on the MSR (driver) path.
    let cpu_temp_label = match snapshot.thermal.avg_temp_c {
        Some(t) => format!("CPU avg: {t:.0} °C"),
        None => "CPU avg: n/a".to_string(),
    };
    set_label_text(hwnd, IDC_HEADER_CPU_TEMP, &cpu_temp_label);

    let cpu_load_label = match &snapshot.cpu_usage {
        Some(usage) => format!("CPU load: {}%", usage.rounded_percent()),
        None => "CPU load: n/a".to_string(),
    };
    set_label_text(hwnd, IDC_HEADER_CPU_LOAD, &cpu_load_label);

    // A failed memory reading comes as zeros: keep the last good value.
    let memory_ok = snapshot.total_ram_bytes > 0;
    if memory_ok {
        state.readings.ram_percent = snapshot.ram_percent;
        set_label_text(
            hwnd,
            IDC_HEADER_RAM,
            &format!("RAM used: {}%", snapshot.ram_percent),
        );
    }
    state.readings.thermal = snapshot.thermal;
    state.readings.cpu_usage = snapshot.cpu_usage;

    refresh_tray_icons(hwnd, state);

    if memory_ok && let Some(processes) = snapshot.processes {
        state.processes.set_snapshot(
            processes,
            snapshot.total_ram_bytes,
            snapshot.ram_in_use_bytes,
        );
        render_rows(hwnd, state);
    }
}

fn render_rows(hwnd: HWND, state: &AppState) {
    set_virtual_item_count(hwnd, state.processes.rows().len());
}

/// Rebuilds the tray icons from the current settings and readings.
pub(crate) fn refresh_tray_icons(hwnd: HWND, state: &mut AppState) {
    state.tray.apply(hwnd, &state.settings, &state.readings);
}

/// Applies a new refresh interval (seconds) to the sampler.
pub(crate) fn set_refresh_interval(state: &AppState, seconds: u64) {
    if let Some(sampler) = &state.sampler {
        sampler.set_interval(Duration::from_secs(seconds));
    }
}

pub(crate) fn show_error(hwnd: HWND, text: &str) {
    let title = wide("Activity Tracker");
    let message = wide(text);

    unsafe {
        let _ = MessageBoxW(hwnd, message.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
    }
}

fn process_cell_text(state: &AppState, row: i32, column: i32) -> String {
    if row < 0 {
        return String::new();
    }

    let list = &state.processes;
    let Some(display) = list.rows().get(row as usize) else {
        return String::new();
    };

    match display {
        DisplayRow::Group {
            name,
            total_bytes,
            count,
            expanded,
        } => match column {
            0 => format!(
                "{} {} ({}x)",
                if *expanded { "▼" } else { "►" },
                name,
                count
            ),
            1 => "-".to_string(),
            2 => format!("{:.2}", mib(*total_bytes)),
            3 => format!("{:.2}", list.percent_of_ram(*total_bytes)),
            _ => String::new(),
        },
        DisplayRow::Proc(process) => match column {
            0 => format!("      {}", process.name),
            1 => process.pid.to_string(),
            2 => format!("{:.2}", process.memory_mib),
            3 => format!("{:.2}", process.memory_percent),
            _ => String::new(),
        },
        DisplayRow::System { bytes } => match column {
            0 => "System & shared".to_string(),
            1 => "-".to_string(),
            2 => format!("{:.2}", mib(*bytes)),
            3 => format!("{:.2}", list.percent_of_ram(*bytes)),
            _ => String::new(),
        },
    }
}

fn terminate_selected_process(hwnd: HWND) {
    let Some(state) = get_state_mut(hwnd) else {
        return;
    };

    let Some(row) = selected_process_row(hwnd) else {
        show_error(hwnd, "Select a process from the list first.");
        return;
    };

    let pids = match state
        .processes
        .pids_to_terminate(row as usize, std::process::id())
    {
        Ok(pids) => pids,
        Err(err) => {
            show_error(hwnd, &err.to_string());
            return;
        }
    };

    let mut first_error: Option<String> = None;
    for pid in &pids {
        if let Err(err) = terminate_process(*pid)
            && first_error.is_none()
        {
            first_error = Some(format!("PID {pid}: {err}"));
        }
    }

    if let Some(err) = first_error {
        show_error(hwnd, &format!("Could not terminate some processes: {err}"));
        return;
    }

    if let Some(sampler) = &state.sampler {
        sampler.refresh_now();
    }
}
