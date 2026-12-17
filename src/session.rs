//! Session persistence: open tabs, splits, working directories, window
//! geometry and terminal scrollback.
//!
//! Metadata lives in `session.json`; scrollback is stored as one ANSI file per
//! pane so startup only has to parse the small JSON and each pane can load its
//! history when it is actually spawned. Writes happen on a dedicated worker
//! thread: the UI only snapshots cheap metadata and, for full saves, clones the
//! alacritty grids.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{Color, NamedColor};
use serde::{Deserialize, Serialize};

use crate::config::config_path;
use crate::term::GridSize;
use crate::term::color::Theme;

pub const SESSION_VERSION: u32 = 1;
const MAX_SESSION_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_SCROLLBACK_BYTES: u64 = 16 * 1024 * 1024;

/// Marker at the start of every scrollback file written by the current format.
/// Files without it come from the first implementation, which also saved the
/// blank rows below the cursor, so they are sanitized when they are read.
pub(crate) const SCROLLBACK_MAGIC: &str = "\x1b[0m\x1b[0m";

/// Everything needed to recreate the main window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionState {
    #[serde(default = "current_version")]
    pub version: u32,
    pub window: Option<SavedWindow>,
    pub active_tab: usize,
    pub tabs: Vec<SavedTab>,
    pub collapsed_tabs: Vec<usize>,
    #[serde(default)]
    pub sidebar_width: Option<f32>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            version: SESSION_VERSION,
            window: None,
            active_tab: 0,
            tabs: Vec::new(),
            collapsed_tabs: Vec::new(),
            sidebar_width: None,
        }
    }
}

fn current_version() -> u32 {
    SESSION_VERSION
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedWindow {
    pub width: f32,
    pub height: f32,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub maximized: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedTab {
    pub title: Option<String>,
    pub custom_title: Option<String>,
    pub pinned: bool,
    pub focused: usize,
    pub layout: SavedLayout,
    pub panes: Vec<SavedPane>,
}

impl Default for SavedTab {
    fn default() -> Self {
        Self {
            title: None,
            custom_title: None,
            pinned: false,
            focused: 0,
            layout: SavedLayout::Leaf { index: 0 },
            panes: Vec::new(),
        }
    }
}

/// Last visible grid of a pane. Persisted so the next startup can start the
/// shell at the right size before the renderer knows the new cell metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedGrid {
    pub cols: usize,
    pub lines: usize,
}

impl SavedGrid {
    pub fn is_valid(self) -> bool {
        (2..=GridSize::MAX_COLS).contains(&self.cols)
            && (1..=GridSize::MAX_LINES).contains(&self.lines)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedPane {
    pub key: u64,
    pub profile_id: String,
    pub cwd: Option<String>,
    #[serde(default)]
    pub grid: Option<SavedGrid>,
    /// Command to run after restoring a pane that was still starting when the
    /// session was saved (for example, an agent launch).
    #[serde(default)]
    pub initial_command: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedLayout {
    Leaf {
        index: usize,
    },
    Split {
        direction: SavedDirection,
        ratio: f32,
        first: Box<SavedLayout>,
        second: Box<SavedLayout>,
    },
}

impl Default for SavedLayout {
    fn default() -> Self {
        Self::Leaf { index: 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedDirection {
    Left,
    Right,
    Up,
    Down,
}

/// A terminal grid cloned on the UI thread and converted to ANSI by the writer.
pub struct ScrollbackSource {
    pub key: u64,
    pub grid: Grid<Cell>,
    pub size: GridSize,
    pub theme: Theme,
}

pub struct SaveJob {
    pub state: SessionState,
    /// Every pane key referenced by `state`. Files outside this set are stale.
    pub keys: Vec<u64>,
    pub scrollbacks: Vec<ScrollbackSource>,
}

struct Queue {
    job: Option<SaveJob>,
    stop: bool,
}

/// Background writer. Only the latest queued job matters, so a slow disk never
/// builds an unbounded backlog while the terminal is producing output.
pub struct SessionWriter {
    _lock: fs::File,
    queue: Arc<(Mutex<Queue>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl SessionWriter {
    pub fn new() -> Option<Self> {
        let root = session_root()?;
        match Self::open(&root) {
            Ok(writer) => Some(writer),
            Err(error) => {
                log::warn!(
                    "session persistence unavailable in {}: {error:#}",
                    root.display()
                );
                None
            }
        }
    }

    fn open(root: &Path) -> anyhow::Result<Self> {
        fs::create_dir_all(root)?;
        // Keep the lock file in place: deleting it would let another process
        // lock a different file while the current writer still owns this one.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("session.lock"))?;
        lock.try_lock()?;

        let queue = Arc::new((
            Mutex::new(Queue {
                job: None,
                stop: false,
            }),
            Condvar::new(),
        ));
        let thread_queue = queue.clone();
        let root = root.to_path_buf();
        let handle = std::thread::Builder::new()
            .name("session-writer".into())
            .spawn(move || writer_loop(root, thread_queue))?;

        Ok(Self {
            _lock: lock,
            queue,
            handle: Some(handle),
        })
    }

    pub fn request(&self, job: SaveJob) {
        let (lock, condvar) = &*self.queue;
        if let Ok(mut queue) = lock.lock() {
            if let Some(pending) = queue.job.as_mut() {
                // Keep every pane that changed between requests. Replacing the
                // whole job would drop scrollback for panes that were queued
                // while the writer was busy.
                pending.state = job.state;
                pending.keys = job.keys;
                for source in job.scrollbacks {
                    if let Some(existing) = pending
                        .scrollbacks
                        .iter_mut()
                        .find(|existing| existing.key == source.key)
                    {
                        *existing = source;
                    } else {
                        pending.scrollbacks.push(source);
                    }
                }
            } else {
                queue.job = Some(job);
            }
            condvar.notify_one();
        }
    }
}

impl Drop for SessionWriter {
    fn drop(&mut self) {
        let (lock, condvar) = &*self.queue;
        if let Ok(mut queue) = lock.lock() {
            queue.stop = true;
            condvar.notify_one();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        // Explicitly unlock the open file description before closing our fd:
        // on Unix, a concurrently forked child process transiently shares the
        // file description until `exec`, so `close` alone would not release
        // `flock` until the child completes `exec`.
        let _ = self._lock.unlock();
    }
}

fn writer_loop(root: PathBuf, queue: Arc<(Mutex<Queue>, Condvar)>) {
    loop {
        let job = {
            let (lock, condvar) = &*queue;
            let mut guard = match lock.lock() {
                Ok(guard) => guard,
                Err(_) => return,
            };
            loop {
                if let Some(job) = guard.job.take() {
                    break Some(job);
                }
                if guard.stop {
                    break None;
                }
                guard = match condvar.wait(guard) {
                    Ok(guard) => guard,
                    Err(_) => return,
                };
            }
        };

        let Some(job) = job else {
            break;
        };
        if let Err(error) = write_job(&root, job) {
            log::warn!("session save failed: {error:#}");
        }
    }
}

fn write_job(root: &Path, job: SaveJob) -> anyhow::Result<()> {
    let scrollback_dir = root.join("session-scrollback");
    fs::create_dir_all(&scrollback_dir)?;

    for source in job.scrollbacks {
        let Some(ansi) = ansi_from_grid(&source.grid, source.size, source.theme) else {
            continue;
        };
        let path = scrollback_dir.join(format!("{:016x}.ansi", source.key));
        // Always rewrite, even when there is no history left, so an old file
        // cannot resurrect content that has since been cleared.
        write_atomic(&path, ansi.as_bytes())?;
    }

    let metadata = serde_json::to_vec_pretty(&job.state)?;
    write_atomic(&root.join("session.json"), &metadata)?;

    let keep: HashSet<u64> = job.keys.into_iter().collect();
    if let Ok(entries) = fs::read_dir(&scrollback_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("ansi") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let Ok(key) = u64::from_str_radix(stem, 16) else {
                continue;
            };
            if !keep.contains(&key) {
                let _ = fs::remove_file(&path);
            }
        }
    }

    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = path.with_extension("tmp");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    {
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        let _ = file.sync_all();
    }
    fs::rename(&temp, path)
}

pub fn session_root() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("F_TERMINAL_SESSION_DIR") {
        let path = PathBuf::from(path);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }
    let config = config_path()?;
    config.parent().map(Path::to_path_buf)
}

pub fn session_path() -> Option<PathBuf> {
    session_root().map(|root| root.join("session.json"))
}

pub fn scrollback_path(key: u64) -> Option<PathBuf> {
    session_root().map(|root| {
        root.join("session-scrollback")
            .join(format!("{key:016x}.ansi"))
    })
}

pub fn load() -> Option<SessionState> {
    let path = session_path()?;
    let metadata = fs::metadata(&path).ok()?;
    if metadata.len() > MAX_SESSION_BYTES {
        log::warn!(
            "ignoring oversized session file {} ({} bytes)",
            path.display(),
            metadata.len()
        );
        return None;
    }

    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            log::warn!("could not read {}: {error}", path.display());
            return None;
        }
    };
    match serde_json::from_str::<SessionState>(&text) {
        Ok(state) if state.version == SESSION_VERSION => Some(state),
        Ok(state) => {
            log::warn!(
                "ignoring session file version {} (expected {})",
                state.version,
                SESSION_VERSION
            );
            None
        }
        Err(error) => {
            log::warn!("could not parse {}: {error}", path.display());
            None
        }
    }
}

/// Read a pane's saved scrollback. Called only when that pane is spawned, so
/// inactive tabs do not pay the I/O cost at startup.
pub fn read_scrollback(path: &Path) -> Option<Vec<u8>> {
    let file = fs::File::open(path).ok()?;
    match read_scrollback_file(file, MAX_SCROLLBACK_BYTES) {
        Ok(bytes) => bytes,
        Err(error) => {
            log::warn!("could not read {}: {error}", path.display());
            None
        }
    }
}

fn read_scrollback_file(mut file: fs::File, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    let magic = SCROLLBACK_MAGIC.as_bytes();
    let size = file.metadata()?.len();
    if size <= limit {
        let mut bytes = Vec::new();
        file.take(limit).read_to_end(&mut bytes)?;
        return Ok(if bytes.starts_with(magic) {
            (bytes.len() > magic.len()).then_some(bytes)
        } else {
            decode_scrollback(&bytes)
        });
    }

    // Older versions could write oversized exports in this format. Each
    // complete row begins with its own SGR state, so the tail can be replayed.
    let Some(tail_bytes) = limit.checked_sub(magic.len() as u64) else {
        return Ok(None);
    };
    let mut prefix = [0; SCROLLBACK_MAGIC.len()];
    file.read_exact(&mut prefix)?;
    let tail_start = size.saturating_sub(tail_bytes + 1);
    file.seek(SeekFrom::Start(tail_start))?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    let Some(partial_row_end) = bytes.iter().position(|byte| *byte == b'\n') else {
        log::warn!("could not recover a complete scrollback row from the end of a saved history");
        return Ok(None);
    };
    let tail = &bytes[partial_row_end + 1..];

    if prefix == magic {
        let mut output = Vec::with_capacity(magic.len() + tail.len());
        output.extend_from_slice(magic);
        output.extend_from_slice(tail);
        return Ok((!tail.is_empty()).then_some(output));
    }

    // A legacy export has no header. Recover the newest complete rows and
    // apply the same viewport sanitizing as the small-file path.
    let history = sanitize_legacy_scrollback(tail);
    Ok((!history.is_empty()).then_some(history))
}

fn decode_scrollback(bytes: &[u8]) -> Option<Vec<u8>> {
    if let Some(history) = bytes.strip_prefix(SCROLLBACK_MAGIC.as_bytes()) {
        return (!history.is_empty()).then(|| history.to_vec());
    }

    let history = sanitize_legacy_scrollback(bytes);
    (!history.is_empty()).then_some(history)
}

/// Older builds exported the whole viewport, including the blank rows after
/// the cursor and the live prompt line. Replaying that content put the new
/// prompt at the bottom of the pane and added more blank rows on every
/// restart. Trim that padding once so existing sessions heal on load.
fn sanitize_legacy_scrollback(bytes: &[u8]) -> Vec<u8> {
    let mut rows: Vec<&[u8]> = bytes
        .split(|byte| *byte == b'\n')
        .map(|row| row.strip_suffix(b"\r").unwrap_or(row))
        .collect();
    if rows.last().is_some_and(|row| row.is_empty()) {
        rows.pop();
    }

    let start = rows
        .iter()
        .position(|row| !ansi_row_is_blank(row))
        .unwrap_or(rows.len());
    rows.drain(..start);

    trim_blank_rows(&mut rows);
    // The final non-blank row was where the old shell cursor lived. The new
    // shell prints its own prompt there, so keeping it would duplicate it.
    if !rows.is_empty() {
        rows.pop();
    }
    trim_blank_rows(&mut rows);

    let mut output = Vec::new();
    for row in rows {
        output.extend_from_slice(row);
        output.extend_from_slice(b"\r\n");
    }
    output
}

fn trim_blank_rows(rows: &mut Vec<&[u8]>) {
    while rows.last().is_some_and(|row| ansi_row_is_blank(row)) {
        rows.pop();
    }
}

/// A row with only SGR escapes and whitespace has no visible content.
fn ansi_row_is_blank(mut row: &[u8]) -> bool {
    while let Some((&byte, rest)) = row.split_first() {
        match byte {
            b' ' | b'\t' => row = rest,
            b'\x1b' => {
                let Some((&b'[', rest)) = rest.split_first() else {
                    return false;
                };
                let mut index = 0;
                while index < rest.len() {
                    let byte = rest[index];
                    index += 1;
                    if (0x40..=0x7e).contains(&byte) {
                        break;
                    }
                }
                row = &rest[index..];
            }
            _ => return false,
        }
    }
    true
}

/// Turn a cloned terminal grid into the ANSI stream replayed before the shell
/// starts. Only text, colors and line breaks are emitted; OSC notifications,
/// titles and clipboard requests never reach the new terminal. Rows below the
/// cursor are the empty tail of the viewport and are left out: saving them
/// pushed the next prompt to the bottom on every relaunch.
pub fn ansi_from_grid(grid: &Grid<Cell>, size: GridSize, theme: Theme) -> Option<String> {
    ansi_from_grid_with_limit(grid, size, theme, MAX_SCROLLBACK_BYTES as usize)
}

fn ansi_from_grid_with_limit(
    grid: &Grid<Cell>,
    size: GridSize,
    theme: Theme,
    limit: usize,
) -> Option<String> {
    let columns = size.cols.min(grid.columns());
    if columns == 0 {
        return None;
    }

    let top = grid.topmost_line().0;
    let bottom = grid.bottommost_line().0;
    // The cursor row is the live prompt/input line. It is recreated by the new
    // shell, so it is not part of the history either. Trailing blank rows right
    // above the cursor are also trimmed so a restored prompt lands directly
    // after the last non-blank line instead of floating below empty padding.
    let mut end = grid.cursor.point.line.0.clamp(top, bottom + 1);
    while end > top && row_is_default_blank(&grid[Line(end - 1)], columns) {
        end -= 1;
    }
    let budget = limit.checked_sub(SCROLLBACK_MAGIC.len())?;
    let mut reversed = Vec::new();
    let mut row_ansi = String::new();

    // Work back from the prompt to retain the newest complete rows within
    // the same byte limit used by the reader.
    'rows: for line in (top..end).rev() {
        let row = &grid[Line(line)];
        row_ansi.clear();
        let remaining = budget - reversed.len();
        let mut last = 0;
        for column in 0..columns {
            if !is_default_blank(&row[Column(column)]) {
                last = column + 1;
            }
        }
        let mut current_fg = None;
        let mut current_bg = None;
        let mut current_flags = Flags::empty();
        for column in 0..last {
            let cell = &row[Column(column)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                row_ansi.push(' ');
                continue;
            }

            let (fg, bg) = if cell.flags.contains(Flags::INVERSE) {
                (cell.bg, cell.fg)
            } else {
                (cell.fg, cell.bg)
            };
            if current_fg != Some(fg) || current_bg != Some(bg) || current_flags != cell.flags {
                write_sgr(&mut row_ansi, fg, bg, cell.flags, theme);
                current_fg = Some(fg);
                current_bg = Some(bg);
                current_flags = cell.flags;
            }

            if cell.flags.contains(Flags::HIDDEN) {
                row_ansi.push(' ');
            } else {
                row_ansi.push(cell.c);
                if let Some(zerowidth) = cell.zerowidth() {
                    for character in zerowidth {
                        row_ansi.push(*character);
                    }
                }
            }
            if row_ansi.len() > remaining {
                break 'rows;
            }
        }
        row_ansi.push_str("\x1b[0m\r\n");
        if row_ansi.len() > remaining {
            break;
        }
        reversed.extend(row_ansi.bytes().rev());
    }

    // Both row and byte order are restored together, including UTF-8 bytes.
    reversed.extend(SCROLLBACK_MAGIC.bytes().rev());
    reversed.reverse();
    String::from_utf8(reversed).ok()
}

fn row_is_default_blank(row: &alacritty_terminal::grid::Row<Cell>, columns: usize) -> bool {
    (0..columns).all(|column| is_default_blank(&row[Column(column)]))
}

fn is_default_blank(cell: &Cell) -> bool {
    cell.c == ' '
        && cell.zerowidth().is_none()
        && cell.flags.is_empty()
        && cell.fg == Color::Named(NamedColor::Foreground)
        && cell.bg == Color::Named(NamedColor::Background)
}

fn write_sgr(output: &mut String, fg: Color, bg: Color, flags: Flags, theme: Theme) {
    output.push_str("\x1b[0m");
    if flags.contains(Flags::BOLD) {
        output.push_str("\x1b[1m");
    }
    if flags.contains(Flags::DIM) {
        output.push_str("\x1b[2m");
    }
    if flags.contains(Flags::ITALIC) {
        output.push_str("\x1b[3m");
    }
    if flags.intersects(Flags::ALL_UNDERLINES) {
        output.push_str("\x1b[4m");
    }
    if flags.contains(Flags::STRIKEOUT) {
        output.push_str("\x1b[9m");
    }
    if fg != Color::Named(NamedColor::Foreground) {
        push_color(output, fg, false, theme);
    }
    if bg != Color::Named(NamedColor::Background) {
        push_color(output, bg, true, theme);
    }
}

fn push_color(output: &mut String, color: Color, background: bool, theme: Theme) {
    let layer = if background { 48 } else { 38 };
    match color {
        Color::Spec(rgb) => {
            let _ = write!(output, "\x1b[{layer};2;{};{};{}m", rgb.r, rgb.g, rgb.b);
        }
        Color::Indexed(index) => {
            if let Some(rgb) = theme.ansi.get(index as usize) {
                let _ = write!(output, "\x1b[{layer};2;{};{};{}m", rgb.r, rgb.g, rgb.b);
            } else {
                let _ = write!(output, "\x1b[{layer};5;{index}m");
            }
        }
        Color::Named(named) => {
            if let Some(rgb) = named_rgb(named, theme) {
                let _ = write!(output, "\x1b[{layer};2;{};{};{}m", rgb.r, rgb.g, rgb.b);
            } else if background {
                output.push_str("\x1b[49m");
            } else {
                output.push_str("\x1b[39m");
            }
        }
    }
}

fn named_rgb(named: NamedColor, theme: Theme) -> Option<alacritty_terminal::vte::ansi::Rgb> {
    let index = match named {
        NamedColor::Black => 0,
        NamedColor::Red => 1,
        NamedColor::Green => 2,
        NamedColor::Yellow => 3,
        NamedColor::Blue => 4,
        NamedColor::Magenta => 5,
        NamedColor::Cyan => 6,
        NamedColor::White => 7,
        NamedColor::BrightBlack => 8,
        NamedColor::BrightRed => 9,
        NamedColor::BrightGreen => 10,
        NamedColor::BrightYellow => 11,
        NamedColor::BrightBlue => 12,
        NamedColor::BrightMagenta => 13,
        NamedColor::BrightCyan => 14,
        NamedColor::BrightWhite => 15,
        NamedColor::Foreground => return Some(theme.foreground),
        NamedColor::Background => return Some(theme.background),
        NamedColor::Cursor => return Some(theme.cursor),
        _ => return None,
    };
    Some(theme.ansi[index])
}

#[cfg(test)]
#[path = "tests/session.rs"]
mod tests;
