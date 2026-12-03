use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use winit::event_loop::EventLoopProxy;

use crate::event::UserEvent;
use crate::workspace::PaneId;

/// A request to resolve the working directories of the given shell processes.
struct CwdRequest {
    panes: Vec<(PaneId, u32)>,
}

/// Resolve process working directories on a worker thread.
///
/// Reading a process cwd with `sysinfo` takes a full process snapshot on
/// Windows. Doing that on the UI thread every poll introduced a periodic stall
/// while the user was typing, so the scan lives here instead.
#[derive(Clone)]
pub struct CwdWorker {
    sender: Sender<CwdRequest>,
}

impl CwdWorker {
    pub fn spawn(proxy: EventLoopProxy<UserEvent>) -> Option<Self> {
        let (sender, receiver) = mpsc::channel::<CwdRequest>();

        thread::Builder::new()
            .name("cwd-watcher".into())
            .spawn(move || {
                let Ok(mut system) = System::new() else {
                    log::warn!("could not initialize the cwd watcher");
                    return;
                };

                while let Ok(mut request) = receiver.recv() {
                    // A slow scan should not make the UI work through every
                    // queued poll; only the newest pane list matters.
                    while let Ok(newer) = receiver.try_recv() {
                        request = newer;
                    }
                    if request.panes.is_empty() {
                        continue;
                    }

                    run(&mut system, &request, &proxy);
                }
            })
            .ok()
            .map(|_| Self { sender })
    }

    pub fn request(&self, panes: Vec<(PaneId, u32)>) -> bool {
        self.sender.send(CwdRequest { panes }).is_ok()
    }
}

fn run(system: &mut System, request: &CwdRequest, proxy: &EventLoopProxy<UserEvent>) {
    let pids: Vec<Pid> = request
        .panes
        .iter()
        .map(|(_, pid)| Pid::from_u32(*pid))
        .collect();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        false,
        ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
    );

    let mut updates = Vec::new();
    for (pane, pid) in &request.panes {
        if let Some(cwd) = system.process(Pid::from_u32(*pid)).and_then(process_cwd) {
            updates.push((*pane, cwd));
        }
    }

    let _ = proxy.send_event(UserEvent::CwdsLoaded { updates });
}

fn process_cwd(process: &sysinfo::Process) -> Option<PathBuf> {
    process.cwd().map(std::path::Path::to_path_buf)
}
