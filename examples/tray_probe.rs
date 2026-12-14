// Probe: starts the tray host alone and reports what happens.
use tracker_platform::model::{AppSettings, CpuUsage};
use tracker_platform::tray::TrayReadings;
use tracker_platform::tray_host::TrayHost;

fn main() {
    match TrayHost::start(|event| println!("event: {event:?}")) {
        Ok(host) => {
            println!("tray host started");
            let readings = TrayReadings {
                ram_percent: 42,
                cpu_usage: Some(CpuUsage {
                    total_percent: 17.0,
                    per_core_percent: vec![17.0],
                }),
                ..TrayReadings::default()
            };
            host.update(&AppSettings::default(), &readings);
            std::thread::sleep(std::time::Duration::from_secs(8));
        }
        Err(err) => println!("tray host failed: {err}"),
    }
}
