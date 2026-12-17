use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::forge::{self, ForgeKind, ForgeTokens};
use crate::process::git_command;

const MAX_DIFF_LINES: usize = 50_000;
const MAX_UNTRACKED_BYTES: usize = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewKind {
    Working,
    Branch { base: String },
    Commit { hash: String },
    RemoteChange { forge: ForgeKind, id: u64 },
}

#[derive(Clone, Debug)]
pub struct ReviewSummary {
    pub title: String,
    pub subtitle: String,
    pub kind: ReviewKind,
}

pub use crate::forge::RemoteChange;

impl RemoteChange {
    pub fn to_review(&self) -> ReviewSummary {
        let draft = if self.draft { " · draft" } else { "" };
        ReviewSummary {
            title: self.list_title(),
            subtitle: format!(
                "@{} · {} → {}{}",
                self.author, self.source_branch, self.target_branch, draft
            ),
            kind: ReviewKind::RemoteChange {
                forge: self.forge,
                id: self.id,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Add,
    Remove,
    Hunk,
    Meta,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Binary,
}

#[derive(Clone, Debug)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
    pub old: Option<u32>,
    pub new: Option<u32>,
    /// True when the original diff line terminated with `\r\n` so patch
    /// reconstruction can preserve CRLF endings for `git apply`.
    pub crlf: bool,
}

#[derive(Clone, Debug)]
struct DiffFileMeta {
    path: String,
    old_path: Option<String>,
    status: FileStatus,
    untracked: bool,
}

#[derive(Clone, Debug)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub additions: usize,
    pub deletions: usize,
    pub binary: bool,
    /// The file is present in the working tree but not tracked by Git.
    pub untracked: bool,
    /// Raw file headers (`diff --git`, mode/rename lines, `---`, `+++`) needed
    /// to reconstruct valid patches for `git apply`.
    pub headers: Vec<String>,
    /// True when this file was truncated at `MAX_DIFF_LINES`.
    pub truncated: bool,
    pub lines: Vec<DiffLine>,
    /// Optional syntax highlighting computed off the UI thread.
    pub highlight: Option<crate::highlight::FileDiffHighlight>,
}

impl FileDiff {
    /// Paths to pass to `git restore`/`git clean`. A rename needs both sides
    /// so the old name comes back and the new one disappears.
    pub fn revert_paths(&self) -> Vec<String> {
        let mut paths = vec![self.path.clone()];
        if let Some(old) = &self.old_path
            && old != &self.path
        {
            paths.push(old.clone());
        }
        paths
    }
}

#[derive(Clone, Debug)]
pub struct ReviewDetail {
    pub summary: ReviewSummary,
    pub files: Vec<FileDiff>,
    pub additions: usize,
    pub deletions: usize,
}

/// The lightweight part of a review window: repository identity and the list
/// of local reviews. Loading this in a worker keeps the UI responsive while
/// Git inspects a cold or large repository.
#[derive(Clone, Debug)]
pub struct ReviewList {
    pub repo: PathBuf,
    pub reviews: Vec<ReviewSummary>,
    pub forge: Option<ForgeKind>,
}

/// State for the Code Review window.
pub struct CodeReview {
    pub repo: PathBuf,
    pub reviews: Vec<ReviewSummary>,
    pub selected: usize,
    pub list_offset: usize,
    pub detail: Option<ReviewDetail>,
    pub loading: bool,
    pub scroll_row: usize,
    pub scroll_col: usize,
    pub error: Option<String>,
    pub generation: u64,
    pub forge: Option<ForgeKind>,
    pub tokens: ForgeTokens,
    pub pull_requests: Vec<RemoteChange>,
    pub prs_loading: bool,
    pub prs_loaded: bool,
    pub prs_error: Option<String>,
}

impl CodeReview {
    /// Build the window state without touching Git. The list is filled by a
    /// worker through [`Self::apply_list`].
    pub fn pending(start: PathBuf, tokens: ForgeTokens) -> Self {
        Self {
            repo: start,
            reviews: Vec::new(),
            selected: 0,
            list_offset: 0,
            detail: None,
            loading: false,
            scroll_row: 0,
            scroll_col: 0,
            error: None,
            generation: 0,
            forge: None,
            tokens,
            pull_requests: Vec::new(),
            prs_loading: false,
            prs_loaded: false,
            prs_error: None,
        }
    }

    pub fn apply_list(&mut self, result: std::result::Result<ReviewList, String>) {
        let previous_kind = self.current_summary().map(|summary| summary.kind.clone());
        self.loading = false;
        self.detail = None;
        self.generation = 0;
        self.scroll_row = 0;
        self.scroll_col = 0;
        self.list_offset = 0;

        match result {
            Ok(list) => {
                self.repo = list.repo;
                self.reviews = list.reviews;
                self.forge = list.forge;
                self.selected = previous_kind
                    .and_then(|kind| self.reviews.iter().position(|review| review.kind == kind))
                    .unwrap_or(0)
                    .min(self.reviews.len().saturating_sub(1));
                self.error = None;
            }
            Err(error) => {
                self.reviews.clear();
                self.selected = 0;
                self.error = Some(error);
            }
        }
    }

    pub fn current_summary(&self) -> Option<&ReviewSummary> {
        self.reviews.get(self.selected)
    }

    pub fn start_loading_summary(
        &mut self,
        generation: u64,
        summary: ReviewSummary,
    ) -> (PathBuf, ReviewSummary) {
        self.generation = generation;
        self.loading = true;
        self.detail = None;
        self.scroll_row = 0;
        self.scroll_col = 0;
        self.error = None;
        (self.repo.clone(), summary)
    }

    pub fn apply_pull_requests(&mut self, result: std::result::Result<Vec<RemoteChange>, String>) {
        self.prs_loading = false;
        self.prs_loaded = true;
        match result {
            Ok(pull_requests) => {
                self.pull_requests = pull_requests;
                self.prs_error = None;
            }
            Err(error) => self.prs_error = Some(error),
        }
    }

    pub fn apply_detail(
        &mut self,
        generation: u64,
        result: std::result::Result<ReviewDetail, String>,
    ) {
        if generation != self.generation {
            return;
        }
        self.loading = false;
        match result {
            Ok(detail) => {
                self.scroll_row = 0;
                self.scroll_col = 0;
                self.detail = Some(detail);
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
    }

    pub fn back_to_list(&mut self) {
        self.generation = 0;
        self.detail = None;
        self.loading = false;
        self.scroll_row = 0;
        self.scroll_col = 0;
        self.error = None;
    }
}

pub fn load_detail(
    repo: &Path,
    summary: &ReviewSummary,
    tokens: &ForgeTokens,
) -> Result<ReviewDetail> {
    let mut metadata = Vec::new();
    let mut diff = match &summary.kind {
        ReviewKind::Working => {
            let base = crate::git::working_diff_base(repo)?;
            metadata = diff_metadata(repo, &["diff", "--raw", "-z", "--no-ext-diff", &base, "--"])?;
            let tracked = git(repo, &["diff", "--no-color", "--no-ext-diff", &base, "--"])?;
            let (untracked, untracked_meta) = untracked_diff(repo)?;
            metadata.extend(untracked_meta);
            let mut combined = tracked;
            combined.push_str(&untracked);
            combined
        }
        ReviewKind::Branch { base } => {
            let range = format!("{base}...HEAD");
            metadata = diff_metadata(
                repo,
                &["diff", "--raw", "-z", "--no-ext-diff", &range, "--"],
            )?;
            git(repo, &["diff", "--no-color", "--no-ext-diff", &range])?
        }
        ReviewKind::Commit { hash } => {
            metadata = diff_metadata(
                repo,
                &["show", "--raw", "-z", "--no-ext-diff", "--format=", hash],
            )?;
            git(
                repo,
                &[
                    "show",
                    "--no-color",
                    "--no-ext-diff",
                    "--format=",
                    "--patch",
                    hash,
                ],
            )?
        }
        ReviewKind::RemoteChange { forge, id } => {
            forge::load_change_diff(repo, *forge, *id, tokens)?
        }
    };

    let mut newlines = 0usize;
    let mut cutoff = None;
    for (offset, byte) in diff.bytes().enumerate() {
        if byte == b'\n' {
            newlines += 1;
            if newlines >= MAX_DIFF_LINES {
                cutoff = Some(offset + 1);
                break;
            }
        }
    }
    if let Some(cutoff) = cutoff
        && cutoff < diff.len()
    {
        diff.truncate(cutoff);
        diff.push_str("... diff truncated ...\n");
    }

    let mut detail = parse_diff_with_metadata(&diff, summary.clone(), metadata);
    crate::highlight::highlight_review_detail(&mut detail);
    Ok(detail)
}

/// Load only unstaged working-tree changes (`git diff` + untracked files) for
/// per-hunk staging and discarding in Git Manager.
pub fn load_unstaged_detail(repo: &Path) -> Result<ReviewDetail> {
    let mut metadata = diff_metadata(repo, &["diff", "--raw", "-z", "--no-ext-diff", "--"])?;
    let mut diff = git(repo, &["diff", "--no-color", "--no-ext-diff", "--"])?;
    let (untracked, untracked_meta) = untracked_diff(repo)?;
    metadata.extend(untracked_meta);
    diff.push_str(&untracked);
    let summary = ReviewSummary {
        title: "Unstaged changes".to_owned(),
        subtitle: "Index → Working tree".to_owned(),
        kind: ReviewKind::Working,
    };
    let mut detail = finalize_diff(diff, summary, metadata);
    crate::highlight::highlight_review_detail(&mut detail);
    Ok(detail)
}

/// Load only staged index changes (`git diff --cached`) for per-hunk unstaging
/// in Git Manager.
pub fn load_staged_detail(repo: &Path) -> Result<ReviewDetail> {
    let metadata = diff_metadata(
        repo,
        &["diff", "--cached", "--raw", "-z", "--no-ext-diff", "--"],
    )?;
    let diff = git(
        repo,
        &["diff", "--cached", "--no-color", "--no-ext-diff", "--"],
    )?;
    let summary = ReviewSummary {
        title: "Staged changes".to_owned(),
        subtitle: "HEAD → Index".to_owned(),
        kind: ReviewKind::Working,
    };
    let mut detail = finalize_diff(diff, summary, metadata);
    crate::highlight::highlight_review_detail(&mut detail);
    Ok(detail)
}

fn finalize_diff(
    mut diff: String,
    summary: ReviewSummary,
    metadata: Vec<DiffFileMeta>,
) -> ReviewDetail {
    let mut newlines = 0usize;
    let mut cutoff = None;
    for (offset, byte) in diff.bytes().enumerate() {
        if byte == b'\n' {
            newlines += 1;
            if newlines >= MAX_DIFF_LINES {
                cutoff = Some(offset + 1);
                break;
            }
        }
    }
    if let Some(cutoff) = cutoff
        && cutoff < diff.len()
    {
        diff.truncate(cutoff);
        diff.push_str("... diff truncated ...\n");
    }
    parse_diff_with_metadata(&diff, summary, metadata)
}

fn repository_root(start: &Path) -> Result<PathBuf> {
    let start = if start.is_file() {
        start.parent().unwrap_or(start)
    } else {
        start
    };

    let output = git_at(start, &["rev-parse", "--show-toplevel"])
        .with_context(|| format!("could not inspect {}", start.display()))?;
    let root = output.trim();
    if root.is_empty() {
        bail!("not a Git repository: {}", start.display());
    }
    Ok(PathBuf::from(root))
}

/// Resolve the repository, local review list and forge in one worker job.
pub fn load_list(start: &Path) -> Result<ReviewList> {
    let repo = repository_root(start)?;
    let reviews = load_reviews(&repo)?;
    let forge = forge::detect(&repo).ok().map(|remote| remote.kind);
    Ok(ReviewList {
        repo,
        reviews,
        forge,
    })
}

fn load_reviews(repo: &Path) -> Result<Vec<ReviewSummary>> {
    let mut reviews = Vec::new();

    let status =
        git(repo, &["status", "--porcelain=v1", "--untracked-files=all"]).unwrap_or_default();
    if !status.trim().is_empty() {
        let untracked = status
            .lines()
            .filter(|line| line.starts_with("?? "))
            .count();
        let stat = git(
            repo,
            &["diff", "--shortstat", &crate::git::working_diff_base(repo)?],
        )
        .unwrap_or_default();
        let stat = stat.trim();
        let subtitle = match (stat.is_empty(), untracked) {
            (false, 0) => stat.to_owned(),
            (false, count) => format!("{stat} · {count} untracked"),
            (true, 0) => "uncommitted changes".to_owned(),
            (true, count) => format!("{count} untracked file(s)"),
        };
        reviews.push(ReviewSummary {
            title: "Local changes".to_owned(),
            subtitle,
            kind: ReviewKind::Working,
        });
    }

    if let Some(base) = default_base(repo) {
        let range = format!("{base}...HEAD");
        let stat = git(repo, &["diff", "--shortstat", &range]).unwrap_or_default();
        let stat = stat.trim();
        if !stat.is_empty() {
            reviews.push(ReviewSummary {
                title: format!("Branch vs {base}"),
                subtitle: stat.to_owned(),
                kind: ReviewKind::Branch { base },
            });
        }
    }

    let log = git(
        repo,
        &[
            "log",
            "--format=%H%x09%h%x09%s%x09%ad",
            "--date=short",
            "-n",
            "15",
        ],
    )
    .unwrap_or_default();

    for line in log.lines() {
        let mut fields = line.splitn(4, '\t');
        let Some(hash) = fields.next() else { continue };
        let Some(short) = fields.next() else { continue };
        let Some(subject) = fields.next() else {
            continue;
        };
        let date = fields.next().unwrap_or_default();

        reviews.push(ReviewSummary {
            title: subject.to_owned(),
            subtitle: format!("{short} · {date}"),
            kind: ReviewKind::Commit {
                hash: hash.to_owned(),
            },
        });
    }

    Ok(reviews)
}

fn default_base(repo: &Path) -> Option<String> {
    if let Ok(output) = git(
        repo,
        &["symbolic-ref", "refs/remotes/origin/HEAD", "--short"],
    ) {
        let name = output.trim().trim_start_matches("origin/");
        if !name.is_empty() {
            return Some(name.to_owned());
        }
    }

    for candidate in ["main", "master"] {
        if git(repo, &["rev-parse", "--verify", candidate]).is_ok() {
            return Some(candidate.to_owned());
        }
    }

    None
}

fn untracked_diff(repo: &Path) -> Result<(String, Vec<DiffFileMeta>)> {
    let status = git(
        repo,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let mut diff = String::new();
    let mut metadata = Vec::new();

    for record in status.split('\0') {
        let Some(path) = record.strip_prefix("?? ") else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        let file = repo.join(path);
        let Ok(file) = fs::File::open(&file) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file
            .take(MAX_UNTRACKED_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() > MAX_UNTRACKED_BYTES
            || bytes.contains(&0)
        {
            diff.push_str(&format!(
                "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1 @@\n+[untracked file omitted]\n"
            ));
            metadata.push(DiffFileMeta {
                path: path.to_owned(),
                old_path: None,
                status: FileStatus::Added,
                untracked: true,
            });
            continue;
        }

        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        if lines.is_empty() {
            continue;
        }

        diff.push_str(&format!(
            "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
            lines.len()
        ));
        for line in lines {
            diff.push('+');
            diff.push_str(line);
            diff.push('\n');
        }
        metadata.push(DiffFileMeta {
            path: path.to_owned(),
            old_path: None,
            status: FileStatus::Added,
            untracked: true,
        });
    }

    Ok((diff, metadata))
}

fn diff_metadata(repo: &Path, args: &[&str]) -> Result<Vec<DiffFileMeta>> {
    Ok(parse_raw_metadata(&git(repo, args)?))
}

fn parse_raw_metadata(raw: &str) -> Vec<DiffFileMeta> {
    let mut fields = raw.split('\0');
    let mut metadata = Vec::new();

    while let Some(record) = fields.next() {
        let record = record.strip_prefix('\n').unwrap_or(record);
        let Some(header) = record.strip_prefix(':') else {
            continue;
        };
        let mut parts = header.split(' ');
        let _old_mode = parts.next();
        let _new_mode = parts.next();
        let _old_sha = parts.next();
        let _new_sha = parts.next();
        let status = parts.next().unwrap_or("M");
        let code = status.as_bytes().first().copied().unwrap_or(b'M');

        let (old_path, path) = match code {
            b'R' | b'C' => (
                Some(fields.next().unwrap_or_default().to_owned()),
                fields.next().unwrap_or_default().to_owned(),
            ),
            _ => (None, fields.next().unwrap_or_default().to_owned()),
        };
        if path.is_empty() {
            continue;
        }

        metadata.push(DiffFileMeta {
            path,
            old_path,
            status: match code {
                b'A' => FileStatus::Added,
                b'D' => FileStatus::Deleted,
                b'R' | b'C' => FileStatus::Renamed,
                _ => FileStatus::Modified,
            },
            untracked: false,
        });
    }

    metadata
}

fn diff_header_path(raw: &str) -> Option<String> {
    let raw = raw.split('\t').next().unwrap_or(raw);
    let raw = if let Some(quoted) = raw.strip_prefix('"').and_then(|raw| raw.strip_suffix('"')) {
        unescape_quoted_path(quoted)
    } else {
        raw.to_owned()
    };
    (raw != "/dev/null" && !raw.is_empty()).then_some(raw)
}

fn unescape_quoted_path(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(character) = chars.next() {
        if character != '\\' {
            output.push(character);
            continue;
        }
        match chars.next() {
            Some('n') => output.push('\n'),
            Some('t') => output.push('\t'),
            Some('r') => output.push('\r'),
            Some('\\') => output.push('\\'),
            Some('"') => output.push('"'),
            Some(other) => output.push(other),
            None => output.push('\\'),
        }
    }
    output
}

#[cfg(test)]
fn parse_diff(diff: &str, summary: ReviewSummary) -> ReviewDetail {
    parse_diff_with_metadata(diff, summary, Vec::new())
}

fn parse_diff_with_metadata(
    diff: &str,
    summary: ReviewSummary,
    metadata: Vec<DiffFileMeta>,
) -> ReviewDetail {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut current: Option<FileDiff> = None;
    let mut metadata = metadata.into_iter();
    let mut old_line = 0u32;
    let mut new_line = 0u32;
    let mut parsed_lines = 0usize;
    let mut truncated = false;
    let mut current_has_metadata = false;

    let mut raw_iter = diff.split('\n').peekable();
    while let Some(raw_line) = raw_iter.next() {
        // Ignore the trailing empty slice produced by a terminal `\n`.
        if raw_line.is_empty() && raw_iter.peek().is_none() {
            break;
        }
        let (raw, crlf) = match raw_line.strip_suffix('\r') {
            Some(stripped) => (stripped, true),
            None => (raw_line, false),
        };
        if parsed_lines >= MAX_DIFF_LINES {
            truncated = true;
            break;
        }

        if raw.starts_with("diff --git ") {
            if let Some(file) = current.take() {
                files.push(file);
            }

            let meta = metadata.next();
            let has_metadata = meta.is_some();
            let (path, old_path, status, untracked) = match meta {
                Some(meta) => (meta.path, meta.old_path, meta.status, meta.untracked),
                None => (
                    raw.split_whitespace()
                        .last()
                        .and_then(|value| value.strip_prefix("b/").or(Some(value)))
                        .unwrap_or("file")
                        .to_owned(),
                    None,
                    FileStatus::Modified,
                    false,
                ),
            };

            current = Some(FileDiff {
                path,
                old_path,
                status,
                additions: 0,
                deletions: 0,
                binary: false,
                untracked,
                headers: vec![raw.to_owned()],
                truncated: false,
                lines: Vec::new(),
                highlight: None,
            });
            current_has_metadata = has_metadata;
            continue;
        }

        let Some(file) = current.as_mut() else {
            continue;
        };

        if raw.starts_with("@@") {
            let (old_start, new_start) = parse_hunk_header(raw);
            old_line = old_start;
            new_line = new_start;
            file.lines.push(DiffLine {
                kind: DiffLineKind::Hunk,
                text: raw.to_owned(),
                old: None,
                new: None,
                crlf: false,
            });
            parsed_lines += 1;
            continue;
        }

        if let Some(rest) = raw.strip_prefix("--- ") {
            if file.lines.is_empty() {
                file.headers.push(raw.to_owned());
            }
            if !current_has_metadata && let Some(path) = diff_header_path(rest) {
                let path = path.strip_prefix("a/").unwrap_or(&path).to_owned();
                if path != file.path {
                    file.old_path = Some(path);
                }
            }
            continue;
        }

        if let Some(rest) = raw.strip_prefix("+++ ") {
            if file.lines.is_empty() {
                file.headers.push(raw.to_owned());
            }
            if !current_has_metadata {
                match diff_header_path(rest) {
                    Some(path) => {
                        let path = path.strip_prefix("b/").unwrap_or(&path).to_owned();
                        if file.old_path.as_deref().is_some_and(|old| old != path) {
                            file.status = FileStatus::Renamed;
                        } else {
                            file.old_path = None;
                        }
                        file.path = path;
                    }
                    None => {
                        if let Some(old) = file.old_path.take() {
                            file.path = old;
                        }
                        file.status = FileStatus::Deleted;
                    }
                }
            }
            continue;
        }

        if raw.starts_with("+++")
            || raw.starts_with("---")
            || raw.starts_with("index ")
            || raw.starts_with("similarity index")
            || raw.starts_with("dissimilarity index")
        {
            continue;
        }

        if raw.starts_with("old mode") || raw.starts_with("new mode") {
            if file.lines.is_empty() {
                file.headers.push(raw.to_owned());
            }
            continue;
        }

        if raw.starts_with("new file mode") {
            if file.lines.is_empty() {
                file.headers.push(raw.to_owned());
            }
            file.status = FileStatus::Added;
            continue;
        }

        if raw.starts_with("deleted file mode") {
            if file.lines.is_empty() {
                file.headers.push(raw.to_owned());
            }
            file.status = FileStatus::Deleted;
            continue;
        }

        if let Some(old_path) = raw.strip_prefix("rename from ") {
            if file.lines.is_empty() {
                file.headers.push(raw.to_owned());
            }
            if !current_has_metadata {
                file.old_path = Some(old_path.to_owned());
                file.status = FileStatus::Renamed;
            }
            continue;
        }

        if let Some(new_path) = raw.strip_prefix("rename to ") {
            if file.lines.is_empty() {
                file.headers.push(raw.to_owned());
            }
            if !current_has_metadata {
                file.path = new_path.to_owned();
                file.status = FileStatus::Renamed;
            }
            continue;
        }

        if raw.starts_with("Binary files") {
            file.binary = true;
            file.status = FileStatus::Binary;
            continue;
        }

        if let Some(text) = raw.strip_prefix('+') {
            file.additions += 1;
            file.lines.push(DiffLine {
                kind: DiffLineKind::Add,
                text: text.to_owned(),
                old: None,
                new: Some(new_line),
                crlf,
            });
            new_line += 1;
            parsed_lines += 1;
            continue;
        }

        if let Some(text) = raw.strip_prefix('-') {
            file.deletions += 1;
            file.lines.push(DiffLine {
                kind: DiffLineKind::Remove,
                text: text.to_owned(),
                old: Some(old_line),
                new: None,
                crlf,
            });
            old_line += 1;
            parsed_lines += 1;
            continue;
        }

        if let Some(text) = raw.strip_prefix(' ') {
            file.lines.push(DiffLine {
                kind: DiffLineKind::Context,
                text: text.to_owned(),
                old: Some(old_line),
                new: Some(new_line),
                crlf,
            });
            old_line += 1;
            new_line += 1;
            parsed_lines += 1;
            continue;
        }

        if raw.starts_with('\\') {
            file.lines.push(DiffLine {
                kind: DiffLineKind::Meta,
                text: raw.to_owned(),
                old: None,
                new: None,
                crlf: false,
            });
            parsed_lines += 1;
        }
    }

    if let Some(file) = current.take() {
        files.push(file);
    }

    if truncated && let Some(file) = files.last_mut() {
        file.truncated = true;
        file.lines.push(DiffLine {
            kind: DiffLineKind::Meta,
            text: "... diff truncated ...".to_owned(),
            old: None,
            new: None,
            crlf: false,
        });
    }

    let additions = files.iter().map(|file| file.additions).sum();
    let deletions = files.iter().map(|file| file.deletions).sum();

    ReviewDetail {
        summary,
        files,
        additions,
        deletions,
    }
}

fn parse_hunk_header(header: &str) -> (u32, u32) {
    let mut old = 1;
    let mut new = 1;

    for part in header.split_whitespace() {
        if let Some(value) = part.strip_prefix('-') {
            old = value
                .split(',')
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(1);
        } else if let Some(value) = part.strip_prefix('+') {
            new = value
                .split(',')
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(1);
        }
    }

    (old, new)
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    git_at(repo, args)
}

fn git_at(repo: &Path, args: &[&str]) -> Result<String> {
    let output = git_command()
        .arg("-c")
        .arg("color.ui=false")
        .arg("-c")
        .arg("core.quotepath=false")
        .arg("-c")
        .arg("diff.mnemonicPrefix=false")
        .arg("-c")
        .arg("diff.noprefix=false")
        .arg("-c")
        .arg("diff.srcPrefix=a/")
        .arg("-c")
        .arg("diff.dstPrefix=b/")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_PAGER", "cat")
        .env("LC_ALL", "C")
        .output()
        .context("could not run Git")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("Git {} failed: {}", args.join(" "), stderr.trim());
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
#[path = "tests/review.rs"]
mod tests;
