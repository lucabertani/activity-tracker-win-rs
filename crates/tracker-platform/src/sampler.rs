//! Periodic system sampling off the UI thread. Every tick runs each reading
//! (thermal status, CPU load, memory, process list) as its own tokio
//! blocking task, so they proceed in parallel and a slow one (the process
//! enumeration, or the CPU load waiting for its measuring window) never
//! holds up the others. Frontends receive one [`Snapshot`] per tick through
//! a callback and forward it into their own event loop.

use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;

use crate::model::{CpuUsage, ProcessInfo, ThermalStatus};
use crate::monitor::cpu::CpuThrottleMonitor;
use crate::monitor::cpu_usage::CpuUsageMonitor;
use crate::monitor::memory::total_memory_status;
use crate::monitor::processes::snapshot_processes;

/// One blocking thread per kind of reading, at most.
const READER_THREADS: usize = 4;

/// One refresh tick worth of readings.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// Load percent as Task Manager shows it.
    pub ram_percent: u32,
    pub total_ram_bytes: u64,
    /// System-wide resident memory (kernel, drivers, shared pages included).
    pub ram_in_use_bytes: u64,
    /// `None` while process sampling is paused (no window to show them).
    pub processes: Option<Vec<ProcessInfo>>,
    pub thermal: ThermalStatus,
    /// Load since the previous tick; `None` if the counters are unreadable.
    pub cpu_usage: Option<CpuUsage>,
}

enum Command {
    SetInterval(Duration),
    IncludeProcesses(bool),
    RefreshNow,
}

/// Owns the sampling thread; stops and joins it on drop.
pub struct Sampler {
    commands: Option<UnboundedSender<Command>>,
    thread: Option<JoinHandle<()>>,
}

impl Sampler {
    /// Starts sampling right away, then every `interval`.
    pub fn start(
        interval: Duration,
        include_processes: bool,
        on_snapshot: impl FnMut(Snapshot) + Send + 'static,
    ) -> Self {
        let (commands, receiver) = mpsc::unbounded_channel();
        let thread = std::thread::Builder::new()
            .name("sampler".into())
            .spawn(move || {
                // The readings are blocking system calls: a current-thread
                // runtime drives the ticks here and hands each reading to
                // tokio's blocking pool.
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .max_blocking_threads(READER_THREADS)
                    .thread_name("sampler-reader")
                    .build()
                else {
                    return;
                };
                runtime.block_on(run(interval, include_processes, receiver, on_snapshot));
            })
            .ok();
        Self {
            commands: Some(commands),
            thread,
        }
    }

    pub fn set_interval(&self, interval: Duration) {
        self.send(Command::SetInterval(interval));
    }

    /// Process enumeration is the expensive part: pause it while no window
    /// shows the list (the tray only needs RAM and CPU). Resuming samples
    /// immediately.
    pub fn include_processes(&self, include: bool) {
        self.send(Command::IncludeProcesses(include));
    }

    pub fn refresh_now(&self) {
        self.send(Command::RefreshNow);
    }

    fn send(&self, command: Command) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        // Closing the channel ends the loop at its next wait.
        self.commands = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The monitors that keep state between ticks, shared with the reader tasks.
struct Monitors {
    thermal: Arc<Mutex<CpuThrottleMonitor>>,
    usage: Arc<Mutex<CpuUsageMonitor>>,
}

async fn run(
    mut interval: Duration,
    mut include_processes: bool,
    mut commands: UnboundedReceiver<Command>,
    mut on_snapshot: impl FnMut(Snapshot),
) {
    let monitors = Monitors {
        thermal: Arc::new(Mutex::new(CpuThrottleMonitor::new())),
        usage: Arc::new(Mutex::new(CpuUsageMonitor::new())),
    };
    loop {
        on_snapshot(sample(&monitors, include_processes).await);

        // Wait for the next tick; commands may arrive meanwhile.
        let mut deadline = Instant::now() + interval;
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(deadline) => break,
                command = commands.recv() => match command {
                    None => return,
                    Some(Command::RefreshNow) => break,
                    Some(Command::SetInterval(new)) => {
                        interval = new;
                        deadline = Instant::now() + interval;
                    }
                    Some(Command::IncludeProcesses(on)) => {
                        let resumed = on && !include_processes;
                        include_processes = on;
                        if resumed {
                            break;
                        }
                    }
                },
            }
        }
    }
}

/// One tick: every reading in its own task, all awaited together.
async fn sample(monitors: &Monitors, include_processes: bool) -> Snapshot {
    let processes = async move {
        if !include_processes {
            return None;
        }
        blocking(|| {
            total_memory_status()
                .ok()
                .map(|(_, total, _)| snapshot_processes(total))
        })
        .await
        .flatten()
    };
    let (thermal, cpu_usage, memory, processes) = tokio::join!(
        with_monitor(&monitors.thermal, |cpu| cpu.refresh().clone()),
        with_monitor(&monitors.usage, CpuUsageMonitor::refresh),
        blocking(|| total_memory_status().ok()),
        processes,
    );

    let thermal = thermal.unwrap_or_default();
    let cpu_usage = cpu_usage.flatten();
    let Some((ram_percent, total, available)) = memory.flatten() else {
        return Snapshot {
            thermal,
            cpu_usage,
            ..Snapshot::default()
        };
    };
    Snapshot {
        ram_percent,
        total_ram_bytes: total,
        ram_in_use_bytes: total.saturating_sub(available),
        processes,
        thermal,
        cpu_usage,
    }
}

/// Runs `read` on the blocking pool; `None` if it panicked.
async fn blocking<R: Send + 'static>(read: impl FnOnce() -> R + Send + 'static) -> Option<R> {
    tokio::task::spawn_blocking(read).await.ok()
}

/// [`blocking`] with exclusive access to a stateful monitor.
async fn with_monitor<T: Send + 'static, R: Send + 'static>(
    monitor: &Arc<Mutex<T>>,
    read: impl FnOnce(&mut T) -> R + Send + 'static,
) -> Option<R> {
    let monitor = Arc::clone(monitor);
    blocking(move || read(&mut monitor.lock().unwrap_or_else(PoisonError::into_inner))).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc as std_mpsc;

    #[test]
    fn delivers_snapshots_with_every_reading() {
        let (tx, rx) = std_mpsc::channel();
        let sampler = Sampler::start(Duration::from_secs(60), true, move |snapshot| {
            let _ = tx.send(snapshot);
        });

        let first = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("first snapshot");
        assert!(first.total_ram_bytes > 0);
        assert!(first.ram_percent <= 100);
        assert!(first.processes.is_some_and(|list| !list.is_empty()));
        let usage = first.cpu_usage.expect("CPU load on the first tick");
        assert!((0.0..=100.0).contains(&usage.total_percent));

        // A manual refresh does not wait for the 60 s interval, and pausing
        // the process list leaves the other readings in place.
        sampler.include_processes(false);
        sampler.refresh_now();
        let second = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("refreshed snapshot");
        assert!(second.processes.is_none());
        assert!(second.cpu_usage.is_some());
        assert!(second.total_ram_bytes > 0);

        // Dropping stops and joins the thread.
        drop(sampler);
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }
}
