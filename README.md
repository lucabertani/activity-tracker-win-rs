# Activity Tracker (Rust)

Monitor total RAM usage, total CPU load, average CPU core temperature and
per-core thermal throttling (HWiNFO-style) from the system tray.

The window is GPU-rendered with [GPUI](https://www.gpui.rs) (Zed's UI
framework, via [gpui-kit](https://github.com/longbridge/gpui-kit)): native
code, no web engine. Processes are grouped by name; click a column's sort
icon to sort, double-click a group (or press Enter) to expand it, `Del`
terminates the selection, `Ctrl+F` searches. Settings open in a side panel
and apply immediately.

> **Don't want to compile?** Grab a prebuilt zip from the
> [latest release](https://github.com/lucabertani/activity-tracker-win-rs/releases/latest)
> (self-contained, no VC++ redistributable needed; unzip and run):
> - `activity-tracker-win-rs-windows-x64.zip` — both GUIs, switchable in Settings (~30 MB).
> - `activity-tracker-win-rs-light-windows-x64.zip` — Win32 GUI only, no GPUI compiled
>   in, much smaller (~1 MB). There is only one interface to pick from, so
>   the "switch interface" option is hidden.
>
> Real temperatures need the free [PawnIO](https://pawnio.eu) driver, installed
> separately — see
> [below](#cpu-temperature-and-thermal-throttling-driver).

## Requirements

- Windows 10/11 x64
- [Rust](https://rustup.rs) with the MSVC toolchain (`rustup default stable-x86_64-pc-windows-msvc`)
- Visual Studio Build Tools (C++), or Visual Studio with "Desktop development with C++"

## Build

```bash
cargo build --release
```

Resulting executable: `target\release\activity-tracker-win-rs.exe`
(self-contained, no VC++ redistributable needed).

The first build compiles GPUI and takes a few minutes, and the resulting
executable is the bigger one (~30 MB). To build the small, Win32-only
"light" executable instead (no GPUI code compiled in at all, ~1 MB):

```bash
cargo build --release --no-default-features --features gui-win32
```

With this feature set the "Use the new interface" / "New interface" toggle
is hidden automatically in both GUIs (`can_switch_ui`), since GPUI isn't
compiled in to switch to. The GitHub Actions workflow
(`.github/workflows/build-windows.yml`) builds both variants on every run
and, on release, attaches `activity-tracker-win-rs-windows-x64.zip` and
`activity-tracker-win-rs-light-windows-x64.zip` (exe + `driver/` folder) to the
same GitHub release.

Code layout (Cargo workspace):

| Crate | Contents |
|---|---|
| `crates/tracker-core` | model, process rows, list state (search/sort/groups): no OS, no GUI |
| `crates/tracker-platform` | Windows: monitors, MSR driver access, sampler (one tokio task per reading), settings, autostart, elevation, tray |
| `crates/tracker-gui-gpui` | the GPUI frontend (default) |
| `crates/tracker-gui-win32` | the legacy Win32 frontend (fallback) |
| root package | `main.rs`: elevation, frontend selection |

## Run

1. Double-click `target\release\activity-tracker-win-rs.exe`. If the
   temperature driver (PawnIO) is installed, the app restarts itself
   elevated: confirm the UAC dialog to get CPU temperatures, or decline to
   run without them.
2. The main window opens. If you don't see it: look for the icon in the
   tray (the `^` arrow next to the clock) and double-click it.
3. From a terminal: `target\release\activity-tracker-win-rs.exe`, with
   optional flags:
   - `--background`: start hidden in the tray;
   - `--legacy-ui`: use the classic Win32 window instead of the GPUI one
     for this run (the app also falls back to it automatically when GPUI
     cannot start, e.g. without a DirectX 11 capable GPU);
   - `--no-elevate`: never ask for elevation (no temperatures).

**New or classic interface.** The GPUI window looks better but costs
about 120 MB of RAM; the classic Win32 window needs about 16 MB and less
CPU. Switch in the settings ("New interface" in the GPUI panel, "Use the new
interface" in the classic window): after you confirm, the app saves the
choice and restarts itself with the other interface.

**Theme.** Choose **Auto (system)**, **Light** or **Dark** in Settings
(in either interface). Changes apply immediately. Auto is the default and
follows Windows' app color mode, including changes while the app is running.
The choice is saved in `%APPDATA%\ActivityTracker\settings.json` as
`"theme": "auto"`, `"theme": "light"` or `"theme": "dark"`. Existing config
files without `theme` keep following the system. To edit the JSON manually,
close the app first and restart it afterwards. Tray icon colors remain
independently configurable.

**CPU load.** The "CPU load" card / header label and tray icon show the busy
share of the whole CPU over the last refresh interval: the per-core loads
summed and weighted, so 100% means every logical core saturated and 50% half
the total capacity in use (all cores at 50%, or half of them at 100%). It is
the `% Processor Time` counter of Performance Monitor, the same figure Task
Manager shows since its 2025 "standard metrics" update; older Task Manager
builds showed the frequency-scaled `% Processor Utility` instead (now the
optional "CPU Utility" column), which reads higher while boosting. Each
tray icon (RAM, CPU temperature, CPU load) can be turned on or off and given
its own colors in Settings; the CPU load icon is on by default, dark blue.
Every refresh runs each reading (temperatures, CPU load, memory, process
list) as its own tokio task, so a slow one never holds up the others.

Closing or minimizing the window sends the app to the tray. The GPUI window
is actually closed then and recreated on the next double-click.

## CPU temperature and thermal throttling (driver)

Real per-core MSR reads go through the **PawnIO** driver (signed and actively
maintained; the bundled module exposes only two read-only MSRs — see
[`driver/README.md`](driver/README.md) for why the old WinRing0 driver was
dropped). **Install it once** (admin/UAC required):

1. Download the **Official edition** installer from <https://pawnio.eu> and
   run it as administrator.
2. Verify it is installed:
   ```powershell
   Get-ItemProperty HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO
   ```
3. The driver loads by itself when the app opens it. It is admin-only, so
   the app automatically restarts itself elevated (UAC) when it finds the
   driver — see below.

To uninstall, use "Apps and features" (PawnIO entry) or the installer.

See [`driver/README.md`](driver/README.md) for details.

Without the driver (or without elevation) temperature and throttling are
`n/a`: Windows reports fixed nominal clocks to user mode, so there is no
reliable fallback. With the driver, a background thread samples the thermal
MSRs of every physical core twice a second, like HWiNFO:

- **thermal throttling** (red warning): core thermal status
  (`IA32_THERM_STATUS` bit 0), package thermal status
  (`IA32_PACKAGE_THERM_STATUS` bit 0) or PROCHOT# (bit 2, often asserted by
  the laptop's embedded controller). A single core is enough, and a burst
  between two UI refreshes is kept visible for 5 seconds;
- **power limit** (bit 10): shown in the tooltip, not as throttling;
- average temperature over the physical cores (`TjMax` minus the digital
  readout, `TjMax` from `IA32_TEMPERATURE_TARGET`), package temperature and
  effective clock (APERF/MPERF).

## Application icon

The executable embeds `assets/activity-tracker.ico`, a transparent, 32-bit
icon with ten sizes from 16 to 256 px for Explorer, shortcuts and the
application windows. Preview: `assets/activity-tracker.png`.
To regenerate both files on Windows (no extra dependencies):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File assets/generate-icon.ps1
```

## Tests and diagnostics

```bash
cargo test                          # unit/integration tests
cargo run --example msr_probe       # per-core status bits, temperatures, clocks (requires the driver + admin)
cargo run --example tray_probe      # tray host thread alone
```

## Notes

- Close the app before rebuilding: Windows locks the running exe
  (`cargo build` fails with "Access is denied").
- Autostart: tick "Start automatically with Windows" and "Start in
  background" in the app window. It registers a Task Scheduler logon task
  ("Run with highest privileges"): the app starts elevated at every logon
  with no UAC prompt, so temperatures work right away. A manual double-click
  always shows the window; only the autostart launch starts hidden.
- Security: the old WinRing0 driver (CVE-2020-14979, any local process could
  read/write MSRs and memory) has been replaced by the signed PawnIO driver,
  which exposes only whitelisted read-only MSR access; see `driver/README.md`.