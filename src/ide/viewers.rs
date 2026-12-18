//! Specialized file viewers for Agent IDE:
//! - Image Viewer (zoom, pan, checkerboard alpha, dimensions/size)
//! - Markdown Preview (headings, lists, checklists, tables, highlighted code blocks)
//! - CSV/TSV Structured Table Viewer (RFC-4180 parser, aligned grid, sticky header)
//! - JSON Structured Validator & Formatter (error line/col, pretty/minify)
//! - Streaming Large File Viewer (> 2 MB files without loading into RAM)
//! - Paginated Hex Viewer (binary files with magic type detection & ASCII column)

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};

use crate::highlight::{StyledSpan, shared_highlighter};
use crate::ide::image_decode::{DecodedImage, decode_image_file};
use crate::term::color::{Rgb, Theme};

static NEXT_IMAGE_TEX_ID: AtomicU64 = AtomicU64::new(1);

// =========================================================================
// 1. Image Viewer
// =========================================================================

pub struct ImageViewerState {
    pub path: PathBuf,
    pub texture_id: u64,
    pub revision: u64,
    pub decoded: DecodedImage,
    pub zoom: f32,
    pub fit_to_window: bool,
    pub pan_x: f32,
    pub pan_y: f32,
    pub checkerboard: bool,
}

impl ImageViewerState {
    pub fn open(path: &Path) -> Result<Self> {
        let decoded = decode_image_file(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            texture_id: NEXT_IMAGE_TEX_ID.fetch_add(1, Ordering::Relaxed),
            revision: 1,
            decoded,
            zoom: 1.0,
            fit_to_window: true,
            pan_x: 0.0,
            pan_y: 0.0,
            checkerboard: true,
        })
    }

    pub fn reload(&mut self) -> Result<()> {
        self.decoded = decode_image_file(&self.path)?;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    pub fn zoom_by(&mut self, factor: f32) {
        self.fit_to_window = false;
        self.zoom = (self.zoom * factor).clamp(0.1, 16.0);
    }

    pub fn reset_zoom(&mut self) {
        self.fit_to_window = true;
        self.zoom = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    pub fn summary(&self) -> String {
        format!(
            "{}  ·  {}×{} px  ·  {}  ·  {}%",
            self.decoded.format_label,
            self.decoded.width,
            self.decoded.height,
            format_byte_size(self.decoded.file_bytes),
            (self.zoom * 100.0).round() as u32,
        )
    }
}

// =========================================================================
// 2. Markdown Preview
// =========================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MdSpanKind {
    Plain,
    Bold,
    Italic,
    Code,
    Link,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdSpan {
    pub text: String,
    pub kind: MdSpanKind,
}

#[derive(Clone, Debug)]
pub enum MdBlock {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph(Vec<MdSpan>),
    CodeBlock {
        lang: String,
        lines: Vec<String>,
        highlight: Vec<Vec<StyledSpan>>,
    },
    ListItem {
        indent: usize,
        marker: String,
        checked: Option<bool>,
        spans: Vec<MdSpan>,
    },
    Blockquote(String),
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Rule,
}

pub fn parse_markdown(lines: &[String], theme: &Theme) -> Vec<MdBlock> {
    let mut blocks = Vec::new();
    let mut i = 0usize;
    let highlighter = shared_highlighter();

    while i < lines.len() {
        let raw = &lines[i];
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block (``` or ~~~)
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fence = if trimmed.starts_with("```") {
                "```"
            } else {
                "~~~"
            };
            let lang = trimmed[fence.len()..].trim().to_owned();
            let mut code_lines = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with(fence) {
                code_lines.push(lines[i].clone());
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            let highlight = highlighter.highlight_code_block(&lang, &code_lines, theme);
            blocks.push(MdBlock::CodeBlock {
                lang,
                lines: code_lines,
                highlight,
            });
            continue;
        }

        // Horizontal rule
        if is_md_rule(trimmed) {
            blocks.push(MdBlock::Rule);
            i += 1;
            continue;
        }

        // ATX Heading (# .. ######)
        if trimmed.starts_with('#') {
            let level = trimmed.bytes().take_while(|&b| b == b'#').count().min(6);
            if level > 0 && trimmed[level..].starts_with(' ') {
                let text = trimmed[level..]
                    .trim()
                    .trim_end_matches('#')
                    .trim()
                    .to_owned();
                blocks.push(MdBlock::Heading {
                    level: level as u8,
                    text,
                });
                i += 1;
                continue;
            }
        }

        // Blockquote
        if let Some(rest) = trimmed.strip_prefix('>') {
            let mut quote = rest.trim().to_owned();
            i += 1;
            while i < lines.len()
                && let Some(more) = lines[i].trim().strip_prefix('>')
            {
                if !quote.is_empty() {
                    quote.push(' ');
                }
                quote.push_str(more.trim());
                i += 1;
            }
            blocks.push(MdBlock::Blockquote(quote));
            continue;
        }

        // Pipe table (header + separator line)
        if trimmed.contains('|')
            && i + 1 < lines.len()
            && is_md_table_separator(lines[i + 1].trim())
        {
            let headers = split_md_table_row(trimmed);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() && lines[i].trim().contains('|') {
                rows.push(split_md_table_row(lines[i].trim()));
                i += 1;
            }
            blocks.push(MdBlock::Table { headers, rows });
            continue;
        }

        // Bullet / task / ordered list item
        if let Some((indent, marker, checked, body)) = parse_list_item(raw) {
            blocks.push(MdBlock::ListItem {
                indent,
                marker,
                checked,
                spans: parse_inline_md(body),
            });
            i += 1;
            continue;
        }

        // Paragraph (merge consecutive plain lines)
        let mut para = trimmed.to_owned();
        i += 1;
        while i < lines.len() {
            let next = lines[i].trim();
            if next.is_empty()
                || next.starts_with('#')
                || next.starts_with("```")
                || next.starts_with("~~~")
                || next.starts_with('>')
                || is_md_rule(next)
                || parse_list_item(&lines[i]).is_some()
            {
                break;
            }
            para.push(' ');
            para.push_str(next);
            i += 1;
        }
        blocks.push(MdBlock::Paragraph(parse_inline_md(&para)));
    }

    blocks
}

fn is_md_rule(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    let first = trimmed.as_bytes()[0];
    if !matches!(first, b'-' | b'*' | b'_') {
        return false;
    }
    let count = trimmed.bytes().filter(|&b| b == first).count();
    count >= 3 && trimmed.bytes().all(|b| b == first || b == b' ')
}

fn is_md_table_separator(trimmed: &str) -> bool {
    if !trimmed.contains('-') || !trimmed.contains('|') {
        return false;
    }
    trimmed
        .chars()
        .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn split_md_table_row(row: &str) -> Vec<String> {
    let trimmed = row.trim().trim_start_matches('|').trim_end_matches('|');
    trimmed
        .split('|')
        .map(|cell| cell.trim().to_owned())
        .collect()
}

fn parse_list_item(raw: &str) -> Option<(usize, String, Option<bool>, &str)> {
    let indent = raw.bytes().take_while(|&b| b == b' ' || b == b'\t').count() / 2;
    let rest = raw.trim_start();
    if let Some(after) = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))
    {
        if let Some(task) = after
            .strip_prefix("[x] ")
            .or_else(|| after.strip_prefix("[X] "))
        {
            return Some((indent, "☑".to_owned(), Some(true), task));
        }
        if let Some(task) = after.strip_prefix("[ ] ") {
            return Some((indent, "☐".to_owned(), Some(false), task));
        }
        return Some((indent, "•".to_owned(), None, after));
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && rest.as_bytes().get(digits) == Some(&b'.')
        && rest.as_bytes().get(digits + 1) == Some(&b' ')
    {
        let marker = format!("{}.", &rest[..digits]);
        return Some((indent, marker, None, &rest[digits + 2..]));
    }
    None
}

pub fn parse_inline_md(text: &str) -> Vec<MdSpan> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;

    let flush_plain = |plain: &mut String, out: &mut Vec<MdSpan>| {
        if !plain.is_empty() {
            out.push(MdSpan {
                text: std::mem::take(plain),
                kind: MdSpanKind::Plain,
            });
        }
    };

    while i < chars.len() {
        // Inline code: `code`
        if chars[i] == '`'
            && let Some(end) = (i + 1..chars.len()).find(|&j| chars[j] == '`')
        {
            flush_plain(&mut plain, &mut out);
            let code: String = chars[i + 1..end].iter().collect();
            out.push(MdSpan {
                text: code,
                kind: MdSpanKind::Code,
            });
            i = end + 1;
            continue;
        }
        // Bold: **text**
        if i + 1 < chars.len()
            && chars[i] == '*'
            && chars[i + 1] == '*'
            && let Some(end) = (i + 2..chars.len().saturating_sub(1))
                .find(|&j| chars[j] == '*' && chars[j + 1] == '*')
        {
            flush_plain(&mut plain, &mut out);
            let bold: String = chars[i + 2..end].iter().collect();
            out.push(MdSpan {
                text: bold,
                kind: MdSpanKind::Bold,
            });
            i = end + 2;
            continue;
        }
        // Link: [label](url)
        if chars[i] == '['
            && let Some(close_br) = (i + 1..chars.len()).find(|&j| chars[j] == ']')
            && close_br + 1 < chars.len()
            && chars[close_br + 1] == '('
            && let Some(close_par) = (close_br + 2..chars.len()).find(|&j| chars[j] == ')')
        {
            flush_plain(&mut plain, &mut out);
            let label: String = chars[i + 1..close_br].iter().collect();
            out.push(MdSpan {
                text: label,
                kind: MdSpanKind::Link,
            });
            i = close_par + 1;
            continue;
        }
        // Italic: *text*
        if chars[i] == '*'
            && let Some(end) = (i + 1..chars.len()).find(|&j| chars[j] == '*')
            && end > i + 1
        {
            flush_plain(&mut plain, &mut out);
            let italic: String = chars[i + 1..end].iter().collect();
            out.push(MdSpan {
                text: italic,
                kind: MdSpanKind::Italic,
            });
            i = end + 1;
            continue;
        }
        plain.push(chars[i]);
        i += 1;
    }
    flush_plain(&mut plain, &mut out);
    out
}

// =========================================================================
// 3. CSV / TSV Table Viewer
// =========================================================================

#[derive(Clone, Debug)]
pub struct CsvTable {
    pub delimiter: char,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub col_widths: Vec<usize>,
}

impl CsvTable {
    pub fn parse(path: &Path, lines: &[String]) -> Self {
        let delimiter = detect_csv_delimiter(path, lines);
        let joined = lines.join("\n");
        let parsed = parse_rfc4180(&joined, delimiter, 50_000);
        let mut iter = parsed.into_iter();
        let headers = iter.next().unwrap_or_default();
        let rows: Vec<Vec<String>> = iter.collect();
        let max_cols = headers
            .len()
            .max(rows.iter().map(Vec::len).max().unwrap_or(0));
        let mut col_widths = vec![4usize; max_cols];
        for (c, h) in headers.iter().enumerate() {
            col_widths[c] = col_widths[c].max(h.chars().count()).min(42);
        }
        for row in rows.iter().take(500) {
            for (c, cell) in row.iter().enumerate() {
                if c < col_widths.len() {
                    col_widths[c] = col_widths[c].max(cell.chars().count()).min(42);
                }
            }
        }
        Self {
            delimiter,
            headers,
            rows,
            col_widths,
        }
    }
}

fn detect_csv_delimiter(path: &Path, lines: &[String]) -> char {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("tsv"))
    {
        return '\t';
    }
    let sample = lines
        .iter()
        .take(10)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let tabs = sample.matches('\t').count();
    let commas = sample.matches(',').count();
    let semis = sample.matches(';').count();
    if tabs > commas && tabs >= semis {
        '\t'
    } else if semis > commas && semis > tabs {
        ';'
    } else {
        ','
    }
}

pub fn parse_rfc4180(input: &str, delimiter: char, max_rows: usize) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else if ch == '"' && field.is_empty() {
            in_quotes = true;
        } else if ch == delimiter {
            row.push(std::mem::take(&mut field));
        } else if ch == '\n' {
            row.push(std::mem::take(&mut field));
            if !(row.len() == 1 && row[0].is_empty() && chars.peek().is_none()) {
                rows.push(std::mem::take(&mut row));
                if rows.len() >= max_rows {
                    return rows;
                }
            } else {
                row.clear();
            }
        } else if ch != '\r' {
            field.push(ch);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

// =========================================================================
// 4. JSON Validator & Structured Preview / Formatter
// =========================================================================

#[derive(Clone, Debug)]
pub struct JsonInspection {
    pub valid: bool,
    pub error: Option<(usize, usize, String)>,
    pub pretty_lines: Vec<String>,
    pub node_count: usize,
}

impl JsonInspection {
    pub fn analyze(lines: &[String]) -> Self {
        let joined = lines.join("\n");
        match serde_json::from_str::<serde_json::Value>(&joined) {
            Ok(val) => {
                let pretty = serde_json::to_string_pretty(&val).unwrap_or_default();
                let pretty_lines: Vec<String> = pretty.lines().map(ToOwned::to_owned).collect();
                let node_count = count_json_nodes(&val);
                Self {
                    valid: true,
                    error: None,
                    pretty_lines,
                    node_count,
                }
            }
            Err(err) => Self {
                valid: false,
                error: Some((err.line(), err.column(), err.to_string())),
                pretty_lines: Vec::new(),
                node_count: 0,
            },
        }
    }

    pub fn format_pretty(lines: &[String]) -> Result<String> {
        let joined = lines.join("\n");
        let val: serde_json::Value =
            serde_json::from_str(&joined).context("cannot format invalid JSON")?;
        Ok(serde_json::to_string_pretty(&val)?)
    }

    pub fn format_minify(lines: &[String]) -> Result<String> {
        let joined = lines.join("\n");
        let val: serde_json::Value =
            serde_json::from_str(&joined).context("cannot minify invalid JSON")?;
        Ok(serde_json::to_string(&val)?)
    }
}

fn count_json_nodes(val: &serde_json::Value) -> usize {
    match val {
        serde_json::Value::Array(arr) => 1 + arr.iter().map(count_json_nodes).sum::<usize>(),
        serde_json::Value::Object(map) => 1 + map.values().map(count_json_nodes).sum::<usize>(),
        _ => 1,
    }
}

// =========================================================================
// 5. Streaming Large File Viewer (> 2 MB text / log files)
// =========================================================================

const MAX_INDEXED_LARGE_LINES: usize = 2_000_000;
const LARGE_WINDOW_CACHE: usize = 256;

pub struct LargeFileViewer {
    pub path: PathBuf,
    pub file_bytes: u64,
    /// Byte offset of each indexed line start in the file.
    line_offsets: Vec<u64>,
    pub truncated_index: bool,
    pub scroll_row: usize,
    pub scroll_col: usize,
    cache_start: usize,
    cache_lines: Vec<String>,
}

impl LargeFileViewer {
    pub fn open(path: &Path) -> Result<Self> {
        let meta =
            fs::metadata(path).with_context(|| format!("failed to stat {}", path.display()))?;
        let file_bytes = meta.len();
        let file =
            File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let mut line_offsets = vec![0u64];
        let mut offset = 0u64;
        let mut buf = [0u8; 64 * 1024];
        let mut truncated_index = false;

        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            for (idx, &b) in buf[..n].iter().enumerate() {
                if b == b'\n' {
                    let next_off = offset + idx as u64 + 1;
                    if next_off < file_bytes {
                        line_offsets.push(next_off);
                        if line_offsets.len() >= MAX_INDEXED_LARGE_LINES {
                            truncated_index = true;
                            break;
                        }
                    }
                }
            }
            if truncated_index {
                break;
            }
            offset += n as u64;
        }

        let mut viewer = Self {
            path: path.to_path_buf(),
            file_bytes,
            line_offsets,
            truncated_index,
            scroll_row: 0,
            scroll_col: 0,
            cache_start: usize::MAX,
            cache_lines: Vec::new(),
        };
        viewer.ensure_window_loaded(0, 128);
        Ok(viewer)
    }

    pub fn line_count(&self) -> usize {
        self.line_offsets.len()
    }

    pub fn goto_line(&mut self, line_1based: usize) {
        let target = line_1based
            .saturating_sub(1)
            .min(self.line_count().saturating_sub(1));
        self.scroll_row = target;
    }

    pub fn read_visible_lines(&mut self, start_row: usize, count: usize) -> &[String] {
        self.ensure_window_loaded(start_row, count);
        let rel = start_row.saturating_sub(self.cache_start);
        let end = (rel + count).min(self.cache_lines.len());
        if rel < self.cache_lines.len() {
            &self.cache_lines[rel..end]
        } else {
            &[]
        }
    }

    fn ensure_window_loaded(&mut self, start_row: usize, count: usize) {
        let needed_end = (start_row + count).min(self.line_offsets.len());
        if self.cache_start <= start_row && self.cache_start + self.cache_lines.len() >= needed_end
        {
            return;
        }
        let win_start = start_row.saturating_sub(32);
        let win_count = (count + 128).max(LARGE_WINDOW_CACHE);
        let win_end = (win_start + win_count).min(self.line_offsets.len());
        self.cache_lines.clear();
        self.cache_start = win_start;

        let Ok(mut file) = File::open(&self.path) else {
            return;
        };
        let Some(&start_byte) = self.line_offsets.get(win_start) else {
            return;
        };
        if file.seek(SeekFrom::Start(start_byte)).is_err() {
            return;
        }
        let mut reader = BufReader::new(file);
        for _ in win_start..win_end {
            let mut raw = Vec::new();
            match reader.read_until(b'\n', &mut raw) {
                Ok(0) => break,
                Ok(_) => {
                    while matches!(raw.last(), Some(b'\n' | b'\r')) {
                        raw.pop();
                    }
                    if raw.len() > 4096 {
                        raw.truncate(4096);
                    }
                    self.cache_lines
                        .push(String::from_utf8_lossy(&raw).into_owned());
                }
                Err(_) => break,
            }
        }
    }

    pub fn summary(&self) -> String {
        format!(
            "Read-Only Large File  ·  {} lines{}  ·  {}",
            self.line_count(),
            if self.truncated_index { "+" } else { "" },
            format_byte_size(self.file_bytes),
        )
    }
}

// =========================================================================
// 6. Paginated Hex Viewer (Binary files)
// =========================================================================

pub const HEX_BYTES_PER_ROW: usize = 16;

pub struct HexViewer {
    pub path: PathBuf,
    pub file_bytes: u64,
    pub magic_label: String,
    pub scroll_row: usize,
}

impl HexViewer {
    pub fn open(path: &Path) -> Result<Self> {
        let meta =
            fs::metadata(path).with_context(|| format!("failed to stat {}", path.display()))?;
        let file_bytes = meta.len();
        let mut head = [0u8; 64];
        let mut n = 0usize;
        if let Ok(mut file) = File::open(path) {
            n = file.read(&mut head).unwrap_or(0);
        }
        let magic_label = detect_binary_magic(&head[..n]).to_owned();
        Ok(Self {
            path: path.to_path_buf(),
            file_bytes,
            magic_label,
            scroll_row: 0,
        })
    }

    pub fn total_rows(&self) -> usize {
        (self.file_bytes as usize)
            .div_ceil(HEX_BYTES_PER_ROW)
            .max(1)
    }

    pub fn read_rows(&self, start_row: usize, count: usize) -> Vec<String> {
        let mut out = Vec::with_capacity(count);
        let Ok(mut file) = File::open(&self.path) else {
            return out;
        };
        let byte_start = (start_row as u64) * (HEX_BYTES_PER_ROW as u64);
        if byte_start >= self.file_bytes && self.file_bytes > 0 {
            return out;
        }
        if file.seek(SeekFrom::Start(byte_start)).is_err() {
            return out;
        }
        let max_bytes = count * HEX_BYTES_PER_ROW;
        let mut buf = vec![0u8; max_bytes];
        let read_len = file.read(&mut buf).unwrap_or(0);
        for (idx, chunk) in buf[..read_len].chunks(HEX_BYTES_PER_ROW).enumerate() {
            let offset = byte_start + (idx * HEX_BYTES_PER_ROW) as u64;
            out.push(format_hex_row(offset, chunk));
        }
        if self.file_bytes == 0 {
            out.push("00000000  (empty file)".to_owned());
        }
        out
    }

    pub fn summary(&self) -> String {
        format!(
            "Hex View ({})  ·  {}  ·  {} rows",
            self.magic_label,
            format_byte_size(self.file_bytes),
            self.total_rows(),
        )
    }
}

pub fn format_hex_row(offset: u64, bytes: &[u8]) -> String {
    let mut line = format!("{offset:08x}  ");
    for i in 0..HEX_BYTES_PER_ROW {
        if i == 8 {
            line.push(' ');
        }
        if let Some(&b) = bytes.get(i) {
            use std::fmt::Write;
            let _ = write!(&mut line, "{b:02x} ");
        } else {
            line.push_str("   ");
        }
    }
    line.push_str(" |");
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) {
            line.push(b as char);
        } else {
            line.push('.');
        }
    }
    line.push('|');
    line
}

pub fn detect_binary_magic(head: &[u8]) -> &'static str {
    if head.starts_with(b"\x7fELF") {
        "ELF Executable"
    } else if head.starts_with(b"MZ") {
        "PE / Windows Binary"
    } else if head.starts_with(&[0xCF, 0xFA, 0xED, 0xFE])
        || head.starts_with(&[0xFE, 0xED, 0xFA, 0xCF])
        || head.starts_with(&[0xCA, 0xFE, 0xBA, 0xBE])
    {
        "Mach-O / Java Class"
    } else if head.starts_with(b"%PDF-") {
        "PDF Document"
    } else if head.starts_with(b"PK\x03\x04") {
        "ZIP / Archive"
    } else if head.starts_with(&[0x1F, 0x8B]) {
        "GZIP Archive"
    } else if head.starts_with(b"SQLite format 3\0") {
        "SQLite 3 Database"
    } else if head.starts_with(b"\0asm") {
        "WebAssembly (WASM)"
    } else if head.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        "Zstandard Archive"
    } else if head.starts_with(b"7z\xBC\xAF\x27\x1C") {
        "7-Zip Archive"
    } else if head.starts_with(b"OggS") {
        "Ogg Audio/Video"
    } else if head.len() >= 8 && &head[4..8] == b"ftyp" {
        "MP4 / ISO Media"
    } else {
        "Binary"
    }
}

pub fn format_byte_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Inspect file kind when opening a file in Agent IDE so images, large files,
/// and binaries open in the best specialized viewer automatically instead of failing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenFileKind {
    Image,
    LargeText,
    BinaryHex,
    TextEditor,
}

pub fn classify_file_for_ide(path: &Path) -> OpenFileKind {
    if crate::ide::image_decode::is_image_extension(path) {
        return OpenFileKind::Image;
    }
    let Ok(meta) = fs::metadata(path) else {
        return OpenFileKind::TextEditor;
    };
    let mut probe = [0u8; 4096];
    let n = File::open(path)
        .and_then(|mut f| f.read(&mut probe))
        .unwrap_or(0);
    let sample = &probe[..n];
    // UTF-16 BOM text files contain NUL bytes — keep those in the text editor!
    let has_utf16_bom = sample.starts_with(&[0xFF, 0xFE]) || sample.starts_with(&[0xFE, 0xFF]);
    if !has_utf16_bom && sample.contains(&0) {
        return OpenFileKind::BinaryHex;
    }
    if meta.len() > crate::editor::MAX_EDITOR_BYTES as u64 {
        return OpenFileKind::LargeText;
    }
    OpenFileKind::TextEditor
}

/// Optional rich preview mode available alongside source editing for structured
/// text formats (Markdown, CSV/TSV, JSON, SVG).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructuredPreviewKind {
    Markdown,
    CsvTable,
    Json,
}

pub fn structured_preview_for(path: &Path) -> Option<StructuredPreviewKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "md" | "markdown" | "mdx" => Some(StructuredPreviewKind::Markdown),
        "csv" | "tsv" => Some(StructuredPreviewKind::CsvTable),
        "json" => Some(StructuredPreviewKind::Json),
        _ => None,
    }
}

/// Subtle semantic color for a JSON pretty-printed line.
pub fn json_line_color(line: &str, theme: &Theme) -> Rgb {
    let t = line.trim();
    if t.starts_with('"') && t.contains("\":") {
        theme.accent
    } else if t.starts_with('"') {
        theme.ansi[2]
    } else if t.starts_with("true") || t.starts_with("false") || t.starts_with("null") {
        theme.ansi[5]
    } else if t
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit() || c == '-')
    {
        theme.ansi[11]
    } else {
        theme.foreground
    }
}

#[cfg(test)]
#[path = "../tests/ide_viewers.rs"]
mod tests;
