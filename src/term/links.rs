//! Terminal link detection for web URLs (`OSC 8` + plain URLs) and clickable
//! local file references (`path:line:col`, `path(line, col)`, Python
//! tracebacks, Windows/UNC/WSL paths, and `file://` URIs).

use std::collections::HashMap;
use std::fs;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Direction, Point};
use alacritty_terminal::term::Term;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::{RegexIter, RegexSearch};

const STAT_CACHE_MAX_ENTRIES: usize = 256;
const STAT_CACHE_TTL: Duration = Duration::from_millis(1_500);

/// A clickable target detected inside terminal output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalLink {
    Url(String),
    File {
        path: PathBuf,
        /// 1-based line number when present.
        line: Option<usize>,
        /// 1-based column number when present.
        col: Option<usize>,
    },
}

#[derive(Clone, Debug)]
struct CachedStat {
    checked_at: Instant,
    resolved: Option<PathBuf>,
}

/// Short-lived bounded filesystem `stat` cache keyed by `(cwd, raw_path)` so
/// hovering across characters of a token does not stall the UI thread.
#[derive(Default)]
pub struct LinkStatCache {
    entries: HashMap<(PathBuf, String), CachedStat>,
}

impl LinkStatCache {
    pub fn resolve_file(
        &mut self,
        cwd: Option<&Path>,
        raw_path: &str,
        wsl_distro: Option<&str>,
    ) -> Option<PathBuf> {
        let now = Instant::now();
        let cwd_key = cwd.map(Path::to_path_buf).unwrap_or_default();
        let key = (cwd_key, raw_path.to_owned());

        if let Some(entry) = self.entries.get(&key)
            && now.saturating_duration_since(entry.checked_at) < STAT_CACHE_TTL
        {
            return entry.resolved.clone();
        }

        let resolved = resolve_existing_file(cwd, raw_path, wsl_distro);

        if self.entries.len() >= STAT_CACHE_MAX_ENTRIES && !self.entries.contains_key(&key) {
            self.entries
                .retain(|_, v| now.saturating_duration_since(v.checked_at) < STAT_CACHE_TTL);
            if self.entries.len() >= STAT_CACHE_MAX_ENTRIES {
                self.entries.clear();
            }
        }
        self.entries.insert(
            key,
            CachedStat {
                checked_at: now,
                resolved: resolved.clone(),
            },
        );
        resolved
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileCandidate {
    pub path: String,
    pub line: Option<usize>,
    pub col: Option<usize>,
    pub char_start: usize,
    pub char_end: usize,
}

pub fn link_at_in_term_with_context<T: EventListener>(
    term: &Term<T>,
    point: Point,
    cwd: Option<&Path>,
    wsl_distro: Option<&str>,
    detect_files: bool,
    mut cache: Option<&mut LinkStatCache>,
) -> Option<(TerminalLink, RangeInclusive<Point>)> {
    // 1. Explicit OSC 8 hyperlinks first.
    if let Some(link) = term.grid()[point].hyperlink() {
        let uri = link.uri().to_owned();
        if is_url_uri(&uri) {
            let range = expand_osc8_range(term, point, &link);
            return Some((TerminalLink::Url(uri), range));
        }
        if detect_files
            && let Some((raw_path, line, col)) = parse_file_uri_with_location(&uri)
            && let Some(resolved) = resolve_cached(cwd, &raw_path, wsl_distro, cache.as_deref_mut())
        {
            let range = expand_osc8_range(term, point, &link);
            return Some((
                TerminalLink::File {
                    path: resolved,
                    line,
                    col,
                },
                range,
            ));
        }
    }

    // 2. Plain web URLs (`http://`, `https://`, `www.`, `mailto:`).
    let start = term.line_search_left(point);
    let end = term.line_search_right(point);
    static LINK_REGEX: OnceLock<Option<RegexSearch>> = OnceLock::new();
    let template = LINK_REGEX
        .get_or_init(|| RegexSearch::new(r"(?:https?://|www\.)[^\s]+|mailto:[^\s]+").ok());
    if let Some(mut regex) = template.clone() {
        for matched in RegexIter::new(start, end, Direction::Right, term, &mut regex) {
            if matched.contains(&point) {
                let text = term.bounds_to_string(*matched.start(), *matched.end());
                if let Some(uri) = normalize_url(&text) {
                    return Some((TerminalLink::Url(uri), matched));
                }
            }
        }
    }

    if !detect_files {
        return None;
    }

    // 3. Local file references (`path:line:col`, `path(line, col)`, Python
    //    tracebacks, `file://` plain text, etc.) across the wrapped logical line.
    let (points, line_text, cursor_idx) = extract_logical_line(term, point)?;
    let candidate = parse_file_candidate_at(&line_text, cursor_idx)?;
    if candidate.char_start >= points.len()
        || candidate.char_end == 0
        || candidate.char_end > points.len()
    {
        return None;
    }

    let resolved = resolve_cached(cwd, &candidate.path, wsl_distro, cache)?;
    let start_pt = points[candidate.char_start];
    let end_pt = expand_wide_end(term, points[candidate.char_end - 1]);
    Some((
        TerminalLink::File {
            path: resolved,
            line: candidate.line,
            col: candidate.col,
        },
        start_pt..=end_pt,
    ))
}

fn resolve_cached(
    cwd: Option<&Path>,
    raw_path: &str,
    wsl_distro: Option<&str>,
    cache: Option<&mut LinkStatCache>,
) -> Option<PathBuf> {
    match cache {
        Some(cache) => cache.resolve_file(cwd, raw_path, wsl_distro),
        None => resolve_existing_file(cwd, raw_path, wsl_distro),
    }
}

fn expand_osc8_range<T: EventListener>(
    term: &Term<T>,
    point: Point,
    link: &alacritty_terminal::term::cell::Hyperlink,
) -> RangeInclusive<Point> {
    let mut start = point;
    while start.column.0 > 0 {
        let previous = Point::new(start.line, Column(start.column.0 - 1));
        if term.grid()[previous]
            .hyperlink()
            .is_some_and(|other| other == *link)
        {
            start = previous;
        } else {
            break;
        }
    }

    let last_column = term.last_column().0;
    let mut end = point;
    while end.column.0 < last_column {
        let next = Point::new(end.line, Column(end.column.0 + 1));
        if term.grid()[next]
            .hyperlink()
            .is_some_and(|other| other == *link)
        {
            end = next;
        } else {
            break;
        }
    }
    start..=end
}

fn expand_wide_end<T: EventListener>(term: &Term<T>, point: Point) -> Point {
    let last_col = term.last_column().0;
    if term.grid()[point].flags.contains(Flags::WIDE_CHAR) && point.column.0 < last_col {
        Point::new(point.line, Column(point.column.0 + 1))
    } else {
        point
    }
}

/// Extract the logical wrapped line containing `target` as parallel character
/// and grid-`Point` arrays, returning the character index of `target`.
fn extract_logical_line<T: EventListener>(
    term: &Term<T>,
    target: Point,
) -> Option<(Vec<Point>, String, usize)> {
    let start = term.line_search_left(target);
    let end = term.line_search_right(target);
    let cols = term.columns();
    if cols == 0 {
        return None;
    }

    // If `target` lands on the trailing spacer of a wide character, snap left.
    let mut target = target;
    if target.column.0 > 0 && term.grid()[target].flags.contains(Flags::WIDE_CHAR_SPACER) {
        target.column.0 -= 1;
    }

    let mut points = Vec::new();
    let mut text = String::new();
    let mut cursor_idx = None;
    let grid = term.grid();

    let mut line = start.line;
    while line <= end.line {
        let first_col = if line == start.line {
            start.column.0
        } else {
            0
        };
        let last_col = if line == end.line {
            end.column.0
        } else {
            cols - 1
        };
        for col in first_col..=last_col {
            let pt = Point::new(line, Column(col));
            let cell = &grid[pt];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            if pt == target {
                cursor_idx = Some(points.len());
            }
            points.push(pt);
            text.push(if cell.flags.contains(Flags::HIDDEN) {
                ' '
            } else {
                cell.c
            });
        }
        line += 1;
    }

    Some((points, text, cursor_idx?))
}

/// Parse a local file reference covering `cursor_idx` (character offset in `line`).
pub(crate) fn parse_file_candidate_at(line: &str, cursor_idx: usize) -> Option<FileCandidate> {
    let chars: Vec<char> = line.chars().collect();
    if cursor_idx >= chars.len() || chars[cursor_idx].is_whitespace() {
        return None;
    }

    // Special case: Python traceback `File "path/to/foo.py", line 42`
    if let Some(found) = parse_python_traceback_at(line, &chars, cursor_idx) {
        return Some(found);
    }

    // Check quoted token first (supports paths with spaces like `"my dir/a.rs":10`
    // or `"my dir/a.rs"`).
    if let Some(found) = parse_quoted_token_at(&chars, cursor_idx) {
        return Some(found);
    }

    // Otherwise grab the whitespace-delimited token containing `cursor_idx`.
    let mut start = cursor_idx;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    let mut end = cursor_idx + 1;
    while end < chars.len() && !chars[end].is_whitespace() {
        end += 1;
    }

    // Handle `path(line, col)` where a space sits after the comma: `foo.ts(42, 10)`.
    if let Some(paren_open) = chars[start..end].iter().position(|&c| c == '(')
        && !chars[start + paren_open..end].contains(&')')
    {
        let mut scan = end;
        while scan < chars.len() && scan - end <= 12 {
            if chars[scan] == ')' {
                end = scan + 1;
                break;
            }
            scan += 1;
        }
    }

    let (trim_start, trim_end) = trim_token_wrappers(&chars, start, end);
    if trim_start >= trim_end || cursor_idx < trim_start || cursor_idx >= trim_end {
        return None;
    }
    let token: String = chars[trim_start..trim_end].iter().collect();

    if let Some((path, line, col)) = parse_file_uri_with_location(&token) {
        return Some(FileCandidate {
            path,
            line,
            col,
            char_start: trim_start,
            char_end: trim_end,
        });
    }

    let (path, line, col) = split_path_and_location(&token)?;
    if !looks_like_file_path(&path, line.is_some()) {
        return None;
    }
    Some(FileCandidate {
        path,
        line,
        col,
        char_start: trim_start,
        char_end: trim_end,
    })
}

fn parse_python_traceback_at(
    line: &str,
    chars: &[char],
    cursor_idx: usize,
) -> Option<FileCandidate> {
    let mut search_from = 0usize;
    while let Some(rel) = line[search_from..].find("File \"") {
        let match_byte = search_from + rel;
        let path_byte_start = match_byte + "File \"".len();
        let Some(close_rel) = line[path_byte_start..].find('"') else {
            break;
        };
        let path_byte_end = path_byte_start + close_rel;
        let after_quote = &line[path_byte_end + 1..];

        let mut span_byte_end = path_byte_end;
        let mut parsed_line = None;
        if let Some(rest) = after_quote.strip_prefix(", line ") {
            let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits_len > 0
                && let Ok(num) = rest[..digits_len].parse::<usize>()
                && num > 0
            {
                parsed_line = Some(num);
                span_byte_end = path_byte_end + 1 + ", line ".len() + digits_len;
            }
        }

        let char_start = line[..path_byte_start].chars().count();
        let char_end = line[..span_byte_end].chars().count().min(chars.len());
        if cursor_idx >= char_start && cursor_idx < char_end {
            let raw_path = &line[path_byte_start..path_byte_end];
            if !raw_path.is_empty() && !raw_path.starts_with('<') {
                return Some(FileCandidate {
                    path: raw_path.to_owned(),
                    line: parsed_line,
                    col: None,
                    char_start,
                    char_end,
                });
            }
        }
        search_from = path_byte_end + 1;
    }
    None
}

fn parse_quoted_token_at(chars: &[char], cursor_idx: usize) -> Option<FileCandidate> {
    for quote in ['"', '\''] {
        let mut left = cursor_idx;
        let mut found_open = None;
        while left > 0 {
            left -= 1;
            if chars[left] == quote {
                found_open = Some(left);
                break;
            }
        }
        let Some(open) = found_open else {
            continue;
        };
        let mut right = cursor_idx;
        let mut found_close = None;
        while right < chars.len() {
            if chars[right] == quote && right > open {
                found_close = Some(right);
                break;
            }
            right += 1;
        }
        let Some(close) = found_close else {
            continue;
        };
        let inner: String = chars[open + 1..close].iter().collect();
        if inner.contains(' ') && (inner.contains('/') || inner.contains('\\')) {
            // Optional `:line[:col]` immediately after closing quote.
            let mut end = close + 1;
            while end < chars.len()
                && (chars[end].is_ascii_digit() || matches!(chars[end], ':' | '(' | ')' | ','))
            {
                end += 1;
            }
            let suffix: String = chars[close + 1..end].iter().collect();
            let combined = format!("{inner}{suffix}");
            if let Some((path, line, col)) = split_path_and_location(&combined)
                && looks_like_file_path(&path, line.is_some())
            {
                return Some(FileCandidate {
                    path,
                    line,
                    col,
                    char_start: open + 1,
                    char_end: end.min(chars.len()),
                });
            }
        }
    }
    None
}

fn trim_token_wrappers(chars: &[char], mut start: usize, mut end: usize) -> (usize, usize) {
    loop {
        if start >= end {
            return (start, end);
        }
        let first = chars[start];
        if matches!(first, '"' | '\'' | '`' | '(' | '[' | '{' | '<') {
            start += 1;
            continue;
        }
        break;
    }
    loop {
        if start >= end {
            return (start, end);
        }
        let last = chars[end - 1];
        let strip = match last {
            '"' | '\'' | '`' | '>' | ',' | ';' | '!' | '?' => true,
            '.' => end - start > 1 && chars[end - 2] != '.',
            ':' => true,
            ')' => {
                // Keep balanced `(line)` / `(line, col)` suffix; strip unmatched `)`.
                let slice = &chars[start..end];
                slice.iter().filter(|&&c| c == ')').count()
                    > slice.iter().filter(|&&c| c == '(').count()
            }
            ']' => {
                let slice = &chars[start..end];
                slice.iter().filter(|&&c| c == ']').count()
                    > slice.iter().filter(|&&c| c == '[').count()
            }
            '}' => {
                let slice = &chars[start..end];
                slice.iter().filter(|&&c| c == '}').count()
                    > slice.iter().filter(|&&c| c == '{').count()
            }
            _ => false,
        };
        if !strip {
            break;
        }
        end -= 1;
    }
    (start, end)
}

/// Split `path[:line[:col]]`, `path(line[, col])`, or `path#Lline[Ccol]`.
pub(crate) fn split_path_and_location(
    token: &str,
) -> Option<(String, Option<usize>, Option<usize>)> {
    if token.is_empty() || token.contains("::") {
        return None;
    }

    // 1. `path#L42` or `path#L42C10`
    if let Some((base, frag)) = token.rsplit_once('#')
        && !base.is_empty()
        && let Some((line, col)) = parse_hash_location(frag)
    {
        return Some((base.to_owned(), Some(line), col));
    }

    // 2. `path(42, 10)` or `path(42)`
    if let Some(open) = token.rfind('(')
        && token.ends_with(')')
        && open > 0
    {
        let inside = &token[open + 1..token.len() - 1];
        if let Some((line, col)) = parse_paren_location(inside) {
            return Some((token[..open].to_owned(), Some(line), col));
        }
    }

    // 3. `path:line:col` or `path:line` (preserving Windows `C:` drive prefix!).
    let drive_prefix_len = if has_windows_drive_prefix(token) {
        2
    } else {
        0
    };
    let tail = &token[drive_prefix_len..];
    if let Some((before_last, last_seg)) = tail.rsplit_once(':')
        && let Some(n1) = parse_positive_usize(last_seg)
    {
        if let Some((before_prev, prev_seg)) = before_last.rsplit_once(':')
            && let Some(n0) = parse_positive_usize(prev_seg)
        {
            let path = format!("{}{}", &token[..drive_prefix_len], before_prev);
            if !path.is_empty() {
                return Some((path, Some(n0), Some(n1)));
            }
        }
        let path = format!("{}{}", &token[..drive_prefix_len], before_last);
        if !path.is_empty() {
            return Some((path, Some(n1), None));
        }
    }

    Some((token.to_owned(), None, None))
}

fn parse_hash_location(frag: &str) -> Option<(usize, Option<usize>)> {
    let rest = frag.strip_prefix('L').or_else(|| frag.strip_prefix('l'))?;
    if let Some((line_part, col_part)) = rest.split_once(['C', 'c']) {
        Some((
            parse_positive_usize(line_part)?,
            Some(parse_positive_usize(col_part)?),
        ))
    } else {
        Some((parse_positive_usize(rest)?, None))
    }
}

fn parse_paren_location(inside: &str) -> Option<(usize, Option<usize>)> {
    if let Some((a, b)) = inside.split_once(',') {
        Some((
            parse_positive_usize(a.trim())?,
            Some(parse_positive_usize(b.trim())?),
        ))
    } else {
        Some((parse_positive_usize(inside.trim())?, None))
    }
}

fn parse_positive_usize(text: &str) -> Option<usize> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<usize>().ok().filter(|&n| n > 0)
}

fn has_windows_drive_prefix(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// Fast syntactic pre-filter before calling `fs::metadata`.
pub(crate) fn looks_like_file_path(path: &str, has_line: bool) -> bool {
    if path.is_empty() || path.len() > 512 {
        return false;
    }
    // Reject URLs, flags, env assignments, timestamps, IPs, semver, pure numbers.
    if path.contains("://")
        || path.starts_with("mailto:")
        || path.starts_with("--")
        || path.contains('=')
        || path.contains("::")
    {
        return false;
    }
    if path
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.' | b'-' | b'/'))
        && !path.starts_with('/')
        && !path.starts_with("./")
        && !path.starts_with("../")
    {
        return false;
    }
    // Reject `localhost` / IPv4 hosts (e.g. `127.0.0.1:8080`).
    if path.eq_ignore_ascii_case("localhost") || is_ipv4(path) {
        return false;
    }
    // Accept paths with separators, `~`, Windows drive, UNC, dotfiles, or file extension.
    if has_windows_drive_prefix(path)
        || path.starts_with(r"\\")
        || path.starts_with("~/")
        || path.starts_with("~\\")
        || path.contains('/')
        || path.contains('\\')
    {
        return true;
    }
    // Bare filename (e.g. `Cargo.toml`, `Makefile:10`, `.gitignore`).
    if let Some((stem, ext)) = path.rsplit_once('.')
        && !stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= 16
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return true;
    }
    has_line
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn is_ipv4(s: &str) -> bool {
    let mut count = 0;
    for part in s.split('.') {
        if part.is_empty() || part.parse::<u8>().is_err() {
            return false;
        }
        count += 1;
    }
    count == 4
}

pub(crate) fn parse_file_uri_with_location(
    uri: &str,
) -> Option<(String, Option<usize>, Option<usize>)> {
    let rest = uri.strip_prefix("file://")?;
    let (without_frag, frag) = match rest.split_once('#') {
        Some((left, right)) => (left, Some(right)),
        None => (rest, None),
    };
    let idx = without_frag.find('/')?;
    let (host, raw_path) = (&without_frag[..idx], &without_frag[idx..]);
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") && host.contains(['@', ':']) {
        return None;
    }
    let decoded = percent_decode(raw_path)?;
    // Strip leading `/` before Windows drive letters (`/C:/Users/...`).
    let normalized = if decoded.len() >= 3
        && decoded.as_bytes()[0] == b'/'
        && decoded.as_bytes()[1].is_ascii_alphabetic()
        && decoded.as_bytes()[2] == b':'
    {
        decoded[1..].replace('/', r"\")
    } else {
        decoded
    };
    if let Some(frag) = frag
        && let Some((line, col)) = parse_hash_location(frag)
    {
        return Some((normalized, Some(line), col));
    }
    split_path_and_location(&normalized)
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_digit(bytes[i + 1])?;
            let lo = hex_digit(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn resolve_existing_file(
    cwd: Option<&Path>,
    raw_path: &str,
    wsl_distro: Option<&str>,
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::with_capacity(4);
    let effective_distro = wsl_distro.or_else(|| cwd.and_then(extract_wsl_distro_from_cwd));

    // `~/...` expansion.
    if raw_path.starts_with("~/") || raw_path.starts_with("~\\") {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let rest = raw_path
                .trim_start_matches('~')
                .trim_start_matches(['/', '\\']);
            candidates.push(PathBuf::from(home).join(rest));
        }
    } else {
        // On Windows, map WSL Linux paths (`/mnt/c/...` or `/home/...`) to Windows paths.
        #[cfg(windows)]
        if raw_path.starts_with('/')
            && let Some(mapped) = crate::shell::wsl_path_to_windows(raw_path, effective_distro)
        {
            candidates.push(mapped);
        }
        #[cfg(not(windows))]
        let _ = effective_distro;

        let path = Path::new(raw_path);
        if path.is_absolute() || has_windows_drive_prefix(raw_path) || raw_path.starts_with(r"\\") {
            candidates.push(path.to_path_buf());
        } else if let Some(cwd) = cwd {
            candidates.push(cwd.join(path));
            // Git diff prefixes `a/src/...` and `b/src/...` fallback.
            if let Some(stripped) = raw_path
                .strip_prefix("a/")
                .or_else(|| raw_path.strip_prefix("b/"))
            {
                candidates.push(cwd.join(stripped));
            }
        }
    }

    candidates
        .into_iter()
        .find(|candidate| fs::metadata(candidate).is_ok_and(|meta| meta.is_file()))
}

fn extract_wsl_distro_from_cwd(cwd: &Path) -> Option<&str> {
    let text = cwd.to_str()?;
    for prefix in [r"\\wsl.localhost\", r"\\wsl$\"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            let distro = rest.split('\\').next()?;
            if !distro.is_empty() {
                return Some(distro);
            }
        }
    }
    None
}

pub(crate) fn is_url_uri(uri: &str) -> bool {
    uri.starts_with("http://") || uri.starts_with("https://") || uri.starts_with("mailto:")
}

pub(crate) fn normalize_url(text: &str) -> Option<String> {
    let mut text = text.trim();
    loop {
        let last = text.chars().last()?;
        let strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => {
                text.chars().filter(|character| *character == ')').count()
                    > text.chars().filter(|character| *character == '(').count()
            }
            ']' => {
                text.chars().filter(|character| *character == ']').count()
                    > text.chars().filter(|character| *character == '[').count()
            }
            '}' => {
                text.chars().filter(|character| *character == '}').count()
                    > text.chars().filter(|character| *character == '{').count()
            }
            _ => false,
        };
        if !strip {
            break;
        }
        text = &text[..text.len() - last.len_utf8()];
        text = text.trim_end();
    }

    if text.starts_with("www.") {
        Some(format!("https://{text}"))
    } else if is_url_uri(text) {
        Some(text.to_owned())
    } else {
        None
    }
}
