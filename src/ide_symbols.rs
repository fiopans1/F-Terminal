//! Lightweight, zero-dependency Go-to-Definition resolver for Java,
//! JavaScript/TypeScript, and Python in the Agent IDE window.
//!
//! Resolution prioritizes high-confidence targets in order:
//! 1. Explicit imports / module specifiers / barrel re-exports
//! 2. Receiver type context (`this.`/`self.`/`super.`, local/field type hints,
//!    module namespaces)
//! 3. Same-file and same-package definitions
//! 4. Fast workspace-wide candidate scan (`rg` → `git grep` → workspace index)

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::ide_search;
use crate::process;

const MAX_SCAN_FILE_BYTES: u64 = 512 * 1024;
const MAX_WORKSPACE_CANDIDATE_FILES: usize = 200;
const MAX_REEXPORT_DEPTH: usize = 3;
const MAX_RESULTS: usize = 40;

const JS_EXTENSIONS: &[&str] = &["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    Java,
    JavaScript,
    Python,
    Rust,
    Go,
    CCpp,
    CSharp,
    Kotlin,
    Ruby,
    Php,
}

impl Language {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "java" => Some(Self::Java),
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => Some(Self::JavaScript),
            "py" | "pyi" | "pyw" | "py3" => Some(Self::Python),
            "rs" => Some(Self::Rust),
            "go" => Some(Self::Go),
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hxx" | "hh" => Some(Self::CCpp),
            "cs" => Some(Self::CSharp),
            "kt" | "kts" => Some(Self::Kotlin),
            "rb" => Some(Self::Ruby),
            "php" => Some(Self::Php),
            _ => None,
        }
    }

    fn matches_path(self, path: &Path) -> bool {
        Self::from_path(path) == Some(self)
    }

    fn rg_globs(self) -> &'static [&'static str] {
        match self {
            Self::Java => &["*.java"],
            Self::JavaScript => &[
                "*.ts", "*.tsx", "*.js", "*.jsx", "*.mjs", "*.cjs", "*.mts", "*.cts",
            ],
            Self::Python => &["*.py", "*.pyi", "*.pyw", "*.py3"],
            Self::Rust => &["*.rs"],
            Self::Go => &["*.go"],
            Self::CCpp => &["*.c", "*.h", "*.cc", "*.cpp", "*.cxx", "*.hpp", "*.hxx"],
            Self::CSharp => &["*.cs"],
            Self::Kotlin => &["*.kt", "*.kts"],
            Self::Ruby => &["*.rb"],
            Self::Php => &["*.php"],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefinitionKind {
    Class,
    Interface,
    Enum,
    Record,
    TypeAlias,
    Method,
    Function,
    Field,
    Variable,
    Module,
}

impl DefinitionKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Class => "class",
            Self::Interface => "iface",
            Self::Enum => "enum",
            Self::Record => "record",
            Self::TypeAlias => "type",
            Self::Method => "method",
            Self::Function => "fn",
            Self::Field => "field",
            Self::Variable => "var",
            Self::Module => "file",
        }
    }

    fn is_type(self) -> bool {
        matches!(
            self,
            Self::Class | Self::Interface | Self::Enum | Self::Record | Self::TypeAlias
        )
    }

    fn is_callable(self) -> bool {
        matches!(self, Self::Method | Self::Function)
    }
}

/// Highlighted token under the cursor while holding Cmd (macOS) / Ctrl (Win/Linux).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverSymbol {
    pub row: usize,
    /// Inclusive 0-based character column.
    pub col_start: usize,
    /// Exclusive 0-based character column.
    pub col_end: usize,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolDefinition {
    pub path: PathBuf,
    pub rel_path: String,
    /// 0-based line index.
    pub row: usize,
    /// 0-based character column.
    pub col: usize,
    pub kind: DefinitionKind,
    pub container: Option<String>,
    pub preview: String,
    pub score: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefinitionLookup {
    /// Jump immediately to a single high-confidence definition.
    Jump(SymbolDefinition),
    /// Multiple plausible definitions; present a picker modal.
    Multiple(Vec<SymbolDefinition>),
    /// Cursor was already positioned on the only matching definition.
    AlreadyAtDefinition,
    /// No matching definition found in the workspace.
    NotFound,
}

/// Snapshot passed to the background resolver thread.
#[derive(Clone, Debug)]
pub struct ResolveRequest {
    pub root: PathBuf,
    pub path: PathBuf,
    pub row: usize,
    pub col: usize,
    pub allow_trailing_cursor: bool,
    pub lines: Vec<String>,
    pub workspace_files: Vec<String>,
    pub open_buffers: HashMap<PathBuf, Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SymbolTarget {
    Identifier {
        name: String,
        col_start: usize,
        col_end: usize,
        receiver: Option<String>,
        receiver_chain: Option<String>,
        is_call: bool,
        is_type_hint: bool,
        is_new: bool,
        is_annotation: bool,
    },
    /// Clicking directly on a quoted import path string in JS/TS (`'./utils/auth'`).
    JsModulePath {
        specifier: String,
        col_start: usize,
        col_end: usize,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct ScannedDef {
    pub name: String,
    pub row: usize,
    pub col: usize,
    pub kind: DefinitionKind,
    pub container: Option<String>,
    pub preview: String,
    pub is_exported: bool,
    pub is_default_export: bool,
}

#[derive(Clone, Debug)]
struct EnclosingClass {
    name: String,
    bases: Vec<String>,
}

/// Return the navigable token span at `(row, col)` for Cmd/Ctrl+Hover underlining.
pub fn hover_symbol_at(
    path: &Path,
    lines: &[String],
    row: usize,
    col: usize,
) -> Option<HoverSymbol> {
    let lang = Language::from_path(path)?;
    let target = extract_target_at(lang, lines, row, col, false)?;
    match target {
        SymbolTarget::Identifier {
            name,
            col_start,
            col_end,
            ..
        } => Some(HoverSymbol {
            row,
            col_start,
            col_end,
            label: name,
        }),
        SymbolTarget::JsModulePath {
            specifier,
            col_start,
            col_end,
        } => Some(HoverSymbol {
            row,
            col_start,
            col_end,
            label: specifier,
        }),
    }
}

/// Resolve the symbol under `(req.row, req.col)` into a jump target or candidate list.
pub fn resolve_definition(req: &ResolveRequest) -> (String, DefinitionLookup) {
    let Some(lang) = Language::from_path(&req.path) else {
        return (String::new(), DefinitionLookup::NotFound);
    };
    let Some(target) = extract_target_at(
        lang,
        &req.lines,
        req.row,
        req.col,
        req.allow_trailing_cursor,
    ) else {
        return (String::new(), DefinitionLookup::NotFound);
    };

    let workspace_files: Vec<String> = if req.workspace_files.is_empty() {
        ide_search::index_workspace_files(&req.root)
    } else {
        req.workspace_files.clone()
    };

    let ctx = ResolverContext {
        root: &req.root,
        current_path: &req.path,
        current_lines: &req.lines,
        lang,
        workspace_files: &workspace_files,
        open_buffers: &req.open_buffers,
    };

    match target {
        SymbolTarget::JsModulePath { specifier, .. } => {
            let lookup = ctx.resolve_js_module_target(&specifier);
            (specifier, lookup)
        }
        SymbolTarget::Identifier {
            name,
            receiver,
            receiver_chain,
            is_call,
            is_type_hint,
            is_new,
            is_annotation,
            ..
        } => {
            let lookup = ctx.resolve_identifier(
                &name,
                req.row,
                receiver.as_deref(),
                receiver_chain.as_deref(),
                is_call,
                is_type_hint,
                is_new,
                is_annotation,
            );
            (name, lookup)
        }
    }
}

struct ResolverContext<'a> {
    root: &'a Path,
    current_path: &'a Path,
    current_lines: &'a [String],
    lang: Language,
    workspace_files: &'a [String],
    open_buffers: &'a HashMap<PathBuf, Vec<String>>,
}

impl<'a> ResolverContext<'a> {
    fn rel_path(&self, path: &Path) -> String {
        path.strip_prefix(self.root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"))
    }

    fn read_file_lines(&self, path: &Path) -> Option<Vec<String>> {
        if path == self.current_path {
            return Some(self.current_lines.to_vec());
        }
        if let Some(lines) = self.open_buffers.get(path) {
            return Some(lines.clone());
        }
        let meta = fs::metadata(path).ok()?;
        if meta.len() > MAX_SCAN_FILE_BYTES {
            return None;
        }
        let text = fs::read_to_string(path).ok()?;
        Some(text.lines().map(ToOwned::to_owned).collect())
    }

    fn resolve_js_module_target(&self, specifier: &str) -> DefinitionLookup {
        let Some(target) = self.resolve_js_import_path(self.current_path, specifier) else {
            return DefinitionLookup::NotFound;
        };
        let rel = self.rel_path(&target);
        DefinitionLookup::Jump(SymbolDefinition {
            path: target,
            rel_path: rel,
            row: 0,
            col: 0,
            kind: DefinitionKind::Module,
            container: None,
            preview: specifier.to_owned(),
            score: 1200,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_identifier(
        &self,
        name: &str,
        row: usize,
        receiver: Option<&str>,
        receiver_chain: Option<&str>,
        is_call: bool,
        is_type_hint: bool,
        is_new: bool,
        is_annotation: bool,
    ) -> DefinitionLookup {
        let current_cleaned = sanitize_lines(self.lang, self.current_lines);
        let current_defs = scan_definitions(self.lang, self.current_lines, &current_cleaned);
        let enclosing_class =
            find_enclosing_class(self.lang, self.current_lines, &current_cleaned, row);
        let current_is_test = is_test_path(self.current_path);

        let mut candidates: Vec<SymbolDefinition> = Vec::new();
        let mut seen: HashSet<(PathBuf, usize, usize)> = HashSet::new();
        let mut at_definition = false;

        // Check whether cursor is already standing on a definition of `name`.
        for def in &current_defs {
            if def.name == name && def.row == row {
                at_definition = true;
            }
        }

        let add_candidate = |candidates: &mut Vec<SymbolDefinition>,
                             seen: &mut HashSet<(PathBuf, usize, usize)>,
                             at_definition: &mut bool,
                             path: PathBuf,
                             def: &ScannedDef,
                             base_score: i32,
                             exact_target: bool| {
            if path == self.current_path && def.row == row {
                *at_definition = true;
                return;
            }
            let key = (normalize_key_path(&path), def.row, def.col);
            if !seen.insert(key) {
                return;
            }
            let mut score = base_score;
            score += usage_kind_bonus(
                def.kind,
                name,
                receiver.is_some(),
                is_call,
                is_type_hint,
                is_new,
                is_annotation,
            );
            if !exact_target && !current_is_test && is_test_path(&path) {
                score -= 220;
            }
            if !exact_target && path != self.current_path {
                score += shared_dir_bonus(self.current_path, &path);
            }
            candidates.push(SymbolDefinition {
                rel_path: self.rel_path(&path),
                path,
                row: def.row,
                col: def.col,
                kind: def.kind,
                container: def.container.clone(),
                preview: def.preview.clone(),
                score,
            });
        };

        {
            let mut push_candidate =
                |path: PathBuf, def: &ScannedDef, base_score: i32, exact: bool| {
                    add_candidate(
                        &mut candidates,
                        &mut seen,
                        &mut at_definition,
                        path,
                        def,
                        base_score,
                        exact,
                    );
                };

            // 1. Direct language-specific import / receiver resolution.
            match self.lang {
                Language::Java => {
                    self.collect_java_targeted(
                        name,
                        row,
                        receiver,
                        receiver_chain,
                        &current_cleaned,
                        &current_defs,
                        enclosing_class.as_ref(),
                        &mut push_candidate,
                    );
                }
                Language::JavaScript => {
                    self.collect_js_targeted(
                        name,
                        row,
                        receiver,
                        receiver_chain,
                        &current_cleaned,
                        &current_defs,
                        enclosing_class.as_ref(),
                        &mut push_candidate,
                    );
                }
                Language::Python => {
                    self.collect_python_targeted(
                        name,
                        row,
                        receiver,
                        receiver_chain,
                        &current_cleaned,
                        &current_defs,
                        enclosing_class.as_ref(),
                        &mut push_candidate,
                    );
                }
                Language::Rust
                | Language::Go
                | Language::CCpp
                | Language::CSharp
                | Language::Kotlin
                | Language::Ruby
                | Language::Php => {}
            }

            // 2. Same-file definitions (local/enclosing class/top-level).
            for def in &current_defs {
                if def.name != name {
                    continue;
                }
                let same_class = enclosing_class
                    .as_ref()
                    .is_some_and(|c| def.container.as_deref() == Some(c.name.as_str()));
                let score = if receiver.is_some_and(|r| matches!(r, "this" | "self" | "cls")) {
                    if same_class { 1500 } else { 520 }
                } else if receiver.is_none() {
                    if same_class {
                        820
                    } else if def.container.is_none() {
                        760
                    } else {
                        600
                    }
                } else if receiver == def.container.as_deref() {
                    1450
                } else {
                    450
                };
                push_candidate(self.current_path.to_path_buf(), def, score, same_class);
            }
        }

        // If we already found a very high-confidence direct match (e.g. exact import,
        // `this.method` in enclosing class, or exact inferred receiver type), we can
        // skip the expensive workspace-wide scan.
        let has_decisive_targeted = candidates.iter().any(|c| c.score >= 1200);

        if !has_decisive_targeted {
            let mut push_candidate =
                |path: PathBuf, def: &ScannedDef, base_score: i32, exact: bool| {
                    add_candidate(
                        &mut candidates,
                        &mut seen,
                        &mut at_definition,
                        path,
                        def,
                        base_score,
                        exact,
                    );
                };
            self.collect_workspace_candidates(name, receiver, &mut push_candidate);
        }

        if candidates.is_empty() {
            return if at_definition {
                DefinitionLookup::AlreadyAtDefinition
            } else {
                DefinitionLookup::NotFound
            };
        }

        candidates.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.rel_path.cmp(&b.rel_path))
                .then_with(|| a.row.cmp(&b.row))
        });
        candidates.truncate(MAX_RESULTS);

        if candidates.len() == 1 {
            return DefinitionLookup::Jump(candidates.remove(0));
        }
        let first_score = candidates[0].score;
        let second_score = candidates[1].score;
        if first_score >= 950 && first_score >= second_score + 220 {
            return DefinitionLookup::Jump(candidates.remove(0));
        }

        DefinitionLookup::Multiple(candidates)
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_java_targeted<F>(
        &self,
        name: &str,
        row: usize,
        receiver: Option<&str>,
        receiver_chain: Option<&str>,
        current_cleaned: &[String],
        current_defs: &[ScannedDef],
        enclosing_class: Option<&EnclosingClass>,
        push: &mut F,
    ) where
        F: FnMut(PathBuf, &ScannedDef, i32, bool),
    {
        let imports = parse_java_imports(current_cleaned);

        // Case A: Clicking directly on a `package` / `import` line.
        if let Some(line) = current_cleaned.get(row) {
            let trimmed = line.trim();
            if trimmed.starts_with("import ") {
                for imp in &imports {
                    if imp.symbol == name || imp.owner_class.as_deref() == Some(name) {
                        if imp.is_static {
                            if let Some(owner) = &imp.owner_class {
                                let owner_fqn = format!("{}.{}", imp.package, owner);
                                for file in self.find_java_class_files(&owner_fqn) {
                                    self.scan_file_for_symbol(
                                        &file,
                                        name,
                                        Some(owner.as_str()),
                                        1550,
                                        true,
                                        push,
                                    );
                                }
                            }
                        } else {
                            let fqn = format!("{}.{}", imp.package, imp.symbol);
                            for file in self.find_java_class_files(&fqn) {
                                self.scan_file_for_symbol(&file, name, None, 1550, true, push);
                            }
                        }
                    }
                }
            }
        }

        // Case B: Receiver-based member lookup (`repo.findById()`, `super.run()`, `UserService.of()`).
        if let Some(recv) = receiver {
            if recv == "super" {
                if let Some(enc) = enclosing_class {
                    for base in &enc.bases {
                        self.resolve_java_member_on_type(
                            base,
                            name,
                            &imports,
                            current_defs,
                            1450,
                            push,
                        );
                    }
                }
            } else if recv == "this" {
                if let Some(enc) = enclosing_class {
                    let found_here = current_defs
                        .iter()
                        .any(|d| d.name == name && d.container.as_deref() == Some(&enc.name));
                    if !found_here {
                        for base in &enc.bases {
                            self.resolve_java_member_on_type(
                                base,
                                name,
                                &imports,
                                current_defs,
                                1380,
                                push,
                            );
                        }
                    }
                }
            } else if starts_uppercase(recv) {
                self.resolve_java_member_on_type(recv, name, &imports, current_defs, 1500, push);
            } else if let Some(inferred_type) =
                infer_java_var_type(current_cleaned, row, recv, receiver_chain)
            {
                self.resolve_java_member_on_type(
                    &inferred_type,
                    name,
                    &imports,
                    current_defs,
                    1460,
                    push,
                );
            }
            return;
        }

        // Case C: Unqualified symbol — check explicit/static imports, enclosing class bases, same package.
        for imp in &imports {
            if imp.is_static && imp.symbol == name {
                if let Some(owner) = &imp.owner_class {
                    let owner_fqn = format!("{}.{}", imp.package, owner);
                    for file in self.find_java_class_files(&owner_fqn) {
                        self.scan_file_for_symbol(
                            &file,
                            name,
                            Some(owner.as_str()),
                            1520,
                            true,
                            push,
                        );
                    }
                }
            } else if !imp.is_static && !imp.is_wildcard && imp.symbol == name {
                let fqn = format!("{}.{}", imp.package, imp.symbol);
                for file in self.find_java_class_files(&fqn) {
                    self.scan_file_for_symbol(&file, name, None, 1520, true, push);
                }
                // Inner class import: `import com.acme.Outer.Inner;`
                if let Some((outer_pkg, outer_cls)) = imp.package.rsplit_once('.')
                    && starts_uppercase(outer_cls)
                {
                    let outer_fqn = format!("{outer_pkg}.{outer_cls}");
                    for file in self.find_java_class_files(&outer_fqn) {
                        self.scan_file_for_symbol(&file, name, None, 1480, true, push);
                    }
                }
            } else if imp.is_wildcard && !imp.is_static && starts_uppercase(name) {
                let fqn = format!("{}.{name}", imp.package);
                for file in self.find_java_class_files(&fqn) {
                    self.scan_file_for_symbol(&file, name, None, 1380, true, push);
                }
            } else if imp.is_wildcard
                && imp.is_static
                && let Some(owner) = &imp.owner_class
            {
                let owner_fqn = format!("{}.{}", imp.package, owner);
                for file in self.find_java_class_files(&owner_fqn) {
                    self.scan_file_for_symbol(&file, name, Some(owner.as_str()), 1350, true, push);
                }
            }
        }

        // Same-package class `<Dir>/<Name>.java`
        if starts_uppercase(name)
            && let Some(parent) = self.current_path.parent()
        {
            let sibling = parent.join(format!("{name}.java"));
            if sibling != self.current_path && sibling.is_file() {
                self.scan_file_for_symbol(&sibling, name, None, 1420, true, push);
            }
        }

        // Inherited member called unqualified inside a subclass.
        if let Some(enc) = enclosing_class {
            let found_here = current_defs
                .iter()
                .any(|d| d.name == name && d.container.as_deref() == Some(&enc.name));
            if !found_here {
                for base in &enc.bases {
                    self.resolve_java_member_on_type(
                        base,
                        name,
                        &imports,
                        current_defs,
                        1280,
                        push,
                    );
                }
            }
        }
    }

    fn resolve_java_member_on_type<F>(
        &self,
        type_name: &str,
        member_name: &str,
        imports: &[JavaImport],
        current_defs: &[ScannedDef],
        score: i32,
        push: &mut F,
    ) where
        F: FnMut(PathBuf, &ScannedDef, i32, bool),
    {
        // Check inner / same-file class first.
        for def in current_defs {
            if def.name == member_name && def.container.as_deref() == Some(type_name) {
                push(self.current_path.to_path_buf(), def, score + 40, true);
            }
        }

        let files = self.find_java_files_for_simple_type(type_name, imports);
        for file in files {
            let Some(lines) = self.read_file_lines(&file) else {
                continue;
            };
            let cleaned = sanitize_lines(Language::Java, &lines);
            let defs = scan_definitions(Language::Java, &lines, &cleaned);
            let mut found = false;
            for def in &defs {
                if def.name == member_name {
                    let s = if def.container.as_deref() == Some(type_name) {
                        score
                    } else {
                        score - 120
                    };
                    push(file.clone(), def, s, true);
                    found = true;
                }
            }
            // Follow 1 level of inheritance on the target class (`extends Base`).
            if !found {
                let target_imports = parse_java_imports(&cleaned);
                for base in find_java_bases_of(&cleaned, type_name) {
                    for base_file in self.find_java_files_for_simple_type(&base, &target_imports) {
                        if base_file != file {
                            self.scan_file_for_symbol(
                                &base_file,
                                member_name,
                                Some(base.as_str()),
                                score - 140,
                                true,
                                push,
                            );
                        }
                    }
                }
            }
        }
    }

    fn find_java_files_for_simple_type(
        &self,
        type_name: &str,
        imports: &[JavaImport],
    ) -> Vec<PathBuf> {
        let mut results = Vec::new();
        for imp in imports {
            if !imp.is_static && !imp.is_wildcard && imp.symbol == type_name {
                let fqn = format!("{}.{}", imp.package, imp.symbol);
                results.extend(self.find_java_class_files(&fqn));
            }
        }
        if results.is_empty()
            && let Some(parent) = self.current_path.parent()
        {
            let sibling = parent.join(format!("{type_name}.java"));
            if sibling.is_file() {
                results.push(sibling);
            }
        }
        if results.is_empty() {
            for imp in imports {
                if imp.is_wildcard && !imp.is_static {
                    let fqn = format!("{}.{type_name}", imp.package);
                    results.extend(self.find_java_class_files(&fqn));
                }
            }
        }
        if results.is_empty() {
            let suffix = format!("/{type_name}.java");
            let exact = format!("{type_name}.java");
            for rel in self.workspace_files {
                if rel == &exact || rel.ends_with(&suffix) {
                    results.push(self.root.join(rel));
                }
            }
        }
        results.sort_by(|a, b| {
            shared_dir_bonus(self.current_path, b)
                .cmp(&shared_dir_bonus(self.current_path, a))
                .then_with(|| a.cmp(b))
        });
        results.dedup();
        results
    }

    fn find_java_class_files(&self, fqn: &str) -> Vec<PathBuf> {
        let rel_suffix = format!("{}.java", fqn.replace('.', "/"));
        let slash_suffix = format!("/{rel_suffix}");
        let mut matches: Vec<PathBuf> = self
            .workspace_files
            .iter()
            .filter(|rel| rel.as_str() == rel_suffix || rel.ends_with(&slash_suffix))
            .map(|rel| self.root.join(rel))
            .collect();
        if matches.is_empty() {
            for candidate in [
                self.root.join(&rel_suffix),
                self.root.join("src").join(&rel_suffix),
                self.root
                    .join("src")
                    .join("main")
                    .join("java")
                    .join(&rel_suffix),
                self.root
                    .join("src")
                    .join("test")
                    .join("java")
                    .join(&rel_suffix),
            ] {
                if candidate.is_file() {
                    matches.push(candidate);
                }
            }
        }
        matches.sort_by(|a, b| {
            shared_dir_bonus(self.current_path, b)
                .cmp(&shared_dir_bonus(self.current_path, a))
                .then_with(|| a.cmp(b))
        });
        matches.dedup();
        matches
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_js_targeted<F>(
        &self,
        name: &str,
        row: usize,
        receiver: Option<&str>,
        receiver_chain: Option<&str>,
        current_cleaned: &[String],
        current_defs: &[ScannedDef],
        enclosing_class: Option<&EnclosingClass>,
        push: &mut F,
    ) where
        F: FnMut(PathBuf, &ScannedDef, i32, bool),
    {
        let imports = parse_js_imports(self.current_lines);

        // Case A: Receiver expression (`this.foo`, `super.foo`, `api.fetch`, `svc.run`).
        if let Some(recv) = receiver {
            if recv == "this" {
                if let Some(enc) = enclosing_class {
                    let found_here = current_defs
                        .iter()
                        .any(|d| d.name == name && d.container.as_deref() == Some(&enc.name));
                    if !found_here {
                        for base in &enc.bases {
                            self.resolve_js_member_on_type(
                                base,
                                name,
                                &imports,
                                current_defs,
                                1380,
                                push,
                            );
                        }
                    }
                }
                return;
            }
            if recv == "super" {
                if let Some(enc) = enclosing_class {
                    for base in &enc.bases {
                        self.resolve_js_member_on_type(
                            base,
                            name,
                            &imports,
                            current_defs,
                            1450,
                            push,
                        );
                    }
                }
                return;
            }

            // Namespace / default module import (`import * as auth from './auth'; auth.login()`)
            for imp in &imports {
                if imp.local_name == recv
                    && let Some(target_file) =
                        self.resolve_js_import_path(self.current_path, &imp.specifier)
                {
                    let mut visited = HashSet::new();
                    self.resolve_js_symbol_in_module(
                        &target_file,
                        name,
                        false,
                        1520,
                        0,
                        &mut visited,
                        push,
                    );
                }
            }

            if starts_uppercase(recv) {
                self.resolve_js_member_on_type(recv, name, &imports, current_defs, 1480, push);
            } else if let Some(inferred_type) =
                infer_js_var_type(current_cleaned, row, recv, receiver_chain)
            {
                self.resolve_js_member_on_type(
                    &inferred_type,
                    name,
                    &imports,
                    current_defs,
                    1440,
                    push,
                );
            }
            return;
        }

        // Case B: Direct imported or re-exported symbol (`import { Foo as Bar } from './mod'`).
        if let Some(line) = self.current_lines.get(row)
            && line.trim_start().starts_with("export")
        {
            for re in parse_js_reexports(&self.current_lines[row..=row]) {
                let target_spec = match &re.kind {
                    JsReexportKind::Named { original, exported }
                        if exported == name || original == name =>
                    {
                        Some((original.as_str(), original == "default"))
                    }
                    _ => None,
                };
                if let Some((orig, prefer_default)) = target_spec
                    && let Some(target_file) =
                        self.resolve_js_import_path(self.current_path, &re.specifier)
                {
                    let mut visited = HashSet::new();
                    self.resolve_js_symbol_in_module(
                        &target_file,
                        orig,
                        prefer_default,
                        1560,
                        0,
                        &mut visited,
                        push,
                    );
                }
            }
        }
        for imp in &imports {
            let matches_local = imp.local_name == name;
            let matches_imported = imp.imported_name.as_deref() == Some(name)
                && self
                    .current_lines
                    .get(row)
                    .is_some_and(|l| l.contains("import") || l.contains("from"));
            if !matches_local && !matches_imported {
                continue;
            }
            let Some(target_file) = self.resolve_js_import_path(self.current_path, &imp.specifier)
            else {
                continue;
            };
            match &imp.kind {
                JsImportKind::Namespace => {
                    let rel = self.rel_path(&target_file);
                    let synthetic = ScannedDef {
                        name: name.to_owned(),
                        row: 0,
                        col: 0,
                        kind: DefinitionKind::Module,
                        container: None,
                        preview: rel,
                        is_exported: true,
                        is_default_export: false,
                    };
                    push(target_file, &synthetic, 1520, true);
                }
                JsImportKind::Default => {
                    let mut visited = HashSet::new();
                    let target_name = imp.imported_name.as_deref().unwrap_or(name);
                    self.resolve_js_symbol_in_module(
                        &target_file,
                        target_name,
                        true,
                        1550,
                        0,
                        &mut visited,
                        push,
                    );
                }
                JsImportKind::Named => {
                    let target_name = imp.imported_name.as_deref().unwrap_or(name);
                    let mut visited = HashSet::new();
                    self.resolve_js_symbol_in_module(
                        &target_file,
                        target_name,
                        false,
                        1560,
                        0,
                        &mut visited,
                        push,
                    );
                }
            }
        }
    }

    fn resolve_js_member_on_type<F>(
        &self,
        type_name: &str,
        member_name: &str,
        imports: &[JsImport],
        current_defs: &[ScannedDef],
        score: i32,
        push: &mut F,
    ) where
        F: FnMut(PathBuf, &ScannedDef, i32, bool),
    {
        for def in current_defs {
            if def.name == member_name && def.container.as_deref() == Some(type_name) {
                push(self.current_path.to_path_buf(), def, score + 40, true);
            }
        }
        for imp in imports {
            if imp.local_name == type_name
                && let Some(file) = self.resolve_js_import_path(self.current_path, &imp.specifier)
            {
                let original_type = imp.imported_name.as_deref().unwrap_or(type_name);
                let is_default = imp.kind == JsImportKind::Default;
                self.scan_js_member_in_file(
                    &file,
                    original_type,
                    is_default,
                    member_name,
                    score,
                    push,
                );
            }
        }
    }

    fn scan_js_member_in_file<F>(
        &self,
        file: &Path,
        type_name: &str,
        allow_default_container: bool,
        member_name: &str,
        score: i32,
        push: &mut F,
    ) where
        F: FnMut(PathBuf, &ScannedDef, i32, bool),
    {
        let Some(lines) = self.read_file_lines(file) else {
            return;
        };
        let cleaned = sanitize_lines(Language::JavaScript, &lines);
        let defs = scan_definitions(Language::JavaScript, &lines, &cleaned);
        let default_container = if allow_default_container {
            defs.iter()
                .find(|d| d.is_default_export)
                .map(|d| d.name.clone())
                .or_else(|| find_js_default_export_ident(&cleaned))
        } else {
            None
        };
        let mut found = false;
        for def in &defs {
            let matches_container = def.container.as_deref() == Some(type_name)
                || default_container
                    .as_deref()
                    .is_some_and(|dc| def.container.as_deref() == Some(dc));
            if def.name == member_name && matches_container {
                push(file.to_path_buf(), def, score, true);
                found = true;
            }
        }
        if !found {
            // Follow barrel re-export of `type_name` (`export { UserService } from './user-service'`).
            for re in parse_js_reexports(&lines) {
                let matches = match &re.kind {
                    JsReexportKind::Star => true,
                    JsReexportKind::Named { exported, .. } => exported == type_name,
                };
                if matches
                    && let Some(next_file) = self.resolve_js_import_path(file, &re.specifier)
                    && next_file != file
                {
                    let inner_name = match &re.kind {
                        JsReexportKind::Named { original, .. } => original.as_str(),
                        JsReexportKind::Star => type_name,
                    };
                    self.scan_file_for_symbol(
                        &next_file,
                        member_name,
                        Some(inner_name),
                        score - 40,
                        true,
                        push,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_js_symbol_in_module<F>(
        &self,
        file: &Path,
        target_name: &str,
        prefer_default: bool,
        score: i32,
        depth: usize,
        visited: &mut HashSet<PathBuf>,
        push: &mut F,
    ) where
        F: FnMut(PathBuf, &ScannedDef, i32, bool),
    {
        if depth > MAX_REEXPORT_DEPTH || !visited.insert(normalize_key_path(file)) {
            return;
        }
        let Some(lines) = self.read_file_lines(file) else {
            return;
        };
        let cleaned = sanitize_lines(Language::JavaScript, &lines);
        let defs = scan_definitions(Language::JavaScript, &lines, &cleaned);

        let mut found = false;
        if prefer_default {
            // 1. Direct `export default class Foo` / `export default function foo`
            for def in &defs {
                if def.is_default_export {
                    push(file.to_path_buf(), def, score + 20, true);
                    found = true;
                }
            }
            // 2. Trailing `export default Foo;` referencing a local declaration `Foo`
            if !found && let Some(default_ident) = find_js_default_export_ident(&cleaned) {
                for def in &defs {
                    if def.name == default_ident && def.container.is_none() {
                        push(file.to_path_buf(), def, score + 10, true);
                        found = true;
                    }
                }
            }
        }

        if !found {
            for def in &defs {
                if def.name == target_name {
                    let s = if def.is_exported {
                        score
                    } else if def.container.is_none() {
                        score - 40
                    } else {
                        score - 120
                    };
                    push(file.to_path_buf(), def, s, true);
                    found = true;
                }
            }
        }

        if !found {
            // Follow barrel re-exports (`export { Foo } from './foo'`, `export * from './foo'`).
            for re in parse_js_reexports(&lines) {
                match &re.kind {
                    JsReexportKind::Named { original, exported }
                        if exported == target_name || (prefer_default && exported == "default") =>
                    {
                        if let Some(next_file) = self.resolve_js_import_path(file, &re.specifier) {
                            let next_default = original == "default";
                            let next_name = if next_default {
                                target_name
                            } else {
                                original.as_str()
                            };
                            self.resolve_js_symbol_in_module(
                                &next_file,
                                next_name,
                                next_default,
                                score - 25,
                                depth + 1,
                                visited,
                                push,
                            );
                        }
                    }
                    JsReexportKind::Star => {
                        if let Some(next_file) = self.resolve_js_import_path(file, &re.specifier) {
                            self.resolve_js_symbol_in_module(
                                &next_file,
                                target_name,
                                false,
                                score - 40,
                                depth + 1,
                                visited,
                                push,
                            );
                        }
                    }
                    JsReexportKind::Named { .. } => {}
                }
            }
        }

        // If `import Foo from './foo'` resolved to an existing file that only has
        // an anonymous `export default { ... }`, still jump to the file's `export default` line.
        if !found && prefer_default {
            for (idx, line) in cleaned.iter().enumerate() {
                if let Some(pos) = line.find("export default") {
                    let col = lines[idx][..pos].chars().count();
                    let synthetic = ScannedDef {
                        name: target_name.to_owned(),
                        row: idx,
                        col,
                        kind: DefinitionKind::Module,
                        container: None,
                        preview: lines[idx].trim().chars().take(120).collect(),
                        is_exported: true,
                        is_default_export: true,
                    };
                    push(file.to_path_buf(), &synthetic, score - 60, true);
                    break;
                }
            }
        }
    }

    fn resolve_js_import_path(&self, from_file: &Path, specifier: &str) -> Option<PathBuf> {
        let spec = specifier.trim();
        if spec.is_empty() {
            return None;
        }
        // Strip query/hash fragments (`./foo.js?raw`).
        let spec = spec.split(['?', '#']).next().unwrap_or(spec);

        if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
            let base_dir = from_file.parent()?;
            let joined = normalize_path(&base_dir.join(spec));
            return resolve_js_file_candidates(&joined);
        }

        // Common workspace aliases (`@/foo`, `~/foo`, `src/foo`).
        let stripped = spec
            .strip_prefix("@/")
            .or_else(|| spec.strip_prefix("~/"))
            .unwrap_or(spec);

        for candidate_base in [
            self.root.join(stripped),
            self.root.join("src").join(stripped),
        ] {
            if let Some(found) = resolve_js_file_candidates(&candidate_base) {
                return Some(found);
            }
        }

        // Workspace suffix fallback for monorepos / tsconfig baseUrl.
        let mut suffix_candidates = Vec::new();
        suffix_candidates.push(stripped.to_owned());
        for ext in JS_EXTENSIONS {
            suffix_candidates.push(format!("{stripped}.{ext}"));
            suffix_candidates.push(format!("{stripped}/index.{ext}"));
        }
        for rel in self.workspace_files {
            for cand in &suffix_candidates {
                if rel == cand || rel.ends_with(&format!("/{cand}")) {
                    return Some(self.root.join(rel));
                }
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_python_targeted<F>(
        &self,
        name: &str,
        row: usize,
        receiver: Option<&str>,
        receiver_chain: Option<&str>,
        current_cleaned: &[String],
        current_defs: &[ScannedDef],
        enclosing_class: Option<&EnclosingClass>,
        push: &mut F,
    ) where
        F: FnMut(PathBuf, &ScannedDef, i32, bool),
    {
        let imports = parse_python_imports(self.current_lines);

        // Case A: Receiver (`self.foo`, `cls.foo`, `super().foo`, `mod.func`, `svc.run`).
        if let Some(recv) = receiver {
            if matches!(recv, "self" | "cls") {
                if let Some(enc) = enclosing_class {
                    let found_here = current_defs
                        .iter()
                        .any(|d| d.name == name && d.container.as_deref() == Some(&enc.name));
                    if !found_here {
                        for base in &enc.bases {
                            self.resolve_python_member_on_type(
                                base,
                                name,
                                &imports,
                                current_defs,
                                1380,
                                push,
                            );
                        }
                    }
                }
                return;
            }
            if recv == "super" {
                if let Some(enc) = enclosing_class {
                    for base in &enc.bases {
                        self.resolve_python_member_on_type(
                            base,
                            name,
                            &imports,
                            current_defs,
                            1460,
                            push,
                        );
                    }
                }
                return;
            }

            // Module import lookup (`import pkg.auth as auth; auth.login()` or `pkg.auth.login()`).
            let lookup_chain = receiver_chain.unwrap_or(recv);
            let full_dotted = format!("{lookup_chain}.{name}");
            for imp in &imports {
                if imp.module_path == full_dotted
                    && let Some(file) = self.resolve_python_module_path(
                        self.current_path,
                        imp.relative_dots,
                        &imp.module_path,
                    )
                {
                    let rel = self.rel_path(&file);
                    let synthetic = ScannedDef {
                        name: name.to_owned(),
                        row: 0,
                        col: 0,
                        kind: DefinitionKind::Module,
                        container: None,
                        preview: rel,
                        is_exported: true,
                        is_default_export: false,
                    };
                    push(file, &synthetic, 1520, true);
                    continue;
                }
                if imp.local_name == recv || imp.module_path == lookup_chain {
                    let target_module = match &imp.kind {
                        PythonImportKind::Module => Some(imp.module_path.clone()),
                        PythonImportKind::From { original } => {
                            if imp.module_path.is_empty() {
                                Some(original.clone())
                            } else {
                                Some(format!("{}.{original}", imp.module_path))
                            }
                        }
                    };
                    if let Some(mod_path) = target_module
                        && let Some(file) = self.resolve_python_module_path(
                            self.current_path,
                            imp.relative_dots,
                            &mod_path,
                        )
                    {
                        let mut visited = HashSet::new();
                        self.resolve_python_symbol_in_module(
                            &file,
                            name,
                            1520,
                            0,
                            &mut visited,
                            push,
                        );
                    }
                }
            }

            if starts_uppercase(recv) {
                self.resolve_python_member_on_type(recv, name, &imports, current_defs, 1480, push);
            } else if let Some(inferred_type) =
                infer_python_var_type(current_cleaned, row, recv, receiver_chain)
            {
                self.resolve_python_member_on_type(
                    &inferred_type,
                    name,
                    &imports,
                    current_defs,
                    1440,
                    push,
                );
            }
            return;
        }

        // Case B: Direct imported symbol (`from pkg.mod import Foo as Bar` or `import pkg.mod`).
        for imp in &imports {
            match &imp.kind {
                PythonImportKind::From { original } => {
                    let on_import_line = self
                        .current_lines
                        .get(row)
                        .is_some_and(|l| l.contains("import"));
                    if imp.local_name == name || (on_import_line && original == name) {
                        // First check if `original` itself is a submodule (`from pkg import utils`).
                        let submod = if imp.module_path.is_empty() {
                            original.clone()
                        } else {
                            format!("{}.{original}", imp.module_path)
                        };
                        if let Some(mod_file) = self.resolve_python_module_path(
                            self.current_path,
                            imp.relative_dots,
                            &imp.module_path,
                        ) {
                            let mut visited = HashSet::new();
                            self.resolve_python_symbol_in_module(
                                &mod_file,
                                original,
                                1560,
                                0,
                                &mut visited,
                                push,
                            );
                        }
                        if let Some(sub_file) = self.resolve_python_module_path(
                            self.current_path,
                            imp.relative_dots,
                            &submod,
                        ) {
                            let rel = self.rel_path(&sub_file);
                            let synthetic = ScannedDef {
                                name: original.clone(),
                                row: 0,
                                col: 0,
                                kind: DefinitionKind::Module,
                                container: None,
                                preview: rel,
                                is_exported: true,
                                is_default_export: false,
                            };
                            push(sub_file, &synthetic, 1440, true);
                        }
                    } else if on_import_line
                        && imp.module_path.split('.').next_back() == Some(name)
                        && let Some(mod_file) = self.resolve_python_module_path(
                            self.current_path,
                            imp.relative_dots,
                            &imp.module_path,
                        )
                    {
                        let rel = self.rel_path(&mod_file);
                        let synthetic = ScannedDef {
                            name: name.to_owned(),
                            row: 0,
                            col: 0,
                            kind: DefinitionKind::Module,
                            container: None,
                            preview: rel,
                            is_exported: true,
                            is_default_export: false,
                        };
                        push(mod_file, &synthetic, 1500, true);
                    }
                }
                PythonImportKind::Module => {
                    if (imp.local_name == name
                        || imp.module_path.split('.').next_back() == Some(name))
                        && let Some(mod_file) = self.resolve_python_module_path(
                            self.current_path,
                            imp.relative_dots,
                            &imp.module_path,
                        )
                    {
                        let rel = self.rel_path(&mod_file);
                        let synthetic = ScannedDef {
                            name: name.to_owned(),
                            row: 0,
                            col: 0,
                            kind: DefinitionKind::Module,
                            container: None,
                            preview: rel,
                            is_exported: true,
                            is_default_export: false,
                        };
                        push(mod_file, &synthetic, 1500, true);
                    }
                }
            }
        }
    }

    fn resolve_python_member_on_type<F>(
        &self,
        type_name: &str,
        member_name: &str,
        imports: &[PythonImport],
        current_defs: &[ScannedDef],
        score: i32,
        push: &mut F,
    ) where
        F: FnMut(PathBuf, &ScannedDef, i32, bool),
    {
        for def in current_defs {
            if def.name == member_name && def.container.as_deref() == Some(type_name) {
                push(self.current_path.to_path_buf(), def, score + 40, true);
            }
        }
        for imp in imports {
            if imp.local_name == type_name
                && let PythonImportKind::From { original } = &imp.kind
                && let Some(file) = self.resolve_python_module_path(
                    self.current_path,
                    imp.relative_dots,
                    &imp.module_path,
                )
            {
                let mut visited = HashSet::new();
                self.resolve_python_member_in_module(
                    &file,
                    original,
                    member_name,
                    score,
                    0,
                    &mut visited,
                    push,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_python_member_in_module<F>(
        &self,
        file: &Path,
        class_name: &str,
        member_name: &str,
        score: i32,
        depth: usize,
        visited: &mut HashSet<PathBuf>,
        push: &mut F,
    ) where
        F: FnMut(PathBuf, &ScannedDef, i32, bool),
    {
        if depth > MAX_REEXPORT_DEPTH || !visited.insert(normalize_key_path(file)) {
            return;
        }
        let Some(lines) = self.read_file_lines(file) else {
            return;
        };
        let cleaned = sanitize_lines(Language::Python, &lines);
        let defs = scan_definitions(Language::Python, &lines, &cleaned);
        let mut found = false;
        for def in &defs {
            if def.name == member_name && def.container.as_deref() == Some(class_name) {
                push(file.to_path_buf(), def, score, true);
                found = true;
            }
        }
        if !found {
            // Follow re-exports inside `__init__.py` or base classes inside the file.
            for imp in parse_python_imports(&lines) {
                if imp.local_name == class_name
                    && let PythonImportKind::From { original } = &imp.kind
                    && let Some(next_file) =
                        self.resolve_python_module_path(file, imp.relative_dots, &imp.module_path)
                {
                    self.resolve_python_member_in_module(
                        &next_file,
                        original,
                        member_name,
                        score - 30,
                        depth + 1,
                        visited,
                        push,
                    );
                }
            }
        }
    }

    fn resolve_python_symbol_in_module<F>(
        &self,
        file: &Path,
        target_name: &str,
        score: i32,
        depth: usize,
        visited: &mut HashSet<PathBuf>,
        push: &mut F,
    ) where
        F: FnMut(PathBuf, &ScannedDef, i32, bool),
    {
        if depth > MAX_REEXPORT_DEPTH || !visited.insert(normalize_key_path(file)) {
            return;
        }
        let Some(lines) = self.read_file_lines(file) else {
            return;
        };
        let cleaned = sanitize_lines(Language::Python, &lines);
        let defs = scan_definitions(Language::Python, &lines, &cleaned);
        let mut found = false;
        for def in &defs {
            if def.name == target_name {
                let s = if def.container.is_none() {
                    score
                } else {
                    score - 120
                };
                push(file.to_path_buf(), def, s, true);
                found = true;
            }
        }
        if !found {
            // Follow package re-exports (`from .auth import AuthService` in `__init__.py`).
            for imp in parse_python_imports(&lines) {
                if imp.local_name == target_name
                    && let PythonImportKind::From { original } = &imp.kind
                    && let Some(next_file) =
                        self.resolve_python_module_path(file, imp.relative_dots, &imp.module_path)
                {
                    self.resolve_python_symbol_in_module(
                        &next_file,
                        original,
                        score - 30,
                        depth + 1,
                        visited,
                        push,
                    );
                }
            }
        }
    }

    fn resolve_python_module_path(
        &self,
        from_file: &Path,
        relative_dots: usize,
        module_path: &str,
    ) -> Option<PathBuf> {
        let rel_parts: Vec<&str> = module_path
            .split('.')
            .filter(|part| !part.is_empty())
            .collect();

        if relative_dots > 0 {
            let mut dir = from_file.parent()?;
            for _ in 1..relative_dots {
                dir = dir.parent()?;
            }
            let mut base = dir.to_path_buf();
            for part in &rel_parts {
                base.push(part);
            }
            return resolve_python_file_candidates(&base);
        }

        if rel_parts.is_empty() {
            return None;
        }
        let joined_rel = rel_parts.join("/");
        for root_prefix in [self.root.to_path_buf(), self.root.join("src")] {
            let base = root_prefix.join(&joined_rel);
            if let Some(found) = resolve_python_file_candidates(&base) {
                return Some(found);
            }
        }
        // Workspace suffix match (e.g. `backend/app/services/auth.py`).
        let candidates = [
            format!("{joined_rel}.py"),
            format!("{joined_rel}/__init__.py"),
            format!("{joined_rel}.pyi"),
        ];
        for rel in self.workspace_files {
            for cand in &candidates {
                if rel == cand || rel.ends_with(&format!("/{cand}")) {
                    return Some(self.root.join(rel));
                }
            }
        }
        None
    }

    fn scan_file_for_symbol<F>(
        &self,
        file: &Path,
        symbol: &str,
        preferred_container: Option<&str>,
        score: i32,
        exact_target: bool,
        push: &mut F,
    ) where
        F: FnMut(PathBuf, &ScannedDef, i32, bool),
    {
        let Some(lines) = self.read_file_lines(file) else {
            return;
        };
        let cleaned = sanitize_lines(self.lang, &lines);
        let defs = scan_definitions(self.lang, &lines, &cleaned);
        for def in &defs {
            if def.name == symbol {
                let s = match preferred_container {
                    Some(c) if def.container.as_deref() == Some(c) => score + 40,
                    Some(_) => score - 80,
                    None => score,
                };
                push(file.to_path_buf(), def, s, exact_target);
            }
        }
    }

    fn collect_workspace_candidates<F>(&self, name: &str, receiver: Option<&str>, push: &mut F)
    where
        F: FnMut(PathBuf, &ScannedDef, i32, bool),
    {
        let mut candidate_files =
            find_files_containing_identifier(self.root, self.lang, name, self.workspace_files);

        // Also include open unsaved editor buffers of the same language.
        for path in self.open_buffers.keys() {
            if self.lang.matches_path(path) && path != self.current_path {
                candidate_files.push(path.clone());
            }
        }

        // Prioritize files in the same directory/module first, and filenames matching `name`.
        let name_lower = name.to_ascii_lowercase();
        candidate_files.sort_by(|a, b| {
            let a_stem = a
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(&name_lower));
            let b_stem = b
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(&name_lower));
            b_stem
                .cmp(&a_stem)
                .then_with(|| {
                    shared_dir_bonus(self.current_path, b)
                        .cmp(&shared_dir_bonus(self.current_path, a))
                })
                .then_with(|| a.cmp(b))
        });
        candidate_files.dedup();
        candidate_files.truncate(MAX_WORKSPACE_CANDIDATE_FILES);

        for file in candidate_files {
            if file == self.current_path {
                continue;
            }
            let Some(lines) = self.read_file_lines(&file) else {
                continue;
            };
            let cleaned = sanitize_lines(self.lang, &lines);
            let defs = scan_definitions(self.lang, &lines, &cleaned);
            for def in &defs {
                if def.name != name {
                    continue;
                }
                let mut score = 420;
                if let Some(recv) = receiver
                    && def.container.as_deref() == Some(recv)
                {
                    score += 360;
                }
                if def.is_exported {
                    score += 60;
                }
                if file
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s == name)
                {
                    score += 120;
                }
                push(file.clone(), def, score, false);
            }
        }
    }
}

fn resolve_js_file_candidates(base: &Path) -> Option<PathBuf> {
    if base.is_file() {
        return Some(base.to_path_buf());
    }
    // TypeScript ESM imports often write `./foo.js` while the source file is `./foo.ts`.
    if let Some(ext) = base.extension().and_then(|e| e.to_str()) {
        let replacements: &[&str] = match ext {
            "js" => &["ts", "tsx", "jsx"],
            "mjs" => &["mts"],
            "cjs" => &["cts"],
            "jsx" => &["tsx"],
            _ => &[],
        };
        for rep in replacements {
            let alt = base.with_extension(rep);
            if alt.is_file() {
                return Some(alt);
            }
        }
    }
    let raw = base.as_os_str();
    for ext in JS_EXTENSIONS {
        let mut with_ext = raw.to_os_string();
        with_ext.push(".");
        with_ext.push(ext);
        let p = PathBuf::from(with_ext);
        if p.is_file() {
            return Some(p);
        }
    }
    if base.is_dir() {
        for ext in JS_EXTENSIONS {
            let idx = base.join(format!("index.{ext}"));
            if idx.is_file() {
                return Some(idx);
            }
        }
    }
    None
}

fn resolve_python_file_candidates(base: &Path) -> Option<PathBuf> {
    for ext in ["py", "pyi"] {
        let mut with_ext = base.as_os_str().to_os_string();
        with_ext.push(".");
        with_ext.push(ext);
        let p = PathBuf::from(with_ext);
        if p.is_file() {
            return Some(p);
        }
    }
    for init in ["__init__.py", "__init__.pyi"] {
        let p = base.join(init);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn normalize_key_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| normalize_path(path))
}

fn shared_dir_bonus(a: &Path, b: &Path) -> i32 {
    let Some(pa) = a.parent() else {
        return 0;
    };
    let Some(pb) = b.parent() else {
        return 0;
    };
    if pa == pb {
        return 140;
    }
    let common = pa
        .components()
        .zip(pb.components())
        .take_while(|(ca, cb)| ca == cb)
        .count();
    (common as i32 * 18).min(110)
}

fn is_test_path(path: &Path) -> bool {
    let text = path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    text.contains("/test/")
        || text.contains("/tests/")
        || text.contains("/__tests__/")
        || name.ends_with("test.java")
        || name.ends_with("tests.java")
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.starts_with("test_")
        || name.ends_with("_test.py")
}

fn starts_uppercase(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

#[allow(clippy::too_many_arguments)]
fn usage_kind_bonus(
    kind: DefinitionKind,
    name: &str,
    has_receiver: bool,
    is_call: bool,
    is_type_hint: bool,
    is_new: bool,
    is_annotation: bool,
) -> i32 {
    if is_annotation {
        return match kind {
            DefinitionKind::Interface | DefinitionKind::Class => 180,
            DefinitionKind::Function | DefinitionKind::Method => 140,
            _ => 0,
        };
    }
    if is_new || is_type_hint {
        return if kind.is_type() {
            200
        } else if kind.is_callable() {
            40
        } else {
            -40
        };
    }
    if is_call {
        return match kind {
            DefinitionKind::Method if has_receiver => 210,
            DefinitionKind::Function if !has_receiver => 200,
            DefinitionKind::Method | DefinitionKind::Function => 160,
            DefinitionKind::Class if starts_uppercase(name) => 170,
            DefinitionKind::Class => 90,
            DefinitionKind::Variable | DefinitionKind::Field => 20,
            _ => 0,
        };
    }
    if starts_uppercase(name) && kind.is_type() {
        return 140;
    }
    if has_receiver {
        return match kind {
            DefinitionKind::Method | DefinitionKind::Field => 120,
            DefinitionKind::Function => 70,
            _ => 20,
        };
    }
    0
}

// ---------------------------------------------------------------------------
// Fast workspace file pre-filtering (`rg` -> `git grep` -> workspace scan)
// ---------------------------------------------------------------------------

fn find_files_containing_identifier(
    root: &Path,
    lang: Language,
    ident: &str,
    workspace_files: &[String],
) -> Vec<PathBuf> {
    // For small workspaces, scanning the indexed files in-process avoids subprocess
    // spawn overhead and is faster than invoking `rg` or `git grep`.
    if !workspace_files.is_empty() {
        let lang_count = workspace_files
            .iter()
            .filter(|rel| lang.matches_path(Path::new(rel)))
            .count();
        if lang_count <= 32 {
            return fallback_files_with_word(root, lang, ident, workspace_files);
        }
    }
    if let Some(files) = rg_files_with_word(root, lang, ident) {
        return files;
    }
    if let Some(files) = git_grep_files_with_word(root, lang, ident) {
        return files;
    }
    fallback_files_with_word(root, lang, ident, workspace_files)
}

fn rg_files_with_word(root: &Path, lang: Language, ident: &str) -> Option<Vec<PathBuf>> {
    let mut cmd = process::command("rg");
    cmd.current_dir(root).args([
        "--files-with-matches",
        "--fixed-strings",
        "--word-regexp",
        "--max-filesize",
        "512K",
    ]);
    for glob in lang.rg_globs() {
        cmd.arg("--glob").arg(glob);
    }
    cmd.arg("--").arg(ident).arg(".");
    let output = cmd.output().ok()?;
    if !output.status.success() && output.status.code() != Some(1) {
        return None;
    }
    let files = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            let rel = l
                .trim_start_matches("./")
                .trim_start_matches(".\\")
                .replace('\\', "/");
            root.join(rel)
        })
        .collect();
    Some(files)
}

fn git_grep_files_with_word(root: &Path, lang: Language, ident: &str) -> Option<Vec<PathBuf>> {
    let mut cmd = process::git_command();
    cmd.arg("-C")
        .arg(root)
        .args(["grep", "-l", "-I", "-F", "-w", "-e", ident, "--"]);
    for glob in lang.rg_globs() {
        cmd.arg(glob);
    }
    let output = cmd.output().ok()?;
    if !output.status.success() && output.status.code() != Some(1) {
        return None;
    }
    let files = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|rel| root.join(rel))
        .collect();
    Some(files)
}

fn fallback_files_with_word(
    root: &Path,
    lang: Language,
    ident: &str,
    workspace_files: &[String],
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for rel in workspace_files {
        let full = root.join(rel);
        if !lang.matches_path(&full) {
            continue;
        }
        let Ok(meta) = fs::metadata(&full) else {
            continue;
        };
        if meta.len() > MAX_SCAN_FILE_BYTES {
            continue;
        }
        let Ok(text) = fs::read_to_string(&full) else {
            continue;
        };
        if contains_word(&text, ident, lang) {
            out.push(full);
            if out.len() >= MAX_WORKSPACE_CANDIDATE_FILES {
                break;
            }
        }
    }
    out
}

fn contains_word(haystack: &str, needle: &str, lang: Language) -> bool {
    let mut offset = 0usize;
    while let Some(pos) = haystack[offset..].find(needle) {
        let start = offset + pos;
        let end = start + needle.len();
        let left_ok = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_ident_char(lang, c));
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !is_ident_char(lang, c));
        if left_ok && right_ok {
            return true;
        }
        offset = end;
    }
    false
}

// ---------------------------------------------------------------------------
// Byte-preserving comment & string sanitizer
// ---------------------------------------------------------------------------

/// Replace comment and string literal contents with ASCII spaces while keeping
/// exact byte offsets identical to the original source lines.
pub(crate) fn sanitize_lines(lang: Language, lines: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut in_block_comment = false;
    let mut py_triple_quote: Option<u8> = None;
    let mut java_text_block = false;
    let mut js_template_depth = 0usize;
    let mut js_template_expr_braces: Vec<usize> = Vec::new();
    let mut js_brace_depth = 0usize;

    for line in lines {
        let bytes = line.as_bytes();
        let mut buf = vec![b' '; bytes.len()];
        let mut i = 0usize;

        match lang {
            Language::Java
            | Language::Rust
            | Language::Go
            | Language::CCpp
            | Language::CSharp
            | Language::Kotlin
            | Language::Php => {
                while i < bytes.len() {
                    if in_block_comment {
                        if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                            in_block_comment = false;
                            i += 2;
                        } else {
                            i += 1;
                        }
                    } else if java_text_block {
                        if i + 2 < bytes.len()
                            && bytes[i] == b'"'
                            && bytes[i + 1] == b'"'
                            && bytes[i + 2] == b'"'
                        {
                            java_text_block = false;
                            i += 3;
                        } else if bytes[i] == b'\\' && i + 1 < bytes.len() {
                            i += 2;
                        } else {
                            i += 1;
                        }
                    } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                        break;
                    } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        in_block_comment = true;
                        i += 2;
                    } else if i + 2 < bytes.len()
                        && bytes[i] == b'"'
                        && bytes[i + 1] == b'"'
                        && bytes[i + 2] == b'"'
                    {
                        java_text_block = true;
                        i += 3;
                    } else if bytes[i] == b'"' || bytes[i] == b'\'' {
                        let quote = bytes[i];
                        i += 1;
                        while i < bytes.len() {
                            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                                i += 2;
                            } else if bytes[i] == quote {
                                i += 1;
                                break;
                            } else {
                                i += 1;
                            }
                        }
                    } else {
                        buf[i] = bytes[i];
                        i += 1;
                    }
                }
            }
            Language::JavaScript => {
                while i < bytes.len() {
                    if in_block_comment {
                        if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                            in_block_comment = false;
                            i += 2;
                        } else {
                            i += 1;
                        }
                    } else if js_template_depth > 0 {
                        if bytes[i] == b'\\' && i + 1 < bytes.len() {
                            i += 2;
                        } else if bytes[i] == b'`' {
                            js_template_depth -= 1;
                            i += 1;
                        } else if i + 1 < bytes.len() && bytes[i] == b'$' && bytes[i + 1] == b'{' {
                            js_template_expr_braces.push(js_brace_depth);
                            js_brace_depth += 1;
                            js_template_depth -= 1;
                            buf[i] = b'$';
                            buf[i + 1] = b'{';
                            i += 2;
                        } else {
                            i += 1;
                        }
                    } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                        break;
                    } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        in_block_comment = true;
                        i += 2;
                    } else if bytes[i] == b'`' {
                        js_template_depth += 1;
                        i += 1;
                    } else if bytes[i] == b'"' || bytes[i] == b'\'' {
                        let quote = bytes[i];
                        i += 1;
                        while i < bytes.len() {
                            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                                i += 2;
                            } else if bytes[i] == quote {
                                i += 1;
                                break;
                            } else {
                                i += 1;
                            }
                        }
                    } else {
                        if bytes[i] == b'{' {
                            js_brace_depth += 1;
                        } else if bytes[i] == b'}' && js_brace_depth > 0 {
                            js_brace_depth -= 1;
                            if js_template_expr_braces.last().copied() == Some(js_brace_depth) {
                                js_template_expr_braces.pop();
                                js_template_depth += 1;
                            }
                        }
                        buf[i] = bytes[i];
                        i += 1;
                    }
                }
            }
            Language::Python | Language::Ruby => {
                while i < bytes.len() {
                    if let Some(q) = py_triple_quote {
                        if i + 2 < bytes.len()
                            && bytes[i] == q
                            && bytes[i + 1] == q
                            && bytes[i + 2] == q
                        {
                            py_triple_quote = None;
                            i += 3;
                        } else if bytes[i] == b'\\' && i + 1 < bytes.len() {
                            i += 2;
                        } else {
                            i += 1;
                        }
                    } else if bytes[i] == b'#' {
                        break;
                    } else if (bytes[i] == b'"' || bytes[i] == b'\'')
                        && i + 2 < bytes.len()
                        && bytes[i + 1] == bytes[i]
                        && bytes[i + 2] == bytes[i]
                    {
                        py_triple_quote = Some(bytes[i]);
                        i += 3;
                    } else if bytes[i] == b'"' || bytes[i] == b'\'' {
                        let quote = bytes[i];
                        i += 1;
                        while i < bytes.len() {
                            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                                i += 2;
                            } else if bytes[i] == quote {
                                i += 1;
                                break;
                            } else {
                                i += 1;
                            }
                        }
                    } else {
                        buf[i] = bytes[i];
                        i += 1;
                    }
                }
            }
        }

        // `buf` preserves valid UTF-8 because only full string/comment ranges
        // (delimited by ASCII markers) are replaced with ASCII spaces.
        out.push(String::from_utf8(buf).unwrap_or_else(|_| " ".repeat(bytes.len())));
    }

    out
}

// ---------------------------------------------------------------------------
// Cursor token & call-site context extraction
// ---------------------------------------------------------------------------

fn is_ident_char(lang: Language, ch: char) -> bool {
    match lang {
        Language::Java | Language::JavaScript | Language::Php => {
            ch.is_alphanumeric() || ch == '_' || ch == '$'
        }
        Language::Python
        | Language::Rust
        | Language::Go
        | Language::CCpp
        | Language::CSharp
        | Language::Kotlin
        | Language::Ruby => ch.is_alphanumeric() || ch == '_',
    }
}

fn is_ident_start(lang: Language, ch: char) -> bool {
    is_ident_char(lang, ch) && !ch.is_ascii_digit()
}

fn is_keyword(lang: Language, word: &str) -> bool {
    match lang {
        Language::Java => matches!(
            word,
            "abstract"
                | "assert"
                | "boolean"
                | "break"
                | "byte"
                | "case"
                | "catch"
                | "char"
                | "class"
                | "const"
                | "continue"
                | "default"
                | "do"
                | "double"
                | "else"
                | "enum"
                | "extends"
                | "false"
                | "final"
                | "finally"
                | "float"
                | "for"
                | "goto"
                | "if"
                | "implements"
                | "import"
                | "instanceof"
                | "int"
                | "interface"
                | "long"
                | "native"
                | "new"
                | "null"
                | "package"
                | "permits"
                | "private"
                | "protected"
                | "public"
                | "record"
                | "return"
                | "sealed"
                | "short"
                | "static"
                | "strictfp"
                | "super"
                | "switch"
                | "synchronized"
                | "this"
                | "throw"
                | "throws"
                | "transient"
                | "true"
                | "try"
                | "var"
                | "void"
                | "volatile"
                | "while"
                | "yield"
        ),
        Language::JavaScript => matches!(
            word,
            "abstract"
                | "any"
                | "as"
                | "async"
                | "await"
                | "bigint"
                | "boolean"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "declare"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "get"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "infer"
                | "instanceof"
                | "interface"
                | "is"
                | "keyof"
                | "let"
                | "never"
                | "new"
                | "null"
                | "number"
                | "object"
                | "of"
                | "override"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "return"
                | "satisfies"
                | "set"
                | "static"
                | "string"
                | "super"
                | "switch"
                | "symbol"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "type"
                | "typeof"
                | "undefined"
                | "unique"
                | "unknown"
                | "var"
                | "void"
                | "while"
                | "with"
                | "yield"
        ),
        Language::Python => matches!(
            word,
            "False"
                | "None"
                | "True"
                | "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "case"
                | "class"
                | "cls"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "match"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "self"
                | "try"
                | "while"
                | "with"
                | "yield"
        ),
        Language::Rust => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "self"
                | "Self"
                | "static"
                | "struct"
                | "super"
                | "trait"
                | "true"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
        ),
        Language::Go => matches!(
            word,
            "break"
                | "case"
                | "chan"
                | "const"
                | "continue"
                | "default"
                | "defer"
                | "else"
                | "fallthrough"
                | "false"
                | "for"
                | "func"
                | "go"
                | "goto"
                | "if"
                | "import"
                | "interface"
                | "map"
                | "nil"
                | "package"
                | "range"
                | "return"
                | "select"
                | "struct"
                | "switch"
                | "true"
                | "type"
                | "var"
        ),
        Language::CCpp => matches!(
            word,
            "auto"
                | "bool"
                | "break"
                | "case"
                | "catch"
                | "char"
                | "class"
                | "const"
                | "constexpr"
                | "continue"
                | "default"
                | "delete"
                | "do"
                | "double"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "float"
                | "for"
                | "goto"
                | "if"
                | "inline"
                | "int"
                | "long"
                | "namespace"
                | "new"
                | "nullptr"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "short"
                | "signed"
                | "sizeof"
                | "static"
                | "struct"
                | "switch"
                | "template"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typedef"
                | "typename"
                | "unsigned"
                | "using"
                | "virtual"
                | "void"
                | "while"
        ),
        Language::CSharp => matches!(
            word,
            "abstract"
                | "as"
                | "async"
                | "await"
                | "base"
                | "bool"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "default"
                | "do"
                | "else"
                | "enum"
                | "false"
                | "finally"
                | "for"
                | "foreach"
                | "if"
                | "in"
                | "int"
                | "interface"
                | "internal"
                | "is"
                | "namespace"
                | "new"
                | "null"
                | "override"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "record"
                | "return"
                | "sealed"
                | "static"
                | "string"
                | "struct"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "using"
                | "var"
                | "virtual"
                | "void"
                | "while"
        ),
        Language::Kotlin => matches!(
            word,
            "as" | "break"
                | "class"
                | "continue"
                | "data"
                | "do"
                | "else"
                | "enum"
                | "false"
                | "for"
                | "fun"
                | "if"
                | "import"
                | "in"
                | "interface"
                | "is"
                | "null"
                | "object"
                | "override"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "sealed"
                | "super"
                | "suspend"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typealias"
                | "val"
                | "var"
                | "when"
                | "while"
        ),
        Language::Ruby => matches!(
            word,
            "alias"
                | "and"
                | "begin"
                | "break"
                | "case"
                | "class"
                | "def"
                | "do"
                | "else"
                | "elsif"
                | "end"
                | "ensure"
                | "false"
                | "for"
                | "if"
                | "in"
                | "module"
                | "next"
                | "nil"
                | "not"
                | "or"
                | "redo"
                | "rescue"
                | "retry"
                | "return"
                | "self"
                | "super"
                | "then"
                | "true"
                | "undef"
                | "unless"
                | "until"
                | "when"
                | "while"
                | "yield"
        ),
        Language::Php => matches!(
            word,
            "abstract"
                | "and"
                | "array"
                | "as"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "default"
                | "do"
                | "echo"
                | "else"
                | "elseif"
                | "enum"
                | "extends"
                | "false"
                | "final"
                | "finally"
                | "fn"
                | "for"
                | "foreach"
                | "function"
                | "if"
                | "implements"
                | "include"
                | "interface"
                | "match"
                | "namespace"
                | "new"
                | "null"
                | "or"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "require"
                | "return"
                | "static"
                | "switch"
                | "throw"
                | "trait"
                | "true"
                | "try"
                | "use"
                | "while"
                | "yield"
        ),
    }
}

fn extract_target_at(
    lang: Language,
    lines: &[String],
    row: usize,
    col: usize,
    allow_trailing_cursor: bool,
) -> Option<SymbolTarget> {
    let line = lines.get(row)?;
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    if chars.is_empty() {
        return None;
    }

    // Check JS/TS quoted import/require module string first (`import ... from './foo'`).
    if lang == Language::JavaScript
        && let Some(mod_target) = extract_js_import_string_at(line, &chars, col)
    {
        return Some(mod_target);
    }

    // Fast path: check if `(row, col)` (or `col - 1` for F12) is on an identifier char.
    let target_idx = if col < chars.len() && is_ident_char(lang, chars[col].1) {
        col
    } else if allow_trailing_cursor
        && col > 0
        && col <= chars.len()
        && is_ident_char(lang, chars[col - 1].1)
    {
        col - 1
    } else {
        return None;
    };

    // Expand to full identifier bounds.
    let mut start_idx = target_idx;
    while start_idx > 0 && is_ident_char(lang, chars[start_idx - 1].1) {
        start_idx -= 1;
    }
    let mut end_idx = target_idx + 1;
    while end_idx < chars.len() && is_ident_char(lang, chars[end_idx].1) {
        end_idx += 1;
    }

    let byte_start = chars[start_idx].0;
    let byte_end = if end_idx < chars.len() {
        chars[end_idx].0
    } else {
        line.len()
    };
    let name = &line[byte_start..byte_end];
    if name.is_empty() || !name.chars().next().is_some_and(|c| is_ident_start(lang, c)) {
        return None;
    }
    if is_keyword(lang, name) {
        return None;
    }

    // Verify this identifier is real code (not inside a comment or string literal).
    let cleaned_prefix = sanitize_lines(lang, &lines[..=row]);
    let cleaned_line = cleaned_prefix.last()?;
    if cleaned_line.get(byte_start..byte_end) != Some(name) {
        return None;
    }

    let before = cleaned_line[..byte_start].trim_end();
    let after = cleaned_line[byte_end..].trim_start();

    let (receiver, receiver_chain) = extract_receiver(lang, before);
    let is_annotation = before.ends_with('@');
    let is_new = ends_with_word(lang, before, "new");
    let is_type_hint = is_new
        || is_annotation
        || ends_with_word(lang, before, "extends")
        || ends_with_word(lang, before, "implements")
        || ends_with_word(lang, before, "instanceof")
        || ends_with_word(lang, before, "throws")
        || before.ends_with("->")
        || (lang == Language::Java && before.ends_with('<'));

    let is_call = if after.starts_with('(') {
        true
    } else if matches!(lang, Language::Java | Language::JavaScript) && after.starts_with('<') {
        skip_angle_generics(after).is_some_and(|rest| rest.trim_start().starts_with('('))
    } else {
        false
    };

    Some(SymbolTarget::Identifier {
        name: name.to_owned(),
        col_start: start_idx,
        col_end: end_idx,
        receiver,
        receiver_chain,
        is_call,
        is_type_hint,
        is_new,
        is_annotation,
    })
}

fn extract_js_import_string_at(
    line: &str,
    chars: &[(usize, char)],
    col: usize,
) -> Option<SymbolTarget> {
    if !(line.contains("import") || line.contains("export") || line.contains("require")) {
        return None;
    }
    if col >= chars.len() {
        return None;
    }
    // Find enclosing single or double quote pair around `col`.
    let mut i = 0usize;
    while i < chars.len() {
        let q = chars[i].1;
        if q == '\'' || q == '"' {
            let start_char = i;
            let mut j = i + 1;
            while j < chars.len() {
                if chars[j].1 == '\\' {
                    j += 2;
                    continue;
                }
                if chars[j].1 == q {
                    if col > start_char && col < j {
                        let before = line[..chars[start_char].0].trim_end();
                        if before.ends_with("from")
                            || before.ends_with("import")
                            || before.ends_with("require(")
                            || before.ends_with("import(")
                        {
                            let s_byte = chars[start_char + 1].0;
                            let e_byte = chars[j].0;
                            let spec = &line[s_byte..e_byte];
                            if !spec.is_empty() {
                                return Some(SymbolTarget::JsModulePath {
                                    specifier: spec.to_owned(),
                                    col_start: start_char + 1,
                                    col_end: j,
                                });
                            }
                        }
                    }
                    i = j;
                    break;
                }
                j += 1;
            }
        }
        i += 1;
    }
    None
}

fn extract_receiver(lang: Language, before: &str) -> (Option<String>, Option<String>) {
    let prefix = if let Some(p) = before.strip_suffix("?.") {
        p.trim_end()
    } else if lang == Language::Java && before.ends_with("::") {
        before[..before.len() - 2].trim_end()
    } else if let Some(p) = before.strip_suffix('.') {
        // Avoid `...spread` operator.
        if p.ends_with('.') {
            return (None, None);
        }
        p.trim_end()
    } else {
        return (None, None);
    };

    // Python `super().method()` -> strip `()` so receiver becomes `"super"`.
    let prefix = prefix
        .strip_suffix("()")
        .map(str::trim_end)
        .unwrap_or(prefix);

    let Some(last) = trailing_ident(lang, prefix) else {
        return (None, None);
    };
    // Walk dotted chain backwards (e.g. `this.repo` or `pkg.sub`).
    let mut chain_start = prefix.len() - last.len();
    let bytes = prefix.as_bytes();
    while chain_start > 0 {
        let mut cursor = chain_start;
        while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        if cursor > 0 && bytes[cursor - 1] == b'.' {
            cursor -= 1;
            if cursor > 0 && bytes[cursor - 1] == b'?' {
                cursor -= 1;
            }
            while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
                cursor -= 1;
            }
            if let Some(prev_ident) = trailing_ident(lang, &prefix[..cursor]) {
                chain_start = cursor - prev_ident.len();
                continue;
            }
        }
        break;
    }

    let raw_chain = prefix[chain_start..].replace(['?', ' '], "");
    let chain = (raw_chain != last).then_some(raw_chain);
    (Some(last.to_owned()), chain)
}

fn trailing_ident(lang: Language, text: &str) -> Option<&str> {
    let trimmed = text.trim_end();
    let start = trimmed
        .char_indices()
        .rev()
        .take_while(|&(_, ch)| is_ident_char(lang, ch))
        .last()
        .map(|(idx, _)| idx)?;
    let ident = &trimmed[start..];
    ident
        .chars()
        .next()
        .is_some_and(|c| is_ident_start(lang, c))
        .then_some(ident)
}

fn ends_with_word(lang: Language, text: &str, word: &str) -> bool {
    let Some(rest) = text.strip_suffix(word) else {
        return false;
    };
    rest.chars()
        .next_back()
        .is_none_or(|ch| !is_ident_char(lang, ch))
}

fn skip_angle_generics(s: &str) -> Option<&str> {
    if !s.starts_with('<') {
        return None;
    }
    let mut depth = 0i32;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[idx + 1..]);
                }
            }
            ';' | '{' | '}' => return None,
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Per-language definition scanners
// ---------------------------------------------------------------------------

pub(crate) fn scan_definitions_for_outline(
    lang: Language,
    raw_lines: &[String],
    cleaned: &[String],
) -> Vec<ScannedDef> {
    scan_definitions(lang, raw_lines, cleaned)
}

fn scan_definitions(lang: Language, raw_lines: &[String], cleaned: &[String]) -> Vec<ScannedDef> {
    match lang {
        Language::Java => scan_java_definitions(raw_lines, cleaned),
        Language::JavaScript => scan_js_definitions(raw_lines, cleaned),
        Language::Python => scan_python_definitions(raw_lines, cleaned),
        Language::Rust => crate::ide::symbols_extra::scan_rust_definitions(raw_lines, cleaned),
        Language::Go => crate::ide::symbols_extra::scan_go_definitions(raw_lines, cleaned),
        Language::CCpp => crate::ide::symbols_extra::scan_ccpp_definitions(raw_lines, cleaned),
        Language::CSharp => crate::ide::symbols_extra::scan_csharp_definitions(raw_lines, cleaned),
        Language::Kotlin => crate::ide::symbols_extra::scan_kotlin_definitions(raw_lines, cleaned),
        Language::Ruby => crate::ide::symbols_extra::scan_ruby_definitions(raw_lines, cleaned),
        Language::Php => crate::ide::symbols_extra::scan_php_definitions(raw_lines, cleaned),
    }
}

fn scan_java_definitions(raw_lines: &[String], cleaned: &[String]) -> Vec<ScannedDef> {
    let mut defs = Vec::new();
    let mut brace_depth = 0usize;
    // Stack of (body_depth, class_name, is_enum, enum_seen_semicolon).
    let mut type_stack: Vec<(usize, String, bool, bool)> = Vec::new();
    let mut pending_type: Option<(String, bool)> = None;

    for (row, (raw, clean)) in raw_lines.iter().zip(cleaned.iter()).enumerate() {
        let trimmed = clean.trim();
        let container = type_stack.last().map(|(_, name, _, _)| name.clone());

        if !trimmed.is_empty() {
            // 1. Type declarations (`class`, `interface`, `@interface`, `enum`, `record`).
            if let Some((kind, name, byte_pos)) = parse_java_type_decl(clean) {
                let col = raw[..byte_pos].chars().count();
                defs.push(ScannedDef {
                    name: name.clone(),
                    row,
                    col,
                    kind,
                    container: container.clone(),
                    preview: raw.trim().chars().take(120).collect(),
                    is_exported: trimmed.contains("public ") || trimmed.contains("protected "),
                    is_default_export: false,
                });
                pending_type = Some((name, kind == DefinitionKind::Enum));
            } else if let Some(&(body_depth, ref class_name, is_enum, seen_semi)) =
                type_stack.last()
                && brace_depth == body_depth
            {
                // 2. Method declarations at class member brace depth.
                if let Some((name, byte_pos)) = parse_java_method_decl(clean, class_name) {
                    let col = raw[..byte_pos].chars().count();
                    defs.push(ScannedDef {
                        name,
                        row,
                        col,
                        kind: DefinitionKind::Method,
                        container: Some(class_name.clone()),
                        preview: raw.trim().chars().take(120).collect(),
                        is_exported: trimmed.contains("public ") || trimmed.contains("protected "),
                        is_default_export: false,
                    });
                } else if is_enum && !seen_semi {
                    // 3. Enum constants before `;`.
                    if let Some((name, byte_pos)) = parse_java_enum_constant(clean) {
                        let col = raw[..byte_pos].chars().count();
                        defs.push(ScannedDef {
                            name,
                            row,
                            col,
                            kind: DefinitionKind::Field,
                            container: Some(class_name.clone()),
                            preview: raw.trim().chars().take(120).collect(),
                            is_exported: true,
                            is_default_export: false,
                        });
                    }
                } else if let Some((name, byte_pos)) = parse_java_field_decl(clean) {
                    // 4. Class fields / constants.
                    let col = raw[..byte_pos].chars().count();
                    defs.push(ScannedDef {
                        name,
                        row,
                        col,
                        kind: DefinitionKind::Field,
                        container: Some(class_name.clone()),
                        preview: raw.trim().chars().take(120).collect(),
                        is_exported: trimmed.contains("public ") || trimmed.contains("protected "),
                        is_default_export: false,
                    });
                }
            }
        }

        // Update brace depth and type stack.
        for b in clean.bytes() {
            match b {
                b'{' => {
                    brace_depth += 1;
                    if let Some((name, is_enum)) = pending_type.take() {
                        type_stack.push((brace_depth, name, is_enum, false));
                    }
                }
                b'}' => {
                    while type_stack
                        .last()
                        .is_some_and(|(d, _, _, _)| *d == brace_depth)
                    {
                        type_stack.pop();
                    }
                    brace_depth = brace_depth.saturating_sub(1);
                }
                b';' => {
                    if let Some((body_d, _, true, seen_semi)) = type_stack.last_mut()
                        && brace_depth == *body_d
                    {
                        *seen_semi = true;
                    }
                }
                _ => {}
            }
        }
    }

    defs
}

fn parse_java_type_decl(clean: &str) -> Option<(DefinitionKind, String, usize)> {
    let tokens = tokenize_words(Language::Java, clean);
    let mut i = 0usize;
    while i < tokens.len() {
        let (word, _) = tokens[i];
        let kind = match word {
            "class" => Some(DefinitionKind::Class),
            "interface" => Some(DefinitionKind::Interface),
            "enum" => Some(DefinitionKind::Enum),
            "record" => Some(DefinitionKind::Record),
            _ => None,
        };
        if let Some(kind) = kind {
            // Skip `.class` literals (`Foo.class`).
            if tokens[i].1 > 0 && clean.as_bytes()[tokens[i].1 - 1] == b'.' {
                i += 1;
                continue;
            }
            if let Some(&(name, pos)) = tokens.get(i + 1)
                && !is_keyword(Language::Java, name)
            {
                return Some((kind, name.to_owned(), pos));
            }
        }
        i += 1;
    }
    None
}

fn strip_leading_java_annotations(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        let Some(after_at) = trimmed.strip_prefix('@') else {
            return trimmed;
        };
        // Keep `@interface` intact because it declares an annotation type.
        if after_at.starts_with("interface ") || after_at.starts_with("interface\t") {
            return trimmed;
        }
        let Some(ident) = leading_ident(Language::Java, after_at) else {
            return trimmed;
        };
        let mut rest = &after_at[ident.len()..];
        while let Some(after_dot) = rest.strip_prefix('.') {
            if let Some(seg) = leading_ident(Language::Java, after_dot) {
                rest = &after_dot[seg.len()..];
            } else {
                break;
            }
        }
        let rest_trimmed = rest.trim_start();
        if rest_trimmed.starts_with('(') {
            if let Some(close_rel) = find_matching_paren(rest_trimmed) {
                s = &rest_trimmed[close_rel + 1..];
                continue;
            }
            return "";
        }
        s = rest;
    }
}

fn parse_java_method_decl(clean: &str, enclosing_class: &str) -> Option<(String, usize)> {
    let stripped = strip_leading_java_annotations(clean);
    if stripped.is_empty() || stripped.starts_with("import ") || stripped.starts_with("package ") {
        return None;
    }
    let stripped_offset = offset_within(clean, stripped);
    let paren = stripped.find('(')?;
    let before = stripped[..paren].trim_end();
    if before.is_empty() || before.contains('=') || before.contains(';') {
        return None;
    }
    let name = trailing_ident(Language::Java, before)?;
    let name_pos = stripped_offset + before.len() - name.len();
    if is_keyword(Language::Java, name) {
        return None;
    }
    // Skip constructors whose name equals the enclosing class so `new Foo()` jumps
    // directly to `class Foo` without creating a duplicate picker choice.
    if name == enclosing_class {
        return None;
    }
    let before_name = before[..before.len() - name.len()].trim_end();
    if before_name.is_empty() || before_name.ends_with('.') || before_name.ends_with("->") {
        return None;
    }
    // Strip leading modifiers and `<T>` method generics; there must remain a return type token.
    let mut rest = before_name;
    loop {
        let trimmed_rest = rest.trim_start();
        if let Some(after_gen) = skip_angle_generics(trimmed_rest) {
            rest = after_gen;
            continue;
        }
        if let Some(first_word) = leading_ident(Language::Java, trimmed_rest)
            && matches!(
                first_word,
                "public"
                    | "protected"
                    | "private"
                    | "static"
                    | "final"
                    | "abstract"
                    | "synchronized"
                    | "native"
                    | "default"
                    | "strictfp"
            )
        {
            rest = &trimmed_rest[first_word.len()..];
            continue;
        }
        break;
    }
    let return_type = rest.trim();
    if return_type.is_empty() {
        return None;
    }
    if let Some(first) = leading_ident(Language::Java, return_type)
        && matches!(
            first,
            "return" | "throw" | "new" | "case" | "else" | "do" | "assert" | "yield"
        )
    {
        return None;
    }
    // If the closing `)` is on this same line, verify what follows looks like a method header.
    if let Some(close_rel) = find_matching_paren(&stripped[paren..]) {
        let after_paren = stripped[paren + close_rel + 1..].trim_start();
        if !after_paren.is_empty()
            && !after_paren.starts_with('{')
            && !after_paren.starts_with(';')
            && !after_paren.starts_with("throws")
            && !after_paren.starts_with("default")
        {
            return None;
        }
    }
    Some((name.to_owned(), name_pos))
}

fn parse_java_enum_constant(clean: &str) -> Option<(String, usize)> {
    let trimmed = clean.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('@') || trimmed.starts_with('}') {
        return None;
    }
    let leading_spaces = clean.len() - trimmed.len();
    let ident = leading_ident(Language::Java, trimmed)?;
    if is_keyword(Language::Java, ident) {
        return None;
    }
    let after = trimmed[ident.len()..].trim_start();
    if after.is_empty()
        || after.starts_with(',')
        || after.starts_with(';')
        || after.starts_with('(')
        || after.starts_with('{')
    {
        return Some((ident.to_owned(), leading_spaces));
    }
    None
}

fn parse_java_field_decl(clean: &str) -> Option<(String, usize)> {
    let stripped = strip_leading_java_annotations(clean);
    if stripped.is_empty()
        || stripped.starts_with("import ")
        || stripped.starts_with("package ")
        || stripped.ends_with('{')
    {
        return None;
    }
    let stripped_offset = offset_within(clean, stripped);
    let end = stripped.find('=').or_else(|| stripped.find(';'))?;
    let lhs = stripped[..end].trim_end();
    if lhs.contains('(') {
        return None;
    }
    let name = trailing_ident(Language::Java, lhs)?;
    if is_keyword(Language::Java, name) {
        return None;
    }
    let name_pos = stripped_offset + lhs.len() - name.len();
    let before_name = lhs[..lhs.len() - name.len()].trim_end();
    if before_name.is_empty() || before_name.ends_with('.') {
        return None;
    }
    Some((name.to_owned(), name_pos))
}

fn scan_js_definitions(raw_lines: &[String], cleaned: &[String]) -> Vec<ScannedDef> {
    let mut defs = Vec::new();
    let mut brace_depth = 0usize;
    // Stack of (body_depth, container_name, is_class).
    let mut container_stack: Vec<(usize, String, bool)> = Vec::new();
    let mut pending_container: Option<(String, bool)> = None;

    for (row, (raw, clean)) in raw_lines.iter().zip(cleaned.iter()).enumerate() {
        let trimmed = clean.trim();
        let is_exported = trimmed.starts_with("export ");
        let is_default = trimmed.starts_with("export default ");

        if !trimmed.is_empty() && !trimmed.starts_with("import ") {
            let enclosing_class = container_stack
                .iter()
                .rev()
                .find(|(_, _, is_cls)| *is_cls)
                .map(|(d, name, _)| (*d, name.clone()));
            let enclosing_any = container_stack
                .last()
                .map(|(d, name, is_cls)| (*d, name.clone(), *is_cls));

            // 1. Class / Interface / Enum / TypeAlias
            if let Some((kind, name, pos)) = parse_js_type_decl(clean) {
                let col = raw[..pos].chars().count();
                defs.push(ScannedDef {
                    name: name.clone(),
                    row,
                    col,
                    kind,
                    container: enclosing_class.as_ref().map(|(_, n)| n.clone()),
                    preview: raw.trim().chars().take(120).collect(),
                    is_exported,
                    is_default_export: is_default,
                });
                if matches!(
                    kind,
                    DefinitionKind::Class | DefinitionKind::Interface | DefinitionKind::Enum
                ) {
                    pending_container = Some((name, true));
                }
            }
            // 2. Function declaration: `[export] [default] [async] function [*] foo(`
            else if let Some((name, pos)) = parse_js_function_decl(clean) {
                let col = raw[..pos].chars().count();
                defs.push(ScannedDef {
                    name,
                    row,
                    col,
                    kind: DefinitionKind::Function,
                    container: enclosing_class.as_ref().map(|(_, n)| n.clone()),
                    preview: raw.trim().chars().take(120).collect(),
                    is_exported,
                    is_default_export: is_default,
                });
            }
            // 3. `const/let/var foo = ...` or `exports.foo = ...`
            else if let Some((kind, name, pos, opens_object)) = parse_js_var_decl(clean) {
                let col = raw[..pos].chars().count();
                let top_level = brace_depth == 0;
                if top_level
                    || is_exported
                    || kind == DefinitionKind::Function
                    || kind == DefinitionKind::Class
                {
                    defs.push(ScannedDef {
                        name: name.clone(),
                        row,
                        col,
                        kind,
                        container: None,
                        preview: raw.trim().chars().take(120).collect(),
                        is_exported,
                        is_default_export: is_default,
                    });
                }
                if opens_object {
                    pending_container = Some((name, false));
                }
            }
            // 4. Class member methods / properties
            else if let Some((body_depth, class_name)) = &enclosing_class
                && brace_depth == *body_depth
            {
                if let Some((kind, name, pos)) = parse_js_class_member(clean) {
                    let col = raw[..pos].chars().count();
                    defs.push(ScannedDef {
                        name,
                        row,
                        col,
                        kind,
                        container: Some(class_name.clone()),
                        preview: raw.trim().chars().take(120).collect(),
                        is_exported: true,
                        is_default_export: false,
                    });
                }
            }
            // 5. Object literal methods (`const api = { fetchUser() {}, login: () => {} }`)
            else if let Some((body_depth, obj_name, false)) = &enclosing_any
                && brace_depth == *body_depth
                && let Some((kind, name, pos)) = parse_js_object_member(clean)
            {
                let col = raw[..pos].chars().count();
                defs.push(ScannedDef {
                    name,
                    row,
                    col,
                    kind,
                    container: Some(obj_name.clone()),
                    preview: raw.trim().chars().take(120).collect(),
                    is_exported: true,
                    is_default_export: false,
                });
            }
        }

        for b in clean.bytes() {
            match b {
                b'{' => {
                    brace_depth += 1;
                    if let Some((name, is_cls)) = pending_container.take() {
                        container_stack.push((brace_depth, name, is_cls));
                    }
                }
                b'}' => {
                    while container_stack
                        .last()
                        .is_some_and(|(d, _, _)| *d == brace_depth)
                    {
                        container_stack.pop();
                    }
                    brace_depth = brace_depth.saturating_sub(1);
                }
                _ => {}
            }
        }
    }

    defs
}

fn parse_js_type_decl(clean: &str) -> Option<(DefinitionKind, String, usize)> {
    let mut rest = clean.trim_start();
    for prefix in ["export ", "default ", "declare ", "abstract ", "const "] {
        if let Some(after) = rest.strip_prefix(prefix) {
            if prefix == "const " && !after.trim_start().starts_with("enum ") {
                continue;
            }
            rest = after.trim_start();
        }
    }
    let (kind, kw_len) = if rest.starts_with("class ") {
        (DefinitionKind::Class, 6)
    } else if rest.starts_with("interface ") {
        (DefinitionKind::Interface, 10)
    } else if rest.starts_with("enum ") {
        (DefinitionKind::Enum, 5)
    } else if rest.starts_with("type ") && rest.contains('=') {
        (DefinitionKind::TypeAlias, 5)
    } else {
        return None;
    };
    let after_kw = rest[kw_len..].trim_start();
    let name = leading_ident(Language::JavaScript, after_kw)?;
    if is_keyword(Language::JavaScript, name) {
        return None;
    }
    let pos = offset_within(clean, after_kw);
    Some((kind, name.to_owned(), pos))
}

fn parse_js_function_decl(clean: &str) -> Option<(String, usize)> {
    let mut rest = clean.trim_start();
    for prefix in ["export ", "default ", "declare ", "async "] {
        if let Some(after) = rest.strip_prefix(prefix) {
            rest = after.trim_start();
        }
    }
    let after_fn = rest.strip_prefix("function")?;
    let next_ch = after_fn.chars().next()?;
    if !next_ch.is_whitespace() && next_ch != '*' {
        return None;
    }
    let after_star = after_fn
        .trim_start()
        .strip_prefix('*')
        .unwrap_or(after_fn)
        .trim_start();
    let name = leading_ident(Language::JavaScript, after_star)?;
    if is_keyword(Language::JavaScript, name) {
        return None;
    }
    let pos = offset_within(clean, after_star);
    Some((name.to_owned(), pos))
}

fn parse_js_var_decl(clean: &str) -> Option<(DefinitionKind, String, usize, bool)> {
    let trimmed = clean.trim_start();
    // CommonJS: `exports.foo = ...` / `module.exports.foo = ...`
    for prefix in ["module.exports.", "exports."] {
        if let Some(after) = trimmed.strip_prefix(prefix)
            && let Some(name) = leading_ident(Language::JavaScript, after)
            && after[name.len()..].trim_start().starts_with('=')
        {
            let rhs = after[name.len()..]
                .split_once('=')
                .map_or("", |(_, r)| r)
                .trim();
            let kind = classify_js_rhs(rhs);
            let pos = offset_within(clean, after);
            let opens_obj = rhs.ends_with('{') && kind == DefinitionKind::Variable;
            return Some((kind, name.to_owned(), pos, opens_obj));
        }
    }

    let mut rest = trimmed;
    for prefix in ["export ", "declare "] {
        if let Some(after) = rest.strip_prefix(prefix) {
            rest = after.trim_start();
        }
    }
    let after_kw = rest
        .strip_prefix("const ")
        .or_else(|| rest.strip_prefix("let "))
        .or_else(|| rest.strip_prefix("var "))?
        .trim_start();
    let name = leading_ident(Language::JavaScript, after_kw)?;
    if is_keyword(Language::JavaScript, name) {
        return None;
    }
    let after_name = &after_kw[name.len()..];
    let eq_pos = after_name.find('=')?;
    // Ignore `==` or `=>` without assignment.
    if after_name[eq_pos..].starts_with("==") || after_name[eq_pos..].starts_with("=>") {
        return None;
    }
    let rhs = after_name[eq_pos + 1..].trim();
    let kind = classify_js_rhs(rhs);
    let opens_obj = rhs.starts_with('{') && kind == DefinitionKind::Variable;
    let pos = offset_within(clean, after_kw);
    Some((kind, name.to_owned(), pos, opens_obj))
}

fn classify_js_rhs(rhs: &str) -> DefinitionKind {
    if rhs.contains("=>")
        || rhs.starts_with("function")
        || rhs.starts_with("async function")
        || rhs.starts_with("async (")
        || rhs.starts_with("async(")
    {
        DefinitionKind::Function
    } else if rhs.starts_with("class ") || rhs.starts_with("class{") {
        DefinitionKind::Class
    } else {
        DefinitionKind::Variable
    }
}

fn parse_js_class_member(clean: &str) -> Option<(DefinitionKind, String, usize)> {
    let mut rest = clean.trim_start();
    if rest.is_empty() || rest.starts_with('@') || rest.starts_with('}') {
        return None;
    }
    loop {
        let mut advanced = false;
        for kw in [
            "public ",
            "private ",
            "protected ",
            "static ",
            "readonly ",
            "override ",
            "abstract ",
            "declare ",
            "async ",
            "get ",
            "set ",
        ] {
            if let Some(after) = rest.strip_prefix(kw) {
                rest = after.trim_start();
                advanced = true;
            }
        }
        if let Some(after) = rest.strip_prefix('*') {
            rest = after.trim_start();
            advanced = true;
        }
        if !advanced {
            break;
        }
    }
    let name = leading_ident(Language::JavaScript, rest)?;
    if is_keyword(Language::JavaScript, name) || name == "constructor" {
        return None;
    }
    let after_name = rest[name.len()..].trim_start();
    let pos = offset_within(clean, rest);
    // Method: `foo(...)` or `foo<T>(...)` or `foo?(...)`
    let after_opt = after_name
        .strip_prefix('?')
        .unwrap_or(after_name)
        .trim_start();
    let after_gen = skip_angle_generics(after_opt)
        .unwrap_or(after_opt)
        .trim_start();
    if after_gen.starts_with('(') {
        return Some((DefinitionKind::Method, name.to_owned(), pos));
    }
    // Property / arrow-function field: `foo = (...) => ...` or `foo: Type = ...`
    if after_opt.starts_with('=') || after_opt.starts_with(':') || after_opt.starts_with(';') {
        if after_opt.starts_with("==") {
            return None;
        }
        let kind = if after_opt.contains("=>") || after_opt.contains("function") {
            DefinitionKind::Method
        } else {
            DefinitionKind::Field
        };
        return Some((kind, name.to_owned(), pos));
    }
    None
}

fn parse_js_object_member(clean: &str) -> Option<(DefinitionKind, String, usize)> {
    let mut rest = clean.trim_start();
    if let Some(after) = rest.strip_prefix("async ") {
        rest = after.trim_start();
    }
    let name = leading_ident(Language::JavaScript, rest)?;
    if is_keyword(Language::JavaScript, name) {
        return None;
    }
    let after = rest[name.len()..].trim_start();
    let pos = offset_within(clean, rest);
    if after.starts_with('(') {
        return Some((DefinitionKind::Method, name.to_owned(), pos));
    }
    if let Some(rhs) = after.strip_prefix(':') {
        let rhs = rhs.trim();
        if rhs.contains("=>") || rhs.starts_with("function") || rhs.starts_with("async ") {
            return Some((DefinitionKind::Method, name.to_owned(), pos));
        }
    }
    None
}

fn scan_python_definitions(raw_lines: &[String], cleaned: &[String]) -> Vec<ScannedDef> {
    let mut defs = Vec::new();
    // Stack of (indent_spaces, class_name).
    let mut class_stack: Vec<(usize, String)> = Vec::new();

    for (row, (raw, clean)) in raw_lines.iter().zip(cleaned.iter()).enumerate() {
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = leading_indent(raw);

        while class_stack.last().is_some_and(|(ind, _)| indent <= *ind) {
            class_stack.pop();
        }
        let enclosing_class = class_stack.last().map(|(_, name)| name.clone());

        if let Some(after_class) = trimmed.strip_prefix("class ")
            && let Some(name) = leading_ident(Language::Python, after_class.trim_start())
            && !is_keyword(Language::Python, name)
        {
            let name_slice = after_class.trim_start();
            let pos = offset_within(clean, name_slice);
            let col = raw[..pos].chars().count();
            defs.push(ScannedDef {
                name: name.to_owned(),
                row,
                col,
                kind: DefinitionKind::Class,
                container: enclosing_class,
                preview: raw.trim().chars().take(120).collect(),
                is_exported: !name.starts_with('_'),
                is_default_export: false,
            });
            class_stack.push((indent, name.to_owned()));
            continue;
        }

        let after_def = trimmed
            .strip_prefix("async def ")
            .or_else(|| trimmed.strip_prefix("def "));
        if let Some(rest) = after_def
            && let Some(name) = leading_ident(Language::Python, rest.trim_start())
            && !is_keyword(Language::Python, name)
        {
            let name_slice = rest.trim_start();
            let pos = offset_within(clean, name_slice);
            let col = raw[..pos].chars().count();
            let kind = if enclosing_class.is_some() {
                DefinitionKind::Method
            } else {
                DefinitionKind::Function
            };
            defs.push(ScannedDef {
                name: name.to_owned(),
                row,
                col,
                kind,
                container: enclosing_class,
                preview: raw.trim().chars().take(120).collect(),
                is_exported: !name.starts_with('_'),
                is_default_export: false,
            });
            continue;
        }

        // `self.attr = ...` inside a class method.
        if let Some(class_name) = &enclosing_class
            && let Some(after_self) = trimmed.strip_prefix("self.")
            && let Some(attr) = leading_ident(Language::Python, after_self)
        {
            let rest = after_self[attr.len()..].trim_start();
            if is_python_assignment(rest) {
                let pos = offset_within(clean, after_self);
                let col = raw[..pos].chars().count();
                defs.push(ScannedDef {
                    name: attr.to_owned(),
                    row,
                    col,
                    kind: DefinitionKind::Field,
                    container: Some(class_name.clone()),
                    preview: raw.trim().chars().take(120).collect(),
                    is_exported: !attr.starts_with('_'),
                    is_default_export: false,
                });
                continue;
            }
        }

        // Module-level or class-level variable/field assignment (`NAME = ...` or `NAME: T = ...`).
        let is_class_attr = class_stack
            .last()
            .is_some_and(|(cls_indent, _)| indent > *cls_indent && indent <= *cls_indent + 8);
        if indent == 0 || is_class_attr {
            let trimmed_start = clean.trim_start();
            if let Some(name) = leading_ident(Language::Python, trimmed_start)
                && !is_keyword(Language::Python, name)
            {
                let rest = trimmed_start[name.len()..].trim_start();
                if is_python_assignment(rest) {
                    let pos = offset_within(clean, trimmed_start);
                    let col = raw[..pos].chars().count();
                    let kind = if enclosing_class.is_some() {
                        DefinitionKind::Field
                    } else {
                        DefinitionKind::Variable
                    };
                    defs.push(ScannedDef {
                        name: name.to_owned(),
                        row,
                        col,
                        kind,
                        container: enclosing_class,
                        preview: raw.trim().chars().take(120).collect(),
                        is_exported: !name.starts_with('_'),
                        is_default_export: false,
                    });
                }
            }
        }
    }

    defs
}

fn is_python_assignment(after_name: &str) -> bool {
    if let Some(rest) = after_name.strip_prefix('=') {
        return !rest.starts_with('=');
    }
    if let Some(rest) = after_name.strip_prefix(':') {
        // Annotated variable (`x: int = 1` or `x: int`), not a slice or dict.
        return !rest.trim_start().is_empty();
    }
    false
}

fn leading_indent(line: &str) -> usize {
    let mut spaces = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => spaces += 1,
            '\t' => spaces += 4,
            _ => break,
        }
    }
    spaces
}

// ---------------------------------------------------------------------------
// Enclosing class & inheritance discovery
// ---------------------------------------------------------------------------

fn find_enclosing_class(
    lang: Language,
    raw_lines: &[String],
    cleaned: &[String],
    target_row: usize,
) -> Option<EnclosingClass> {
    match lang {
        Language::Python => {
            let mut stack: Vec<(usize, EnclosingClass)> = Vec::new();
            for (row, (raw, clean)) in raw_lines
                .iter()
                .zip(cleaned.iter())
                .enumerate()
                .take(target_row + 1)
            {
                let trimmed = clean.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let indent = leading_indent(raw);
                while stack.last().is_some_and(|(ind, _)| indent <= *ind) {
                    stack.pop();
                }
                if let Some(after_class) = trimmed.strip_prefix("class ")
                    && let Some(name) = leading_ident(Language::Python, after_class.trim_start())
                {
                    let bases = parse_python_class_bases(after_class);
                    stack.push((
                        indent,
                        EnclosingClass {
                            name: name.to_owned(),
                            bases,
                        },
                    ));
                }
                if row == target_row {
                    return stack.last().map(|(_, c)| c.clone());
                }
            }
            stack.last().map(|(_, c)| c.clone())
        }
        Language::Java | Language::JavaScript => {
            let mut brace_depth = 0usize;
            let mut stack: Vec<(usize, EnclosingClass)> = Vec::new();
            let mut pending: Option<EnclosingClass> = None;

            for (row, clean) in cleaned.iter().enumerate().take(target_row + 1) {
                let maybe_type = if lang == Language::Java {
                    parse_java_type_decl(clean).map(|(_, name, _)| EnclosingClass {
                        bases: parse_java_bases_from_line(clean),
                        name,
                    })
                } else {
                    parse_js_type_decl(clean).and_then(|(kind, name, _)| {
                        (kind == DefinitionKind::Class).then(|| EnclosingClass {
                            bases: parse_js_bases_from_line(clean),
                            name,
                        })
                    })
                };
                if let Some(cls) = maybe_type {
                    pending = Some(cls);
                }
                if row == target_row {
                    return stack.last().map(|(_, c)| c.clone()).or(pending);
                }
                for b in clean.bytes() {
                    match b {
                        b'{' => {
                            brace_depth += 1;
                            if let Some(cls) = pending.take() {
                                stack.push((brace_depth, cls));
                            }
                        }
                        b'}' => {
                            while stack.last().is_some_and(|(d, _)| *d == brace_depth) {
                                stack.pop();
                            }
                            brace_depth = brace_depth.saturating_sub(1);
                        }
                        _ => {}
                    }
                }
            }
            stack.last().map(|(_, c)| c.clone())
        }
        Language::Rust
        | Language::Go
        | Language::CCpp
        | Language::CSharp
        | Language::Kotlin
        | Language::Ruby
        | Language::Php => None,
    }
}

fn find_java_bases_of(cleaned: &[String], class_name: &str) -> Vec<String> {
    for line in cleaned {
        if let Some((_, name, _)) = parse_java_type_decl(line)
            && name == class_name
        {
            return parse_java_bases_from_line(line);
        }
    }
    Vec::new()
}

fn parse_java_bases_from_line(clean: &str) -> Vec<String> {
    let mut bases = Vec::new();
    for kw in ["extends ", "implements "] {
        if let Some(pos) = clean.find(kw) {
            let mut rest = &clean[pos + kw.len()..];
            if let Some(cut) = rest.find(['{', ';']) {
                rest = &rest[..cut];
            }
            if let Some(cut) = rest.find("implements ") {
                rest = &rest[..cut];
            }
            if let Some(cut) = rest.find("permits ") {
                rest = &rest[..cut];
            }
            for part in split_top_level_commas(rest) {
                if let Some(base) = extract_simple_type_name(Language::Java, part) {
                    bases.push(base);
                }
            }
        }
    }
    bases
}

fn parse_js_bases_from_line(clean: &str) -> Vec<String> {
    let mut bases = Vec::new();
    if let Some(pos) = clean.find("extends ") {
        let mut rest = &clean[pos + 8..];
        if let Some(cut) = rest.find(['{', ';']) {
            rest = &rest[..cut];
        }
        if let Some(cut) = rest.find("implements ") {
            rest = &rest[..cut];
        }
        if let Some(base) = extract_simple_type_name(Language::JavaScript, rest) {
            bases.push(base);
        }
    }
    bases
}

fn parse_python_class_bases(after_class: &str) -> Vec<String> {
    let Some(open) = after_class.find('(') else {
        return Vec::new();
    };
    let Some(close_rel) = find_matching_paren(&after_class[open..]) else {
        return Vec::new();
    };
    let inside = &after_class[open + 1..open + close_rel];
    let mut bases = Vec::new();
    for part in split_top_level_commas(inside) {
        let part = part.trim();
        if part.is_empty() || part.contains('=') {
            continue;
        }
        if let Some(base) = trailing_ident(Language::Python, part.split('[').next().unwrap_or(part))
            && !is_keyword(Language::Python, base)
        {
            bases.push(base.to_owned());
        }
    }
    bases
}

// ---------------------------------------------------------------------------
// Import parsers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct JavaImport {
    is_static: bool,
    is_wildcard: bool,
    package: String,
    owner_class: Option<String>,
    symbol: String,
}

fn parse_java_imports(cleaned: &[String]) -> Vec<JavaImport> {
    let mut imports = Vec::new();
    for line in cleaned {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("import ") else {
            continue;
        };
        let rest = rest.trim_start();
        let (is_static, rest) = if let Some(after) = rest.strip_prefix("static ") {
            (true, after.trim_start())
        } else {
            (false, rest)
        };
        let path = rest.trim_end_matches(';').trim();
        if path.is_empty() {
            continue;
        }
        let is_wildcard = path.ends_with(".*");
        let body = path.strip_suffix(".*").unwrap_or(path);
        if is_static {
            if is_wildcard {
                if let Some((pkg, owner)) = body.rsplit_once('.') {
                    imports.push(JavaImport {
                        is_static: true,
                        is_wildcard: true,
                        package: pkg.to_owned(),
                        owner_class: Some(owner.to_owned()),
                        symbol: "*".to_owned(),
                    });
                }
            } else if let Some((owner_fqn, member)) = body.rsplit_once('.')
                && let Some((pkg, owner)) = owner_fqn.rsplit_once('.')
            {
                imports.push(JavaImport {
                    is_static: true,
                    is_wildcard: false,
                    package: pkg.to_owned(),
                    owner_class: Some(owner.to_owned()),
                    symbol: member.to_owned(),
                });
            }
        } else if is_wildcard {
            imports.push(JavaImport {
                is_static: false,
                is_wildcard: true,
                package: body.to_owned(),
                owner_class: None,
                symbol: "*".to_owned(),
            });
        } else if let Some((pkg, cls)) = body.rsplit_once('.') {
            imports.push(JavaImport {
                is_static: false,
                is_wildcard: false,
                package: pkg.to_owned(),
                owner_class: None,
                symbol: cls.to_owned(),
            });
        }
    }
    imports
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum JsImportKind {
    Default,
    Named,
    Namespace,
}

#[derive(Clone, Debug)]
struct JsImport {
    local_name: String,
    imported_name: Option<String>,
    specifier: String,
    kind: JsImportKind,
}

fn parse_js_imports(raw_lines: &[String]) -> Vec<JsImport> {
    let mut imports = Vec::new();
    let mut i = 0usize;
    while i < raw_lines.len() {
        let trimmed = raw_lines[i].trim();
        // ES `import ... from '...'` (supports multi-line braces).
        if trimmed.starts_with("import ") || trimmed.starts_with("import{") {
            let mut stmt = trimmed.to_owned();
            let mut j = i;
            while !stmt.contains(" from ")
                && !stmt.contains("}from")
                && !stmt.ends_with(';')
                && j + 1 < raw_lines.len()
                && j < i + 25
            {
                j += 1;
                stmt.push(' ');
                stmt.push_str(raw_lines[j].trim());
            }
            parse_js_import_statement(&stmt, &mut imports);
            i = j + 1;
            continue;
        }
        // CommonJS `const foo = require('...')` / `const { a, b: c } = require('...')`.
        if trimmed.contains("require(") {
            parse_js_require_statement(trimmed, &mut imports);
        }
        i += 1;
    }
    imports
}

fn parse_js_import_statement(stmt: &str, out: &mut Vec<JsImport>) {
    let Some(rest) = stmt.strip_prefix("import") else {
        return;
    };
    let rest = rest.trim();
    let rest = rest.strip_prefix("type ").map(str::trim).unwrap_or(rest);
    let Some((clause, after_from)) = split_js_from(rest) else {
        return;
    };
    let Some(specifier) = extract_quoted_string(after_from) else {
        return;
    };
    let mut clause = clause.trim();
    if clause.is_empty() {
        return;
    }

    // Namespace import: `* as foo`
    if let Some(after_star) = clause.strip_prefix('*') {
        if let Some(after_as) = after_star.trim().strip_prefix("as ")
            && let Some(local) = leading_ident(Language::JavaScript, after_as.trim())
        {
            out.push(JsImport {
                local_name: local.to_owned(),
                imported_name: None,
                specifier,
                kind: JsImportKind::Namespace,
            });
        }
        return;
    }

    // Optional leading default import before `{ ... }` or `* as ...`
    if !clause.starts_with('{')
        && let Some(default_name) = leading_ident(Language::JavaScript, clause)
    {
        out.push(JsImport {
            local_name: default_name.to_owned(),
            imported_name: Some(default_name.to_owned()),
            specifier: specifier.clone(),
            kind: JsImportKind::Default,
        });
        clause = clause[default_name.len()..].trim();
        clause = clause.strip_prefix(',').map(str::trim).unwrap_or("");
    }

    if let Some(after_star) = clause.strip_prefix('*') {
        if let Some(after_as) = after_star.trim().strip_prefix("as ")
            && let Some(local) = leading_ident(Language::JavaScript, after_as.trim())
        {
            out.push(JsImport {
                local_name: local.to_owned(),
                imported_name: None,
                specifier,
                kind: JsImportKind::Namespace,
            });
        }
        return;
    }

    if let Some(open) = clause.find('{')
        && let Some(close) = clause[open..].find('}')
    {
        let inside = &clause[open + 1..open + close];
        for item in inside.split(',') {
            let item = item.trim();
            let item = item.strip_prefix("type ").map(str::trim).unwrap_or(item);
            if item.is_empty() {
                continue;
            }
            if let Some((orig, alias)) = item.split_once(" as ") {
                let orig = orig.trim();
                let alias = alias.trim();
                if !orig.is_empty() && !alias.is_empty() {
                    out.push(JsImport {
                        local_name: alias.to_owned(),
                        imported_name: Some(orig.to_owned()),
                        specifier: specifier.clone(),
                        kind: JsImportKind::Named,
                    });
                }
            } else if let Some(ident) = leading_ident(Language::JavaScript, item) {
                out.push(JsImport {
                    local_name: ident.to_owned(),
                    imported_name: Some(ident.to_owned()),
                    specifier: specifier.clone(),
                    kind: JsImportKind::Named,
                });
            }
        }
    }
}

fn parse_js_require_statement(line: &str, out: &mut Vec<JsImport>) {
    let Some((lhs, rhs)) = line.split_once('=') else {
        return;
    };
    let Some(req_pos) = rhs.find("require(") else {
        return;
    };
    let Some(specifier) = extract_quoted_string(&rhs[req_pos + 8..]) else {
        return;
    };
    let lhs = lhs
        .trim()
        .strip_prefix("const ")
        .or_else(|| lhs.trim().strip_prefix("let "))
        .or_else(|| lhs.trim().strip_prefix("var "))
        .unwrap_or(lhs.trim())
        .trim();

    if let Some(open) = lhs.find('{')
        && let Some(close) = lhs[open..].find('}')
    {
        for item in lhs[open + 1..open + close].split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            if let Some((orig, alias)) = item.split_once(':') {
                let orig = orig.trim();
                let alias = alias.trim();
                if !orig.is_empty() && !alias.is_empty() {
                    out.push(JsImport {
                        local_name: alias.to_owned(),
                        imported_name: Some(orig.to_owned()),
                        specifier: specifier.clone(),
                        kind: JsImportKind::Named,
                    });
                }
            } else if let Some(ident) = leading_ident(Language::JavaScript, item) {
                out.push(JsImport {
                    local_name: ident.to_owned(),
                    imported_name: Some(ident.to_owned()),
                    specifier: specifier.clone(),
                    kind: JsImportKind::Named,
                });
            }
        }
    } else if let Some(ident) = leading_ident(Language::JavaScript, lhs) {
        out.push(JsImport {
            local_name: ident.to_owned(),
            imported_name: Some(ident.to_owned()),
            specifier,
            kind: JsImportKind::Default,
        });
    }
}

#[derive(Clone, Debug)]
enum JsReexportKind {
    Star,
    Named { original: String, exported: String },
}

#[derive(Clone, Debug)]
struct JsReexport {
    specifier: String,
    kind: JsReexportKind,
}

fn parse_js_reexports(raw_lines: &[String]) -> Vec<JsReexport> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < raw_lines.len() {
        let trimmed = raw_lines[i].trim();
        let after_export = trimmed
            .strip_prefix("export")
            .map(str::trim_start)
            .filter(|_| {
                trimmed.starts_with("export ")
                    || trimmed.starts_with("export{")
                    || trimmed.starts_with("export*")
            });
        if let Some(after_exp) = after_export {
            let after_type = after_exp
                .strip_prefix("type ")
                .map(str::trim_start)
                .unwrap_or(after_exp);
            let is_reexport_head = after_type.starts_with('{') || after_type.starts_with('*');
            if !is_reexport_head {
                i += 1;
                continue;
            }
            let mut stmt = trimmed.to_owned();
            let mut j = i;
            while !stmt.contains(" from ")
                && !stmt.contains("}from")
                && !stmt.ends_with(';')
                && j + 1 < raw_lines.len()
                && j < i + 25
            {
                j += 1;
                stmt.push(' ');
                stmt.push_str(raw_lines[j].trim());
            }
            if let Some((clause, after_from)) =
                split_js_from(stmt.trim_start_matches("export").trim())
                && let Some(specifier) = extract_quoted_string(after_from)
            {
                let clause = clause
                    .trim()
                    .strip_prefix("type ")
                    .map(str::trim)
                    .unwrap_or(clause.trim());
                if clause.starts_with('*') {
                    out.push(JsReexport {
                        specifier,
                        kind: JsReexportKind::Star,
                    });
                } else if let Some(open) = clause.find('{')
                    && let Some(close) = clause[open..].find('}')
                {
                    for item in clause[open + 1..open + close].split(',') {
                        let item = item.trim();
                        let item = item.strip_prefix("type ").map(str::trim).unwrap_or(item);
                        if item.is_empty() {
                            continue;
                        }
                        if let Some((orig, alias)) = item.split_once(" as ") {
                            out.push(JsReexport {
                                specifier: specifier.clone(),
                                kind: JsReexportKind::Named {
                                    original: orig.trim().to_owned(),
                                    exported: alias.trim().to_owned(),
                                },
                            });
                        } else if let Some(ident) = leading_ident(Language::JavaScript, item) {
                            out.push(JsReexport {
                                specifier: specifier.clone(),
                                kind: JsReexportKind::Named {
                                    original: ident.to_owned(),
                                    exported: ident.to_owned(),
                                },
                            });
                        }
                    }
                }
            }
            i = j + 1;
            continue;
        }
        i += 1;
    }
    out
}

fn find_js_default_export_ident(cleaned: &[String]) -> Option<String> {
    for line in cleaned {
        let trimmed = line.trim();
        if let Some(after) = trimmed.strip_prefix("export default ") {
            let after = after.trim().trim_end_matches(';').trim();
            if let Some(ident) = leading_ident(Language::JavaScript, after)
                && after == ident
                && !is_keyword(Language::JavaScript, ident)
            {
                return Some(ident.to_owned());
            }
        }
    }
    None
}

fn split_js_from(s: &str) -> Option<(&str, &str)> {
    if let Some(pos) = s.rfind(" from ") {
        return Some((&s[..pos], &s[pos + 6..]));
    }
    if let Some(pos) = s.rfind("}from") {
        return Some((&s[..=pos], &s[pos + 5..]));
    }
    None
}

fn extract_quoted_string(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\'' || b == b'"' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b {
                    return Some(s[start..j].to_owned());
                }
                j += 1;
            }
            break;
        }
    }
    None
}

#[derive(Clone, Debug)]
enum PythonImportKind {
    Module,
    From { original: String },
}

#[derive(Clone, Debug)]
struct PythonImport {
    relative_dots: usize,
    module_path: String,
    local_name: String,
    kind: PythonImportKind,
}

fn parse_python_imports(raw_lines: &[String]) -> Vec<PythonImport> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < raw_lines.len() {
        let line = raw_lines[i].split('#').next().unwrap_or("").trim();
        if line.starts_with("from ") {
            let mut stmt = line.to_owned();
            let mut j = i;
            if stmt.contains('(') && !stmt.contains(')') {
                while !stmt.contains(')') && j + 1 < raw_lines.len() && j < i + 30 {
                    j += 1;
                    let next = raw_lines[j].split('#').next().unwrap_or("").trim();
                    stmt.push(' ');
                    stmt.push_str(next);
                }
            } else {
                while stmt.ends_with('\\') && j + 1 < raw_lines.len() && j < i + 15 {
                    stmt.pop();
                    j += 1;
                    let next = raw_lines[j].split('#').next().unwrap_or("").trim();
                    stmt.push(' ');
                    stmt.push_str(next);
                }
            }
            if let Some(after_from) = stmt.strip_prefix("from ")
                && let Some((mod_part, items_part)) = after_from.split_once(" import ")
            {
                let mod_trimmed = mod_part.trim();
                let relative_dots = mod_trimmed.bytes().take_while(|&b| b == b'.').count();
                let module_path = mod_trimmed[relative_dots..].trim().to_owned();
                let items = items_part
                    .trim()
                    .trim_start_matches('(')
                    .trim_end_matches(')');
                for item in items.split(',') {
                    let item = item.trim();
                    if item.is_empty() || item == "*" {
                        continue;
                    }
                    if let Some((orig, alias)) = item.split_once(" as ") {
                        let orig = orig.trim();
                        let alias = alias.trim();
                        if !orig.is_empty() && !alias.is_empty() {
                            out.push(PythonImport {
                                relative_dots,
                                module_path: module_path.clone(),
                                local_name: alias.to_owned(),
                                kind: PythonImportKind::From {
                                    original: orig.to_owned(),
                                },
                            });
                        }
                    } else if let Some(ident) = leading_ident(Language::Python, item) {
                        out.push(PythonImport {
                            relative_dots,
                            module_path: module_path.clone(),
                            local_name: ident.to_owned(),
                            kind: PythonImportKind::From {
                                original: ident.to_owned(),
                            },
                        });
                    }
                }
            }
            i = j + 1;
            continue;
        }
        if let Some(after_import) = line.strip_prefix("import ") {
            for item in after_import.split(',') {
                let item = item.trim();
                if item.is_empty() {
                    continue;
                }
                if let Some((mod_path, alias)) = item.split_once(" as ") {
                    let mod_path = mod_path.trim();
                    let alias = alias.trim();
                    if !mod_path.is_empty() && !alias.is_empty() {
                        out.push(PythonImport {
                            relative_dots: 0,
                            module_path: mod_path.to_owned(),
                            local_name: alias.to_owned(),
                            kind: PythonImportKind::Module,
                        });
                    }
                } else {
                    let mod_path = item.trim();
                    let local = mod_path.split('.').next().unwrap_or(mod_path);
                    out.push(PythonImport {
                        relative_dots: 0,
                        module_path: mod_path.to_owned(),
                        local_name: local.to_owned(),
                        kind: PythonImportKind::Module,
                    });
                }
            }
        }
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// Lightweight receiver type inference
// ---------------------------------------------------------------------------

fn infer_java_var_type(
    cleaned: &[String],
    cursor_row: usize,
    var_name: &str,
    chain: Option<&str>,
) -> Option<String> {
    let target_field = chain
        .and_then(|c| c.strip_prefix("this."))
        .unwrap_or(var_name);

    // 1. Scan upward from cursor for local declarations / params / `new Type(...)`.
    for line in cleaned[..=cursor_row.min(cleaned.len().saturating_sub(1))]
        .iter()
        .rev()
    {
        if let Some(ty) = match_java_typed_binding(line, target_field) {
            return Some(ty);
        }
    }
    // 2. Scan whole file for class fields declared below the method.
    for line in cleaned {
        if let Some(ty) = match_java_typed_binding(line, target_field) {
            return Some(ty);
        }
    }
    None
}

fn match_java_typed_binding(clean: &str, var_name: &str) -> Option<String> {
    if !contains_word(clean, var_name, Language::Java) {
        return None;
    }
    // `var repo = new UserRepository(...)` or `repo = new UserRepository(...)`
    if let Some(eq_pos) = clean.find('=') {
        let lhs = clean[..eq_pos].trim();
        let rhs = clean[eq_pos + 1..].trim();
        if (lhs == var_name
            || lhs.ends_with(&format!(" {var_name}"))
            || lhs.ends_with(&format!(".{var_name}")))
            && let Some(after_new) = rhs.strip_prefix("new ")
            && let Some(ty) = extract_simple_type_name(Language::Java, after_new)
        {
            return Some(ty);
        }
    }
    // `<Type> varName` (declaration, field, or parameter list)
    let mut offset = 0usize;
    while let Some(rel) = clean[offset..].find(var_name) {
        let start = offset + rel;
        let end = start + var_name.len();
        let left_ok = clean[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace);
        let right_after = clean[end..].trim_start();
        let right_ok = right_after.is_empty()
            || right_after.starts_with(';')
            || right_after.starts_with('=')
            || right_after.starts_with(',')
            || right_after.starts_with(')')
            || right_after.starts_with(':');
        if left_ok && right_ok {
            let before = clean[..start].trim_end();
            // Skip generics like `List<User>` or `Map<K, V>` and array brackets `[]`.
            let before = before.trim_end_matches("[]").trim_end();
            let before = strip_trailing_generics(before);
            if let Some(ty) = trailing_ident(Language::Java, before)
                && !is_keyword(Language::Java, ty)
                && starts_uppercase(ty)
            {
                return Some(ty.to_owned());
            }
        }
        offset = end;
    }
    None
}

fn infer_js_var_type(
    cleaned: &[String],
    cursor_row: usize,
    var_name: &str,
    chain: Option<&str>,
) -> Option<String> {
    let target = chain
        .and_then(|c| c.strip_prefix("this."))
        .unwrap_or(var_name);

    for line in cleaned[..=cursor_row.min(cleaned.len().saturating_sub(1))]
        .iter()
        .rev()
        .chain(cleaned.iter())
    {
        if !contains_word(line, target, Language::JavaScript) {
            continue;
        }
        // `const svc = new UserService(...)` / `this.svc = new UserService(...)`
        if let Some(eq_pos) = line.find('=')
            && !line[eq_pos..].starts_with("==")
            && !line[eq_pos..].starts_with("=>")
        {
            let lhs = line[..eq_pos].trim();
            let rhs = line[eq_pos + 1..].trim();
            let lhs_matches = lhs == target
                || lhs.ends_with(&format!(" {target}"))
                || lhs.ends_with(&format!(".{target}"))
                || lhs.starts_with(&format!("{target}:"));
            if lhs_matches
                && let Some(after_new) = rhs.strip_prefix("new ")
                && let Some(ty) = extract_simple_type_name(Language::JavaScript, after_new)
            {
                return Some(ty);
            }
        }
        // TypeScript annotation: `svc: UserService` or `svc?: UserService`
        if let Some(ty) = match_colon_type_annotation(Language::JavaScript, line, target) {
            return Some(ty);
        }
    }
    None
}

fn infer_python_var_type(
    cleaned: &[String],
    cursor_row: usize,
    var_name: &str,
    chain: Option<&str>,
) -> Option<String> {
    let target = chain
        .and_then(|c| c.strip_prefix("self."))
        .unwrap_or(var_name);

    for line in cleaned[..=cursor_row.min(cleaned.len().saturating_sub(1))]
        .iter()
        .rev()
        .chain(cleaned.iter())
    {
        if !contains_word(line, target, Language::Python) {
            continue;
        }
        // `repo: UserRepo` / `self.repo: UserRepo` / `def f(repo: UserRepo):`
        if let Some(ty) = match_colon_type_annotation(Language::Python, line, target) {
            return Some(ty);
        }
        // `repo = UserRepo(...)` / `self.repo = UserRepo(...)`
        if let Some(eq_pos) = line.find('=')
            && !line[eq_pos..].starts_with("==")
        {
            let lhs = line[..eq_pos].trim();
            let rhs = line[eq_pos + 1..].trim();
            if (lhs == target || lhs == format!("self.{target}"))
                && let Some(ty) = leading_ident(Language::Python, rhs)
                && starts_uppercase(ty)
                && rhs[ty.len()..].trim_start().starts_with('(')
            {
                return Some(ty.to_owned());
            }
        }
    }
    None
}

fn match_colon_type_annotation(lang: Language, clean: &str, var_name: &str) -> Option<String> {
    let mut offset = 0usize;
    while let Some(rel) = clean[offset..].find(var_name) {
        let start = offset + rel;
        let end = start + var_name.len();
        let left_ok = clean[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_ident_char(lang, c));
        if left_ok {
            let after = clean[end..].trim_start();
            let after = after.strip_prefix('?').unwrap_or(after).trim_start();
            if let Some(after_colon) = after.strip_prefix(':') {
                let ty_text = after_colon.trim_start();
                if let Some(ty) = leading_ident(lang, ty_text)
                    && starts_uppercase(ty)
                    && !is_keyword(lang, ty)
                {
                    return Some(ty.to_owned());
                }
            }
        }
        offset = end;
    }
    None
}

// ---------------------------------------------------------------------------
// Small lexical utilities
// ---------------------------------------------------------------------------

fn leading_ident(lang: Language, text: &str) -> Option<&str> {
    let first = text.chars().next()?;
    if !is_ident_start(lang, first) {
        return None;
    }
    let end = text
        .char_indices()
        .take_while(|&(_, ch)| is_ident_char(lang, ch))
        .last()
        .map(|(idx, ch)| idx + ch.len_utf8())?;
    Some(&text[..end])
}

fn tokenize_words(lang: Language, text: &str) -> Vec<(&str, usize)> {
    let mut tokens = Vec::new();
    let mut iter = text.char_indices().peekable();
    while let Some(&(start, ch)) = iter.peek() {
        if is_ident_start(lang, ch) {
            let mut end = start + ch.len_utf8();
            iter.next();
            while let Some(&(idx, next_ch)) = iter.peek() {
                if is_ident_char(lang, next_ch) {
                    end = idx + next_ch.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            tokens.push((&text[start..end], start));
        } else {
            iter.next();
        }
    }
    tokens
}

fn offset_within(outer: &str, inner: &str) -> usize {
    inner.as_ptr() as usize - outer.as_ptr() as usize
}

fn find_matching_paren(s: &str) -> Option<usize> {
    if !s.starts_with('(') {
        return None;
    }
    let mut depth = 0i32;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut angle = 0i32;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' => angle += 1,
            '>' => angle = (angle - 1).max(0),
            '(' => paren += 1,
            ')' => paren = (paren - 1).max(0),
            '[' => bracket += 1,
            ']' => bracket = (bracket - 1).max(0),
            ',' if angle == 0 && paren == 0 && bracket == 0 => {
                parts.push(s[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn strip_trailing_generics(s: &str) -> &str {
    let trimmed = s.trim_end();
    if !trimmed.ends_with('>') {
        return trimmed;
    }
    let mut depth = 0i32;
    for (idx, ch) in trimmed.char_indices().rev() {
        match ch {
            '>' => depth += 1,
            '<' => {
                depth -= 1;
                if depth == 0 {
                    return trimmed[..idx].trim_end();
                }
            }
            _ => {}
        }
    }
    trimmed
}

fn extract_simple_type_name(lang: Language, text: &str) -> Option<String> {
    let trimmed = text.trim();
    let cut = trimmed
        .find(['<', '(', '[', '{', ';', ',', ' ', '\t'])
        .unwrap_or(trimmed.len());
    let qualified = &trimmed[..cut];
    let simple = qualified.rsplit('.').next()?;
    let ident = leading_ident(lang, simple)?;
    (!is_keyword(lang, ident)).then(|| ident.to_owned())
}

#[cfg(test)]
#[path = "tests/ide_symbols.rs"]
mod tests;
