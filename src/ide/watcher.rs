//! Lightweight background file & workspace watcher for Agent IDE.
//!
//! Monitors open editor tabs and active workspace directory snapshots with
//! bounded, low-CPU polling so external edits (especially from coding agents!)
//! auto-reload clean buffers, flag conflicts on dirty buffers, and keep the
//! file tree / Git status / Diff panel fresh automatically.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, SystemTime};

use winit::event_loop::EventLoopProxy;

use crate::event::UserEvent;

const POLL_INTERVAL: Duration = Duration::from_millis(750);
const MAX_WATCHED_DIRS: usize = 128;

#[derive(Clone, Debug)]
pub enum WatchCommand {
    UpdateTargets {
        root: PathBuf,
        expanded_dirs: Vec<PathBuf>,
        open_files: Vec<PathBuf>,
    },
    Shutdown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn stat_file(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

fn dir_fingerprint(dir: &Path) -> Option<(Option<SystemTime>, usize, u64)> {
    let meta = fs::metadata(dir).ok()?;
    let modified = meta.modified().ok();
    let entries = fs::read_dir(dir).ok()?;
    let mut count = 0usize;
    let mut hash = 14695981039346656037u64;
    for entry in entries.filter_map(Result::ok) {
        count += 1;
        let name = entry.file_name();
        for &b in name.to_string_lossy().as_bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(1099511628211);
        }
    }
    Some((modified, count, hash))
}

pub struct IdeFileWatcher {
    tx: Sender<WatchCommand>,
}

impl IdeFileWatcher {
    pub fn spawn(proxy: EventLoopProxy<UserEvent>) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<WatchCommand>();
        thread::Builder::new()
            .name("ide-file-watcher".into())
            .spawn(move || watcher_loop(rx, proxy))
            .ok()?;
        Some(Self { tx })
    }

    pub fn update_targets(
        &self,
        root: PathBuf,
        expanded_dirs: Vec<PathBuf>,
        open_files: Vec<PathBuf>,
    ) {
        let _ = self.tx.send(WatchCommand::UpdateTargets {
            root,
            expanded_dirs,
            open_files,
        });
    }
}

impl Drop for IdeFileWatcher {
    fn drop(&mut self) {
        let _ = self.tx.send(WatchCommand::Shutdown);
    }
}

fn watcher_loop(rx: Receiver<WatchCommand>, proxy: EventLoopProxy<UserEvent>) {
    let mut root = PathBuf::new();
    let mut watched_dirs: Vec<PathBuf> = Vec::new();
    let mut open_files: Vec<PathBuf> = Vec::new();
    let mut file_stamps: HashMap<PathBuf, Option<FileStamp>> = HashMap::new();
    let mut dir_stamps: HashMap<PathBuf, Option<(Option<SystemTime>, usize, u64)>> = HashMap::new();

    loop {
        // Drain pending target updates without blocking past POLL_INTERVAL.
        match rx.recv_timeout(POLL_INTERVAL) {
            Ok(mut cmd) => {
                loop {
                    match cmd {
                        WatchCommand::Shutdown => return,
                        WatchCommand::UpdateTargets {
                            root: new_root,
                            expanded_dirs,
                            open_files: new_files,
                        } => {
                            let root_changed = new_root != root;
                            root = new_root;
                            open_files = new_files;
                            watched_dirs.clear();
                            if root.is_dir() {
                                watched_dirs.push(root.clone());
                            }
                            for d in expanded_dirs.into_iter().take(MAX_WATCHED_DIRS) {
                                if d != root && d.is_dir() {
                                    watched_dirs.push(d);
                                }
                            }
                            if root_changed {
                                dir_stamps.clear();
                            }
                            // Seed stamps for newly added files/dirs so initial sync doesn't false-fire.
                            for f in &open_files {
                                file_stamps.entry(f.clone()).or_insert_with(|| stat_file(f));
                            }
                            file_stamps.retain(|k, _| open_files.contains(k));
                            for d in &watched_dirs {
                                dir_stamps
                                    .entry(d.clone())
                                    .or_insert_with(|| dir_fingerprint(d));
                            }
                            dir_stamps.retain(|k, _| watched_dirs.contains(k));
                        }
                    }
                    match rx.try_recv() {
                        Ok(next) => cmd = next,
                        Err(_) => break,
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        if root.as_os_str().is_empty() && open_files.is_empty() {
            continue;
        }

        let mut modified_files = Vec::new();
        for f in &open_files {
            let now_stamp = stat_file(f);
            let changed = match file_stamps.get(f) {
                Some(prev) => *prev != now_stamp,
                None => false,
            };
            file_stamps.insert(f.clone(), now_stamp);
            if changed {
                modified_files.push(f.clone());
            }
        }

        let mut tree_changed = false;
        for d in &watched_dirs {
            let now_fp = dir_fingerprint(d);
            if let Some(prev) = dir_stamps.get(d)
                && *prev != now_fp
            {
                tree_changed = true;
            }
            dir_stamps.insert(d.clone(), now_fp);
        }

        // Also detect newly modified files directly inside watched dirs for Follow Agent!
        if (!modified_files.is_empty() || tree_changed)
            && proxy
                .send_event(UserEvent::IdeFilesChanged {
                    root: root.clone(),
                    modified_files,
                    tree_changed,
                })
                .is_err()
        {
            return;
        }
    }
}
