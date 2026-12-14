//! Modeless settings window with a native tab control:
//! - "General" tab: autostart, background start, thermal-red icons, refresh
//!   interval
//! - "Tray icons" tab: enable/disable the RAM, CPU temperature and CPU usage
//!   tray icons, live icon
//!   previews (SS_ICON statics) and background/text color pickers (clickable
//!   SS_NOTIFY swatches that open the native ChooseColor dialog)
//!
//! Everything is plain Win32: no third-party GUI libraries.

#![allow(unsafe_op_in_unsafe_fn)]

use std::mem;

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, HBRUSH, HDC, OPAQUE, SetBkMode, SetTextColor, UpdateWindow,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::{
    CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW,
};
use windows_sys::Win32::UI::Controls::{
    ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, NMHDR, TCIF_TEXT, TCITEMW,
    TCM_ADJUSTRECT, TCM_GETCURSEL, TCM_INSERTITEMW, TCN_SELCHANGE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, CB_ADDSTRING,
    CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, CREATESTRUCTW, CS_HREDRAW,
    CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, ES_AUTOHSCROLL,
    GWLP_HWNDPARENT, GWLP_USERDATA, GetDlgCtrlID, GetDlgItem, GetWindowLongPtrW, HMENU, IDC_ARROW,
    LoadCursorW, LoadIconW, PostMessageW, RegisterClassW, STN_CLICKED, SW_HIDE, SW_RESTORE,
    SW_SHOW, SWP_NOMOVE, SWP_NOZORDER, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN,
    WM_CTLCOLORSTATIC, WM_DESTROY, WM_NOTIFY, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE,
    WS_EX_CONTROLPARENT, WS_EX_DLGMODALFRAME, WS_MINIMIZEBOX, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

use crate::app::{AppState, WM_APP_EXIT, refresh_tray_icons, set_refresh_interval, show_error};
use crate::style;
use crate::window::{APP_ICON_ID, get_control_text, wide};
use tracker_core::model::{
    AppSettings, CpuUsage, DEFAULT_TRAY_CPU_BG, DEFAULT_TRAY_CPU_FG, DEFAULT_TRAY_CPU_USAGE_BG,
    DEFAULT_TRAY_CPU_USAGE_FG, DEFAULT_TRAY_FONT_WEIGHT, DEFAULT_TRAY_ICON_FONT_SIZE,
    DEFAULT_TRAY_RAM_BG, DEFAULT_TRAY_RAM_FG, ThemePreference, parse_refresh_interval_seconds,
};
use tracker_platform::restart::{confirm_switch, relaunch};
use tracker_platform::settings::autostart::set_autostart;
use tracker_platform::settings::store::save_settings;
use tracker_platform::tray::{build_cpu_icon, build_cpu_usage_icon, build_ram_icon, destroy_icon};

pub const SETTINGS_CLASS: &str = "ActivityTrackerSettingsWindow";
const CLIENT_WIDTH: i32 = 480;
const CLIENT_HEIGHT: i32 = 440;

// Constants not exposed by windows-sys 0.61 (stable Win32 values).
const STM_SETIMAGE: u32 = 0x0172;
const SS_ICON: u32 = 0x0003;
const SS_NOTIFY: u32 = 0x0100;
const SYS_TAB_CONTROL_CLASS: &str = "SysTabControl32";

// Control ids of the settings window.
const IDC_TAB: i32 = 3000;
const IDC_CHK_AUTOSTART: i32 = 3001;
const IDC_CHK_BACKGROUND: i32 = 3002;
const IDC_CHK_THERMAL_RED: i32 = 3003;
const IDC_EDIT_INTERVAL: i32 = 3004;
const IDC_BTN_APPLY: i32 = 3005;
const IDC_BTN_CLOSE: i32 = 3006;
const IDC_CHK_MODERN_UI: i32 = 3007;
const IDC_COMBO_THEME: i32 = 3008;
const IDC_CHK_RAM_ENABLED: i32 = 3101;
const IDC_PREVIEW_RAM: i32 = 3102;
const IDC_SWATCH_RAM_BG: i32 = 3103;
const IDC_SWATCH_RAM_FG: i32 = 3104;
const IDC_CHK_CPU_ENABLED: i32 = 3105;
const IDC_PREVIEW_CPU: i32 = 3106;
const IDC_SWATCH_CPU_BG: i32 = 3107;
const IDC_SWATCH_CPU_FG: i32 = 3108;
const IDC_BTN_RESTORE: i32 = 3109;
const IDC_COMBO_FONT_SIZE: i32 = 3110;
const IDC_COMBO_FONT_WEIGHT: i32 = 3111;
const IDC_CHK_CPU_USAGE_ENABLED: i32 = 3112;
const IDC_PREVIEW_CPU_USAGE: i32 = 3113;
const IDC_SWATCH_CPU_USAGE_BG: i32 = 3114;
const IDC_SWATCH_CPU_USAGE_FG: i32 = 3115;

/// The color swatches, in the order of [`SettingsData::swatch_brushes`].
const SWATCHES: [i32; 6] = [
    IDC_SWATCH_RAM_BG,
    IDC_SWATCH_RAM_FG,
    IDC_SWATCH_CPU_BG,
    IDC_SWATCH_CPU_FG,
    IDC_SWATCH_CPU_USAGE_BG,
    IDC_SWATCH_CPU_USAGE_FG,
];

/// Font size options for the tray icons' text (pixels); 0 = automatic.
const FONT_SIZE_OPTIONS: [u32; 8] = [0, 14, 15, 16, 17, 18, 19, 20];
/// Font weight options (Segoe UI scale): from almost thin to heavy.
const FONT_WEIGHT_OPTIONS: [u32; 10] = [100, 150, 200, 250, 300, 350, 400, 450, 500, 550];

#[allow(clippy::upper_case_acronyms)]
type HICON = windows_sys::Win32::UI::WindowsAndMessaging::HICON;

/// Per-window state, stored in GWLP_USERDATA.
struct SettingsData {
    state: *mut AppState,
    /// Brushes for the color swatches, in [`SWATCHES`] order.
    swatch_brushes: [HBRUSH; 6],
    general_controls: Vec<HWND>,
    icons_controls: Vec<HWND>,
    preview_ram: HWND,
    preview_cpu: HWND,
    preview_cpu_usage: HWND,
    last_preview_ram: HICON,
    last_preview_cpu: HICON,
    last_preview_cpu_usage: HICON,
}

impl SettingsData {
    fn new(state: *mut AppState) -> Self {
        let settings = unsafe { &(*state).settings };
        Self {
            state,
            swatch_brushes: SWATCHES.map(|id| make_brush(swatch_color(settings, id))),
            general_controls: Vec::new(),
            icons_controls: Vec::new(),
            preview_ram: std::ptr::null_mut(),
            preview_cpu: std::ptr::null_mut(),
            preview_cpu_usage: std::ptr::null_mut(),
            last_preview_ram: std::ptr::null_mut(),
            last_preview_cpu: std::ptr::null_mut(),
            last_preview_cpu_usage: std::ptr::null_mut(),
        }
    }
}

/// The color a swatch shows and edits.
fn swatch_color(settings: &AppSettings, id: i32) -> u32 {
    match id {
        IDC_SWATCH_RAM_BG => settings.tray_icon_ram_bg,
        IDC_SWATCH_RAM_FG => settings.tray_icon_ram_fg,
        IDC_SWATCH_CPU_BG => settings.tray_icon_cpu_bg,
        IDC_SWATCH_CPU_FG => settings.tray_icon_cpu_fg,
        IDC_SWATCH_CPU_USAGE_BG => settings.tray_icon_cpu_usage_bg,
        _ => settings.tray_icon_cpu_usage_fg,
    }
}

fn set_swatch_color(settings: &mut AppSettings, id: i32, color: u32) {
    match id {
        IDC_SWATCH_RAM_BG => settings.tray_icon_ram_bg = color,
        IDC_SWATCH_RAM_FG => settings.tray_icon_ram_fg = color,
        IDC_SWATCH_CPU_BG => settings.tray_icon_cpu_bg = color,
        IDC_SWATCH_CPU_FG => settings.tray_icon_cpu_fg = color,
        IDC_SWATCH_CPU_USAGE_BG => settings.tray_icon_cpu_usage_bg = color,
        _ => settings.tray_icon_cpu_usage_fg = color,
    }
}

fn make_brush(color: u32) -> HBRUSH {
    unsafe { CreateSolidBrush(color) }
}

pub fn register_settings_window_class(hinstance: HINSTANCE) -> bool {
    let class_name = wide(SETTINGS_CLASS);
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: unsafe { LoadIconW(hinstance, APP_ICON_ID) },
        hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
        hbrBackground: style::bg_brush(),
        lpszMenuName: std::ptr::null_mut(),
        lpszClassName: class_name.as_ptr(),
    };

    unsafe { RegisterClassW(&wc) != 0 }
}

/// Shows the settings window (creates it on first use), owned by the main window.
pub(crate) fn open_settings(hwnd_main: HWND, state: &mut AppState) {
    if !state.settings_window.is_null() {
        unsafe {
            ShowWindow(state.settings_window, SW_RESTORE);
            ShowWindow(state.settings_window, SW_SHOW);
            SetForegroundWindow(state.settings_window);
        }
        return;
    }

    let class_name = wide(SETTINGS_CLASS);
    let title = wide("Settings");
    let data = Box::new(SettingsData::new(state as *mut AppState));
    let ptr = Box::into_raw(data);

    let ex_style = WS_EX_CONTROLPARENT | WS_EX_DLGMODALFRAME;
    let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VISIBLE;
    // The layout is in client coordinates: size the frame around it.
    let mut frame = RECT {
        left: 0,
        top: 0,
        right: CLIENT_WIDTH,
        bottom: CLIENT_HEIGHT,
    };
    unsafe {
        AdjustWindowRectEx(&mut frame, style, 0, ex_style);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            frame.right - frame.left,
            frame.bottom - frame.top,
            hwnd_main,
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()) as HINSTANCE,
            ptr as *const _,
        )
    };

    if hwnd.is_null() {
        unsafe {
            drop(Box::from_raw(ptr));
        }
    } else {
        state.settings_window = hwnd;
    }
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
            let data = (*cs).lpCreateParams as *mut SettingsData;
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize);

            let data = &mut *data;
            create_controls(hwnd, data);
            style::set_font_on_children(hwnd, style::ui_font());
            fit_tab_strip(hwnd);
            sync_controls(hwnd, data);
            show_page(hwnd, data, 0);
            style::apply_window(hwnd);
            0
        }
        WM_COMMAND => {
            let Some(data) = get_data_mut(hwnd) else {
                return 0;
            };
            let id = (wparam & 0xFFFF) as i32;
            let notify = (wparam >> 16) as u32;

            match id {
                IDC_CHK_AUTOSTART | IDC_CHK_BACKGROUND | IDC_CHK_THERMAL_RED
                    if notify == BN_CLICKED =>
                {
                    on_checkbox(hwnd, data, id);
                }
                IDC_CHK_RAM_ENABLED | IDC_CHK_CPU_ENABLED | IDC_CHK_CPU_USAGE_ENABLED
                    if notify == BN_CLICKED =>
                {
                    on_icon_enabled(hwnd, data, id);
                }
                _ if SWATCHES.contains(&id) && notify == STN_CLICKED => {
                    on_color(hwnd, data, id);
                }
                IDC_CHK_MODERN_UI if notify == BN_CLICKED => on_switch_ui(hwnd, data),
                IDC_BTN_APPLY if notify == BN_CLICKED => on_apply(hwnd, data),
                IDC_BTN_RESTORE if notify == BN_CLICKED => on_restore_defaults(hwnd, data),
                IDC_COMBO_THEME if notify == CBN_SELCHANGE => on_theme(hwnd, data),
                IDC_COMBO_FONT_SIZE if notify == CBN_SELCHANGE => on_font_size(hwnd, data),
                IDC_COMBO_FONT_WEIGHT if notify == CBN_SELCHANGE => on_font_weight(hwnd, data),
                IDC_BTN_CLOSE if notify == BN_CLICKED => {
                    DestroyWindow(hwnd);
                }
                _ => {}
            }
            0
        }
        WM_NOTIFY => {
            if let Some(result) = style::paint_notification(lparam) {
                return result;
            }
            let Some(data) = get_data_mut(hwnd) else {
                return 0;
            };
            let nm = lparam as *const NMHDR;
            if !nm.is_null() && (*nm).idFrom == IDC_TAB as usize && (*nm).code == TCN_SELCHANGE {
                let tab = GetDlgItem(hwnd, IDC_TAB);
                let page = SendMessageW(tab, TCM_GETCURSEL, 0, 0) as usize;
                show_page(hwnd, data, page);
            }
            0
        }
        WM_CTLCOLORSTATIC => {
            let Some(data) = get_data_mut(hwnd) else {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            };
            let control = lparam as HWND;
            if control.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let id = GetDlgCtrlID(control);
            let index = SWATCHES.iter().position(|swatch| *swatch == id);
            if let Some(index) = index {
                // Opaque background painted with the swatch brush: the color
                // the user picked fills the whole control.
                SetBkMode(wparam as HDC, OPAQUE as i32);
                SetTextColor(wparam as HDC, 0);
                return data.swatch_brushes[index] as LRESULT;
            }
            style::paint_on_background(wparam as HDC, style::text_color())
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_ERASEBKGND => {
            style::erase_background(hwnd, wparam as HDC)
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_CTLCOLOREDIT
        | windows_sys::Win32::UI::WindowsAndMessaging::WM_CTLCOLORLISTBOX
        | WM_CTLCOLORBTN => style::paint_on_background(wparam as HDC, style::text_color()),
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            let data_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsData;
            if !data_ptr.is_null() {
                let data = &mut *data_ptr;
                // Unlink from the main app state before freeing ourselves.
                (*data.state).settings_window = std::ptr::null_mut();
                for brush in data.swatch_brushes.iter() {
                    if !brush.is_null() {
                        let _ = DeleteObject(*brush as _);
                    }
                }
                if !data.last_preview_ram.is_null() {
                    destroy_icon(data.last_preview_ram);
                }
                for icon in [data.last_preview_cpu, data.last_preview_cpu_usage] {
                    if !icon.is_null() {
                        destroy_icon(icon);
                    }
                }
                drop(Box::from_raw(data_ptr));
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn get_data_mut(hwnd: HWND) -> Option<&'static mut SettingsData> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut SettingsData;
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &mut *ptr })
    }
}

fn main_hwnd(hwnd: HWND) -> HWND {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_HWNDPARENT) as HWND }
}

fn create_controls(hwnd: HWND, data: &mut SettingsData) {
    let class_checkbox = wide("BUTTON");
    let class_label = wide("STATIC");
    let class_edit = wide("EDIT");

    let hinstance = unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null()) as HINSTANCE;

        let icc = INITCOMMONCONTROLSEX {
            dwSize: mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_TAB_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);

        let tab = CreateWindowExW(
            0,
            wide(SYS_TAB_CONTROL_CLASS).as_ptr(),
            std::ptr::null_mut(),
            WS_CHILD | WS_VISIBLE,
            12,
            10,
            CLIENT_WIDTH - 24,
            28,
            hwnd,
            IDC_TAB as HMENU,
            hinstance,
            std::ptr::null_mut(),
        );

        for index in 0..2 {
            let mut text = wide(if index == 0 { "General" } else { "Tray icons" });
            let mut item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: text.as_mut_ptr(),
                ..mem::zeroed()
            };
            let _ = SendMessageW(tab, TCM_INSERTITEMW, index, &mut item as *mut _ as isize);
        }

        hinstance
    };

    // --- General page ---
    data.general_controls = vec![
        create_checkbox(
            hwnd,
            hinstance,
            &class_checkbox,
            "Start automatically with Windows",
            32,
            44,
            300,
            IDC_CHK_AUTOSTART,
        ),
        create_checkbox(
            hwnd,
            hinstance,
            &class_checkbox,
            "Start in background (tray only)",
            32,
            74,
            300,
            IDC_CHK_BACKGROUND,
        ),
        create_checkbox(
            hwnd,
            hinstance,
            &class_checkbox,
            "Red tray icons while thermal throttling",
            32,
            104,
            320,
            IDC_CHK_THERMAL_RED,
        ),
        create_label(
            hwnd,
            hinstance,
            &class_label,
            "Refresh interval (s):",
            32,
            148,
            140,
        ),
        create_edit(
            hwnd,
            hinstance,
            &class_edit,
            IDC_EDIT_INTERVAL,
            180,
            145,
            60,
        ),
        create_button(
            hwnd,
            hinstance,
            &class_checkbox,
            "Apply",
            250,
            144,
            80,
            26,
            IDC_BTN_APPLY,
        ),
    ];
    if unsafe { (*data.state).can_switch_ui } {
        // Unchecked: this is the classic interface. Ticking it asks to
        // restart into the new one.
        data.general_controls.push(create_checkbox(
            hwnd,
            hinstance,
            &class_checkbox,
            "Use the new interface (more RAM and CPU)",
            32,
            192,
            320,
            IDC_CHK_MODERN_UI,
        ));
    }

    data.general_controls.push(create_label(
        hwnd,
        hinstance,
        &class_label,
        "Theme:",
        32,
        236,
        140,
    ));
    data.general_controls.push(create_option_combo(
        hwnd,
        hinstance,
        180,
        234,
        IDC_COMBO_THEME,
        &ThemePreference::ALL
            .iter()
            .map(|theme| theme.label().to_string())
            .collect::<Vec<_>>(),
    ));

    // --- Tray icons page ---
    let preview_ram = create_icon_preview(hwnd, IDC_PREVIEW_RAM, 32, 76);
    let preview_cpu = create_icon_preview(hwnd, IDC_PREVIEW_CPU, 32, 148);
    let preview_cpu_usage = create_icon_preview(hwnd, IDC_PREVIEW_CPU_USAGE, 32, 220);
    data.preview_ram = preview_ram;
    data.preview_cpu = preview_cpu;
    data.preview_cpu_usage = preview_cpu_usage;

    data.icons_controls = vec![
        create_checkbox(
            hwnd,
            hinstance,
            &class_checkbox,
            "Show RAM icon in the tray",
            32,
            44,
            280,
            IDC_CHK_RAM_ENABLED,
        ),
        preview_ram,
        create_label(hwnd, hinstance, &class_label, "Background", 76, 80, 90),
        create_swatch(hwnd, IDC_SWATCH_RAM_BG, 172, 78, &class_label),
        create_label(hwnd, hinstance, &class_label, "Text", 228, 80, 40),
        create_swatch(hwnd, IDC_SWATCH_RAM_FG, 274, 78, &class_label),
        create_checkbox(
            hwnd,
            hinstance,
            &class_checkbox,
            "Show CPU temperature icon in the tray",
            32,
            116,
            280,
            IDC_CHK_CPU_ENABLED,
        ),
        preview_cpu,
        create_label(hwnd, hinstance, &class_label, "Background", 76, 152, 90),
        create_swatch(hwnd, IDC_SWATCH_CPU_BG, 172, 150, &class_label),
        create_label(hwnd, hinstance, &class_label, "Text", 228, 152, 40),
        create_swatch(hwnd, IDC_SWATCH_CPU_FG, 274, 150, &class_label),
        create_checkbox(
            hwnd,
            hinstance,
            &class_checkbox,
            "Show CPU usage icon in the tray",
            32,
            188,
            280,
            IDC_CHK_CPU_USAGE_ENABLED,
        ),
        preview_cpu_usage,
        create_label(hwnd, hinstance, &class_label, "Background", 76, 224, 90),
        create_swatch(hwnd, IDC_SWATCH_CPU_USAGE_BG, 172, 222, &class_label),
        create_label(hwnd, hinstance, &class_label, "Text", 228, 224, 40),
        create_swatch(hwnd, IDC_SWATCH_CPU_USAGE_FG, 274, 222, &class_label),
        create_label(
            hwnd,
            hinstance,
            &class_label,
            "Font size (all icons):",
            32,
            268,
            180,
        ),
        create_option_combo(
            hwnd,
            hinstance,
            220,
            266,
            IDC_COMBO_FONT_SIZE,
            &font_size_labels(),
        ),
        create_label(
            hwnd,
            hinstance,
            &class_label,
            "Font weight (all icons):",
            32,
            296,
            180,
        ),
        create_option_combo(
            hwnd,
            hinstance,
            220,
            294,
            IDC_COMBO_FONT_WEIGHT,
            &FONT_WEIGHT_OPTIONS
                .iter()
                .map(|weight| weight.to_string())
                .collect::<Vec<_>>(),
        ),
        create_button(
            hwnd,
            hinstance,
            &class_checkbox,
            "Restore defaults",
            32,
            330,
            130,
            26,
            IDC_BTN_RESTORE,
        ),
        create_label(
            hwnd,
            hinstance,
            &class_label,
            "Tip: click a colored square to change its color.",
            32,
            368,
            340,
        ),
    ];

    // Always visible.
    create_button(
        hwnd,
        hinstance,
        &class_checkbox,
        "Close",
        CLIENT_WIDTH - 12 - 90,
        CLIENT_HEIGHT - 12 - 28,
        90,
        28,
        IDC_BTN_CLOSE,
    );
}
#[allow(clippy::too_many_arguments)]
fn create_checkbox(
    hwnd: HWND,
    hinstance: HINSTANCE,
    class: &[u16],
    text: &str,
    x: i32,
    y: i32,
    w: i32,
    id: i32,
) -> HWND {
    unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            wide(text).as_ptr(),
            WS_CHILD | WS_VISIBLE | BS_AUTOCHECKBOX as u32,
            x,
            y,
            w,
            22,
            hwnd,
            id as HMENU,
            hinstance,
            std::ptr::null_mut(),
        )
    }
}

fn create_label(
    hwnd: HWND,
    hinstance: HINSTANCE,
    class: &[u16],
    text: &str,
    x: i32,
    y: i32,
    w: i32,
) -> HWND {
    unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            wide(text).as_ptr(),
            WS_CHILD | WS_VISIBLE,
            x,
            y,
            w,
            20,
            hwnd,
            0 as HMENU,
            hinstance,
            std::ptr::null_mut(),
        )
    }
}

fn create_edit(
    hwnd: HWND,
    hinstance: HINSTANCE,
    class: &[u16],
    id: i32,
    x: i32,
    y: i32,
    w: i32,
) -> HWND {
    unsafe {
        CreateWindowExW(
            WS_EX_CLIENTEDGE,
            class.as_ptr(),
            std::ptr::null_mut(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL as u32,
            x,
            y,
            w,
            24,
            hwnd,
            id as HMENU,
            hinstance,
            std::ptr::null_mut(),
        )
    }
}
#[allow(clippy::too_many_arguments)]
fn create_button(
    hwnd: HWND,
    hinstance: HINSTANCE,
    class: &[u16],
    text: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: i32,
) -> HWND {
    unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            wide(text).as_ptr(),
            WS_CHILD | WS_VISIBLE,
            x,
            y,
            w,
            h,
            hwnd,
            id as HMENU,
            hinstance,
            std::ptr::null_mut(),
        )
    }
}

/// Clickable color swatch: a STATIC with SS_NOTIFY (sends STN_CLICKED).
fn create_swatch(hwnd: HWND, id: i32, x: i32, y: i32, class: &[u16]) -> HWND {
    unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null_mut(),
            WS_CHILD | WS_VISIBLE | SS_NOTIFY,
            x,
            y,
            40,
            22,
            hwnd,
            id as HMENU,
            GetModuleHandleW(std::ptr::null()) as HINSTANCE,
            std::ptr::null_mut(),
        )
    }
}

fn create_icon_preview(hwnd: HWND, id: i32, x: i32, y: i32) -> HWND {
    let class = wide("STATIC");
    unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null_mut(),
            WS_CHILD | WS_VISIBLE | SS_ICON,
            x,
            y,
            28,
            28,
            hwnd,
            id as HMENU,
            GetModuleHandleW(std::ptr::null()) as HINSTANCE,
            std::ptr::null_mut(),
        )
    }
}

/// Shrinks the tab control to its row of tabs: its (white) page body
/// would clash with the gray window, and the pages live on the window
/// anyway. Call after the font is set, which decides the tab height.
fn fit_tab_strip(hwnd: HWND) {
    unsafe {
        let tab = GetDlgItem(hwnd, IDC_TAB);
        let mut body = RECT {
            left: 0,
            top: 0,
            right: CLIENT_WIDTH - 24,
            bottom: 200,
        };
        SendMessageW(tab, TCM_ADJUSTRECT, 0, &mut body as *mut RECT as isize);
        // `body.top` is where the page starts, a few pixels below the tabs.
        let height = (body.top - 2).max(20);
        SetWindowPos(
            tab,
            std::ptr::null_mut(),
            0,
            0,
            CLIENT_WIDTH - 24,
            height,
            SWP_NOMOVE | SWP_NOZORDER,
        );
    }
}

/// Shows the controls of `page` (0 = General, 1 = Tray icons), hides the rest.
fn show_page(_hwnd: HWND, data: &SettingsData, page: usize) {
    for control in &data.general_controls {
        unsafe { ShowWindow(*control, if page == 0 { SW_SHOW } else { SW_HIDE }) };
    }
    for control in &data.icons_controls {
        unsafe { ShowWindow(*control, if page == 1 { SW_SHOW } else { SW_HIDE }) };
    }
}

/// Native dropdown built from a fixed list of labels.
fn create_option_combo(
    hwnd: HWND,
    hinstance: HINSTANCE,
    x: i32,
    y: i32,
    id: i32,
    labels: &[String],
) -> HWND {
    let combo = unsafe {
        CreateWindowExW(
            WS_EX_CLIENTEDGE,
            wide("COMBOBOX").as_ptr(),
            std::ptr::null_mut(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | CBS_DROPDOWNLIST as u32,
            x,
            y,
            80,
            200,
            hwnd,
            id as HMENU,
            hinstance,
            std::ptr::null_mut(),
        )
    };
    for label in labels {
        let wide_label = wide(label);
        unsafe {
            SendMessageW(combo, CB_ADDSTRING, 0, wide_label.as_ptr() as isize);
        }
    }
    combo
}

/// Size combo labels: "Auto" for 0, otherwise the pixel value.
fn font_size_labels() -> Vec<String> {
    FONT_SIZE_OPTIONS
        .iter()
        .map(|option| {
            if *option == 0 {
                "Auto".to_string()
            } else {
                option.to_string()
            }
        })
        .collect()
}

/// Resynchronizes every control with the current settings.
fn sync_controls(hwnd: HWND, data: &mut SettingsData) {
    let state = unsafe { &mut *data.state };
    set_check(hwnd, IDC_CHK_AUTOSTART, state.settings.start_on_windows);
    set_check(hwnd, IDC_CHK_BACKGROUND, state.settings.start_in_background);
    set_check(
        hwnd,
        IDC_CHK_THERMAL_RED,
        state.settings.tray_icon_thermal_red,
    );
    set_check(
        hwnd,
        IDC_CHK_RAM_ENABLED,
        state.settings.tray_icon_ram_enabled,
    );
    set_check(
        hwnd,
        IDC_CHK_CPU_ENABLED,
        state.settings.tray_icon_cpu_enabled,
    );
    set_check(
        hwnd,
        IDC_CHK_CPU_USAGE_ENABLED,
        state.settings.tray_icon_cpu_usage_enabled,
    );

    let index = ThemePreference::ALL
        .iter()
        .position(|theme| *theme == state.settings.theme)
        .unwrap_or(0);
    unsafe {
        SendMessageW(GetDlgItem(hwnd, IDC_COMBO_THEME), CB_SETCURSEL, index, 0);
    }

    // Font size dropdown: select the stored value ("Auto" if unknown).
    let combo = unsafe { GetDlgItem(hwnd, IDC_COMBO_FONT_SIZE) };
    let index = FONT_SIZE_OPTIONS
        .iter()
        .position(|option| *option == state.settings.tray_icon_font_size)
        .unwrap_or(0);
    unsafe {
        SendMessageW(combo, CB_SETCURSEL, index, 0);
    }

    // Font weight dropdown: select the stored value (default if unknown).
    let combo = unsafe { GetDlgItem(hwnd, IDC_COMBO_FONT_WEIGHT) };
    let index = FONT_WEIGHT_OPTIONS
        .iter()
        .position(|option| *option == state.settings.tray_icon_font_weight)
        .unwrap_or_else(|| {
            FONT_WEIGHT_OPTIONS
                .iter()
                .position(|option| *option == DEFAULT_TRAY_FONT_WEIGHT)
                .unwrap_or(0)
        });
    unsafe {
        SendMessageW(combo, CB_SETCURSEL, index, 0);
    }

    let interval = wide(&state.settings.refresh_interval_seconds.to_string());
    unsafe {
        SetWindowTextW(GetDlgItem(hwnd, IDC_EDIT_INTERVAL), interval.as_ptr());
    }

    refresh_brushes(data, &state.settings);
    update_previews(data);
}

fn set_check(hwnd: HWND, id: i32, checked: bool) {
    unsafe {
        SendMessageW(
            GetDlgItem(hwnd, id),
            BM_SETCHECK,
            if checked { 1 } else { 0 },
            0,
        );
    }
}

fn is_check(hwnd: HWND, id: i32) -> bool {
    unsafe { SendMessageW(GetDlgItem(hwnd, id), BM_GETCHECK, 0, 0) == 1 }
}

fn refresh_brushes(data: &mut SettingsData, settings: &AppSettings) {
    for (index, id) in SWATCHES.iter().enumerate() {
        let old = data.swatch_brushes[index];
        let new = make_brush(swatch_color(settings, *id));
        if !new.is_null() {
            data.swatch_brushes[index] = new;
        }
        if !old.is_null() {
            unsafe {
                let _ = DeleteObject(old as _);
            }
        }
    }
}

fn update_previews(data: &mut SettingsData) {
    update_preview_ram(data);
    update_preview_cpu(data);
    update_preview_cpu_usage(data);
}

fn update_preview_ram(data: &mut SettingsData) {
    let state = unsafe { &*data.state };
    let icon = build_ram_icon(
        state.readings.ram_percent,
        false,
        state.settings.tray_icon_ram_bg,
        state.settings.tray_icon_ram_fg,
        state.settings.tray_icon_font_size,
        state.settings.tray_icon_font_weight,
    );
    if !icon.is_null() {
        set_preview(&mut data.last_preview_ram, data.preview_ram, icon);
    }
}

fn update_preview_cpu(data: &mut SettingsData) {
    let state = unsafe { &*data.state };
    let temp = state.readings.thermal.avg_temp_c.map(|t| t as u32);
    let icon = build_cpu_icon(
        temp,
        false,
        state.settings.tray_icon_cpu_bg,
        state.settings.tray_icon_cpu_fg,
        state.settings.tray_icon_font_size,
        state.settings.tray_icon_font_weight,
    );
    if !icon.is_null() {
        set_preview(&mut data.last_preview_cpu, data.preview_cpu, icon);
    }
}

fn update_preview_cpu_usage(data: &mut SettingsData) {
    let state = unsafe { &*data.state };
    let load = state
        .readings
        .cpu_usage
        .as_ref()
        .map(CpuUsage::rounded_percent);
    let icon = build_cpu_usage_icon(
        load,
        false,
        state.settings.tray_icon_cpu_usage_bg,
        state.settings.tray_icon_cpu_usage_fg,
        state.settings.tray_icon_font_size,
        state.settings.tray_icon_font_weight,
    );
    if !icon.is_null() {
        set_preview(
            &mut data.last_preview_cpu_usage,
            data.preview_cpu_usage,
            icon,
        );
    }
}

/// Swaps the icon shown by an SS_ICON static (forces a repaint before the
/// previous icon is destroyed, so the static never draws a dead handle).
fn set_preview(slot: &mut HICON, static_hwnd: HWND, icon: HICON) {
    unsafe {
        SendMessageW(static_hwnd, STM_SETIMAGE, 0, icon as isize);
        UpdateWindow(static_hwnd);
    }
    if !slot.is_null() {
        destroy_icon(*slot);
    }
    *slot = icon;
}

/// Opens the native Windows color dialog; returns the chosen COLORREF.
fn choose_color(hwnd: HWND, initial: COLORREF) -> Option<COLORREF> {
    // comdlg32 dereferences lpCustColors unconditionally (CC_FULLOPEN shows
    // the custom palette): leaving it NULL is an access violation.
    let mut custom_colors = [0 as COLORREF; 16];
    let mut cc = CHOOSECOLORW {
        lStructSize: mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        Flags: CC_FULLOPEN | CC_RGBINIT,
        rgbResult: initial,
        lpCustColors: custom_colors.as_mut_ptr(),
        ..Default::default()
    };

    unsafe { ChooseColorW(&mut cc) != 0 }.then_some(cc.rgbResult)
}

fn on_checkbox(hwnd: HWND, data: &mut SettingsData, id: i32) {
    let state = unsafe { &mut *data.state };
    let checked = is_check(hwnd, id);
    match id {
        IDC_CHK_AUTOSTART => state.settings.start_on_windows = checked,
        IDC_CHK_BACKGROUND => state.settings.start_in_background = checked,
        _ => state.settings.tray_icon_thermal_red = checked,
    }

    if let Err(err) = save_settings(&state.settings) {
        show_error(hwnd, &format!("Could not save settings: {err}"));
        return;
    }

    if id == IDC_CHK_AUTOSTART || id == IDC_CHK_BACKGROUND {
        apply_autostart(hwnd, state);
    } else {
        refresh_tray_icons(main_hwnd(hwnd), state);
    }
}

/// Restarts into the GPUI interface after the user confirms.
fn on_switch_ui(hwnd: HWND, data: &mut SettingsData) {
    if !confirm_switch(hwnd, true) {
        set_check(hwnd, IDC_CHK_MODERN_UI, false);
        return;
    }
    let state = unsafe { &mut *data.state };
    let mut settings = state.settings.clone();
    settings.modern_ui = true;
    if let Err(err) = save_settings(&settings) {
        set_check(hwnd, IDC_CHK_MODERN_UI, false);
        show_error(hwnd, &format!("Could not save settings: {err}"));
        return;
    }
    state.settings = settings;
    if let Err(err) = relaunch() {
        set_check(hwnd, IDC_CHK_MODERN_UI, false);
        show_error(
            hwnd,
            &format!(
                "Could not restart: {err}
The new interface is used from the next start."
            ),
        );
        return;
    }
    // Quit through the main window (tray icons removed); this window goes
    // with it, so nothing here may run after the message is handled.
    unsafe {
        PostMessageW(main_hwnd(hwnd), WM_APP_EXIT, 0, 0);
    }
}

fn on_icon_enabled(hwnd: HWND, data: &mut SettingsData, id: i32) {
    let state = unsafe { &mut *data.state };
    let checked = is_check(hwnd, id);
    match id {
        IDC_CHK_RAM_ENABLED => state.settings.tray_icon_ram_enabled = checked,
        IDC_CHK_CPU_ENABLED => state.settings.tray_icon_cpu_enabled = checked,
        _ => state.settings.tray_icon_cpu_usage_enabled = checked,
    }

    if let Err(err) = save_settings(&state.settings) {
        show_error(hwnd, &format!("Could not save settings: {err}"));
        return;
    }

    refresh_tray_icons(main_hwnd(hwnd), state);
}

fn on_color(hwnd: HWND, data: &mut SettingsData, id: i32) {
    let state = unsafe { &mut *data.state };
    let current = swatch_color(&state.settings, id);

    let Some(color) = choose_color(hwnd, current) else {
        return; // dialog cancelled
    };

    set_swatch_color(&mut state.settings, id, color);

    if let Err(err) = save_settings(&state.settings) {
        show_error(hwnd, &format!("Could not save settings: {err}"));
        return;
    }

    refresh_brushes(data, &state.settings);
    match id {
        IDC_SWATCH_RAM_BG | IDC_SWATCH_RAM_FG => update_preview_ram(data),
        IDC_SWATCH_CPU_BG | IDC_SWATCH_CPU_FG => update_preview_cpu(data),
        _ => update_preview_cpu_usage(data),
    }
    refresh_tray_icons(main_hwnd(hwnd), state);
}

fn on_theme(hwnd: HWND, data: &mut SettingsData) {
    let index = unsafe { SendMessageW(GetDlgItem(hwnd, IDC_COMBO_THEME), CB_GETCURSEL, 0, 0) };
    let Some(theme) = ThemePreference::ALL.get(index as usize) else {
        return;
    };
    let state = unsafe { &mut *data.state };
    state.settings.theme = *theme;
    style::update(*theme);
    style::apply_window(main_hwnd(hwnd));
    style::apply_window(hwnd);
    if let Err(err) = save_settings(&state.settings) {
        show_error(hwnd, &format!("Settings save error: {err}"));
    }
}

fn on_font_size(hwnd: HWND, data: &mut SettingsData) {
    let state = unsafe { &mut *data.state };
    let combo = unsafe { GetDlgItem(hwnd, IDC_COMBO_FONT_SIZE) };
    let index = unsafe { SendMessageW(combo, CB_GETCURSEL, 0, 0) } as usize;
    state.settings.tray_icon_font_size = *FONT_SIZE_OPTIONS.get(index).unwrap_or(&0);

    if let Err(err) = save_settings(&state.settings) {
        show_error(hwnd, &format!("Could not save settings: {err}"));
        return;
    }

    update_previews(data);
    refresh_tray_icons(main_hwnd(hwnd), state);
}

fn on_font_weight(hwnd: HWND, data: &mut SettingsData) {
    let state = unsafe { &mut *data.state };
    let combo = unsafe { GetDlgItem(hwnd, IDC_COMBO_FONT_WEIGHT) };
    let index = unsafe { SendMessageW(combo, CB_GETCURSEL, 0, 0) } as usize;
    state.settings.tray_icon_font_weight = *FONT_WEIGHT_OPTIONS
        .get(index)
        .unwrap_or(&DEFAULT_TRAY_FONT_WEIGHT);

    if let Err(err) = save_settings(&state.settings) {
        show_error(hwnd, &format!("Could not save settings: {err}"));
        return;
    }

    update_previews(data);
    refresh_tray_icons(main_hwnd(hwnd), state);
}

fn on_apply(hwnd: HWND, data: &mut SettingsData) {
    let state = unsafe { &mut *data.state };
    let text = get_control_text(hwnd, IDC_EDIT_INTERVAL);
    state.settings.refresh_interval_seconds =
        parse_refresh_interval_seconds(&text, state.settings.refresh_interval_seconds);

    if let Err(err) = save_settings(&state.settings) {
        show_error(hwnd, &format!("Could not save settings: {err}"));
        return;
    }

    set_refresh_interval(state, state.settings.refresh_interval_seconds);
}

fn on_restore_defaults(hwnd: HWND, data: &mut SettingsData) {
    let state = unsafe { &mut *data.state };
    let s = &mut state.settings;
    s.tray_icon_ram_enabled = true;
    s.tray_icon_cpu_enabled = true;
    s.tray_icon_ram_bg = DEFAULT_TRAY_RAM_BG;
    s.tray_icon_ram_fg = DEFAULT_TRAY_RAM_FG;
    s.tray_icon_cpu_bg = DEFAULT_TRAY_CPU_BG;
    s.tray_icon_cpu_fg = DEFAULT_TRAY_CPU_FG;
    s.tray_icon_cpu_usage_enabled = true;
    s.tray_icon_cpu_usage_bg = DEFAULT_TRAY_CPU_USAGE_BG;
    s.tray_icon_cpu_usage_fg = DEFAULT_TRAY_CPU_USAGE_FG;
    s.tray_icon_font_size = DEFAULT_TRAY_ICON_FONT_SIZE;
    s.tray_icon_font_weight = DEFAULT_TRAY_FONT_WEIGHT;
    s.tray_icon_thermal_red = false;

    if let Err(err) = save_settings(s) {
        show_error(hwnd, &format!("Could not save settings: {err}"));
        return;
    }

    sync_controls(hwnd, data);
    let tab = unsafe { GetDlgItem(hwnd, IDC_TAB) };
    let page = unsafe { SendMessageW(tab, TCM_GETCURSEL, 0, 0) } as usize;
    show_page(hwnd, data, page);

    refresh_tray_icons(main_hwnd(hwnd), state);
}

fn apply_autostart(hwnd: HWND, state: &AppState) {
    match std::env::current_exe() {
        Ok(exe) => {
            if let Err(err) = set_autostart(
                state.settings.start_on_windows,
                state.settings.start_in_background,
                &exe,
            ) {
                show_error(hwnd, &format!("Autostart update error: {err}"));
            }
        }
        Err(err) => show_error(hwnd, &format!("Could not read executable path: {err}")),
    }
}
