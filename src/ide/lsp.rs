//! Optional, zero-extra-dependency Language Server Protocol (LSP) client over
//! stdio (JSON-RPC 2.0 with `Content-Length` framing).
//!
//! Servers are discovered lazily when a matching file is opened and spawned
//! via `crate::process::command` (`CREATE_NO_WINDOW` on Windows). If no server
//! is installed or `[ide.lsp] enabled = false`, everything degrades silently
//! to F-Terminal's built-in symbol resolver and outline scanner.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};
use winit::event_loop::EventLoopProxy;

use crate::config::IdeLspConfig;
use crate::event::UserEvent;
use crate::ide::symbols_extra::DocumentSymbol;
use crate::ide_symbols::DefinitionKind;
use crate::process;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
    Hint,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspDiagnostic {
    pub severity: DiagnosticSeverity,
    pub row: usize,
    pub col_start: usize,
    pub col_end: usize,
    pub message: String,
    pub source: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspLocation {
    pub path: PathBuf,
    pub row: usize,
    pub col: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspCompletionItem {
    pub label: String,
    pub insert_text: String,
    pub detail: Option<String>,
    pub kind_badge: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspTextEdit {
    pub start_row: usize,
    pub start_col: usize,
    pub end_row: usize,
    pub end_col: usize,
    pub new_text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LspWorkspaceEdit {
    pub changes: HashMap<PathBuf, Vec<LspTextEdit>>,
}

#[derive(Clone, Debug)]
pub enum LspEvent {
    ServerStarted {
        language: String,
        server_name: String,
    },
    Diagnostics {
        path: PathBuf,
        items: Vec<LspDiagnostic>,
    },
    Definition {
        request_id: u64,
        origin_path: PathBuf,
        origin_row: usize,
        origin_col: usize,
        locations: Vec<LspLocation>,
    },
    References {
        request_id: u64,
        symbol: String,
        locations: Vec<LspLocation>,
    },
    Hover {
        request_id: u64,
        path: PathBuf,
        row: usize,
        col: usize,
        text: Option<String>,
    },
    Completion {
        request_id: u64,
        path: PathBuf,
        row: usize,
        col: usize,
        items: Vec<LspCompletionItem>,
    },
    Rename {
        request_id: u64,
        edits: LspWorkspaceEdit,
    },
    DocumentSymbols {
        request_id: u64,
        path: PathBuf,
        symbols: Vec<DocumentSymbol>,
    },
}

#[derive(Clone, Debug)]
enum PendingRequest {
    Initialize,
    Definition {
        request_id: u64,
        origin_path: PathBuf,
        origin_row: usize,
        origin_col: usize,
    },
    References {
        request_id: u64,
        symbol: String,
    },
    Hover {
        request_id: u64,
        path: PathBuf,
        row: usize,
        col: usize,
    },
    Completion {
        request_id: u64,
        path: PathBuf,
        row: usize,
        col: usize,
    },
    Rename {
        request_id: u64,
    },
    DocumentSymbols {
        request_id: u64,
        path: PathBuf,
    },
}

struct LspClient {
    server_name: String,
    writer_tx: Sender<Value>,
    pending: Arc<Mutex<HashMap<u64, PendingRequest>>>,
    next_id: u64,
    doc_versions: HashMap<PathBuf, i32>,
    child: Arc<Mutex<Option<Child>>>,
}

impl LspClient {
    fn spawn(
        language: String,
        program: &str,
        args: &[String],
        root: &Path,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Option<Self> {
        let mut cmd = process::command(program);
        cmd.current_dir(root)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd.spawn().ok()?;
        let mut stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;

        let (writer_tx, writer_rx) = mpsc::channel::<Value>();
        let pending: Arc<Mutex<HashMap<u64, PendingRequest>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let child_arc = Arc::new(Mutex::new(Some(child)));

        // Dedicated writer thread
        let writer_name = format!("lsp-write-{language}");
        let _ = thread::Builder::new().name(writer_name).spawn(move || {
            while let Ok(msg) = writer_rx.recv() {
                if write_lsp_message(&mut stdin, &msg).is_err() {
                    break;
                }
            }
        });

        // Dedicated reader thread
        let reader_pending = Arc::clone(&pending);
        let reader_tx = writer_tx.clone();
        let reader_lang = language.clone();
        let server_name = Path::new(program)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(program)
            .to_owned();
        let server_name_for_reader = server_name.clone();
        let reader_name = format!("lsp-read-{language}");

        let _ = thread::Builder::new().name(reader_name).spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(msg)) = read_lsp_message(&mut reader) {
                handle_incoming_message(
                    msg,
                    &reader_pending,
                    &reader_tx,
                    &proxy,
                    &reader_lang,
                    &server_name_for_reader,
                );
            }
        });

        let mut client = Self {
            server_name,
            writer_tx,
            pending,
            next_id: 1,
            doc_versions: HashMap::new(),
            child: child_arc,
        };

        // Send LSP `initialize` request immediately.
        let init_id = client.alloc_id();
        if let Ok(mut guard) = client.pending.lock() {
            guard.insert(init_id, PendingRequest::Initialize);
        }
        let root_uri = path_to_uri(root);
        let init_msg = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "processId": std::process::id(),
                "rootUri": root_uri,
                "capabilities": {
                    "textDocument": {
                        "synchronization": { "didSave": true },
                        "hover": { "contentFormat": ["plaintext", "markdown"] },
                        "completion": { "completionItem": { "snippetSupport": false } },
                        "definition": { "linkSupport": true },
                        "references": {},
                        "rename": { "prepareSupport": false },
                        "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                        "publishDiagnostics": {}
                    }
                }
            }
        });
        let _ = client.writer_tx.send(init_msg);
        Some(client)
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn send_notification(&self, method: &str, params: Value) {
        let _ = self.writer_tx.send(json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }));
    }

    fn send_request(&mut self, method: &str, params: Value, pending_req: PendingRequest) {
        let id = self.alloc_id();
        if let Ok(mut guard) = self.pending.lock() {
            guard.insert(id, pending_req);
        }
        let _ = self.writer_tx.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
    }

    fn shutdown(&mut self) {
        let id = self.alloc_id();
        let _ = self.writer_tx.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "shutdown",
            "params": Value::Null,
        }));
        self.send_notification("exit", Value::Null);
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Manages active per-`(workspace_root, server_key)` LSP clients for `IdeWindow`.
pub struct LspManager {
    proxy: EventLoopProxy<UserEvent>,
    clients: HashMap<(PathBuf, String), LspClient>,
    unavailable: HashSet<String>,
}

impl LspManager {
    pub fn new(proxy: EventLoopProxy<UserEvent>) -> Self {
        Self {
            proxy,
            clients: HashMap::new(),
            unavailable: HashSet::new(),
        }
    }

    pub fn active_server_label(&self, root: &Path, path: &Path) -> Option<String> {
        let (server_key, _) = language_for_path(path)?;
        self.clients
            .get(&(root.to_path_buf(), server_key.to_owned()))
            .map(|c| c.server_name.clone())
    }

    pub fn has_client_for(&self, root: &Path, path: &Path) -> bool {
        let Some((server_key, _)) = language_for_path(path) else {
            return false;
        };
        self.clients
            .contains_key(&(root.to_path_buf(), server_key.to_owned()))
    }

    pub fn did_open(&mut self, root: &Path, path: &Path, text: &str, cfg: &IdeLspConfig) {
        if !cfg.enabled {
            return;
        }
        let Some((server_key, lang_id)) = language_for_path(path) else {
            return;
        };
        let Some(client) = self.ensure_client(root, server_key, cfg) else {
            return;
        };
        if client.doc_versions.contains_key(path) {
            return;
        }
        client.doc_versions.insert(path.to_path_buf(), 1);
        client.send_notification(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": path_to_uri(path),
                    "languageId": lang_id,
                    "version": 1,
                    "text": text,
                }
            }),
        );
    }

    pub fn did_change(&mut self, root: &Path, path: &Path, text: &str, cfg: &IdeLspConfig) {
        if !cfg.enabled {
            return;
        }
        let Some((server_key, lang_id)) = language_for_path(path) else {
            return;
        };
        let Some(client) = self.ensure_client(root, server_key, cfg) else {
            return;
        };
        if !client.doc_versions.contains_key(path) {
            client.doc_versions.insert(path.to_path_buf(), 1);
            client.send_notification(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": path_to_uri(path),
                        "languageId": lang_id,
                        "version": 1,
                        "text": text,
                    }
                }),
            );
            return;
        }
        let ver = client.doc_versions.entry(path.to_path_buf()).or_insert(1);
        *ver += 1;
        let version = *ver;
        client.send_notification(
            "textDocument/didChange",
            json!({
                "textDocument": {
                    "uri": path_to_uri(path),
                    "version": version,
                },
                "contentChanges": [{ "text": text }],
            }),
        );
    }

    pub fn did_save(&mut self, root: &Path, path: &Path, text: &str) {
        let Some((server_key, _)) = language_for_path(path) else {
            return;
        };
        if let Some(client) = self
            .clients
            .get(&(root.to_path_buf(), server_key.to_owned()))
        {
            client.send_notification(
                "textDocument/didSave",
                json!({
                    "textDocument": { "uri": path_to_uri(path) },
                    "text": text,
                }),
            );
        }
    }

    pub fn did_close(&mut self, root: &Path, path: &Path) {
        let Some((server_key, _)) = language_for_path(path) else {
            return;
        };
        if let Some(client) = self
            .clients
            .get_mut(&(root.to_path_buf(), server_key.to_owned()))
            && client.doc_versions.remove(path).is_some()
        {
            client.send_notification(
                "textDocument/didClose",
                json!({ "textDocument": { "uri": path_to_uri(path) } }),
            );
        }
    }

    pub fn request_definition(
        &mut self,
        root: &Path,
        path: &Path,
        row: usize,
        col: usize,
        request_id: u64,
    ) -> bool {
        let Some((server_key, _)) = language_for_path(path) else {
            return false;
        };
        let Some(client) = self
            .clients
            .get_mut(&(root.to_path_buf(), server_key.to_owned()))
        else {
            return false;
        };
        client.send_request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": row, "character": col },
            }),
            PendingRequest::Definition {
                request_id,
                origin_path: path.to_path_buf(),
                origin_row: row,
                origin_col: col,
            },
        );
        true
    }

    pub fn request_references(
        &mut self,
        root: &Path,
        path: &Path,
        row: usize,
        col: usize,
        symbol: String,
        request_id: u64,
    ) -> bool {
        let Some((server_key, _)) = language_for_path(path) else {
            return false;
        };
        let Some(client) = self
            .clients
            .get_mut(&(root.to_path_buf(), server_key.to_owned()))
        else {
            return false;
        };
        client.send_request(
            "textDocument/references",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": row, "character": col },
                "context": { "includeDeclaration": true },
            }),
            PendingRequest::References { request_id, symbol },
        );
        true
    }

    pub fn request_hover(
        &mut self,
        root: &Path,
        path: &Path,
        row: usize,
        col: usize,
        request_id: u64,
    ) -> bool {
        let Some((server_key, _)) = language_for_path(path) else {
            return false;
        };
        let Some(client) = self
            .clients
            .get_mut(&(root.to_path_buf(), server_key.to_owned()))
        else {
            return false;
        };
        client.send_request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": row, "character": col },
            }),
            PendingRequest::Hover {
                request_id,
                path: path.to_path_buf(),
                row,
                col,
            },
        );
        true
    }

    pub fn request_completion(
        &mut self,
        root: &Path,
        path: &Path,
        row: usize,
        col: usize,
        request_id: u64,
    ) -> bool {
        let Some((server_key, _)) = language_for_path(path) else {
            return false;
        };
        let Some(client) = self
            .clients
            .get_mut(&(root.to_path_buf(), server_key.to_owned()))
        else {
            return false;
        };
        client.send_request(
            "textDocument/completion",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": row, "character": col },
            }),
            PendingRequest::Completion {
                request_id,
                path: path.to_path_buf(),
                row,
                col,
            },
        );
        true
    }

    pub fn request_rename(
        &mut self,
        root: &Path,
        path: &Path,
        row: usize,
        col: usize,
        new_name: &str,
        request_id: u64,
    ) -> bool {
        let Some((server_key, _)) = language_for_path(path) else {
            return false;
        };
        let Some(client) = self
            .clients
            .get_mut(&(root.to_path_buf(), server_key.to_owned()))
        else {
            return false;
        };
        client.send_request(
            "textDocument/rename",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": row, "character": col },
                "newName": new_name,
            }),
            PendingRequest::Rename { request_id },
        );
        true
    }

    pub fn request_document_symbols(&mut self, root: &Path, path: &Path, request_id: u64) -> bool {
        let Some((server_key, _)) = language_for_path(path) else {
            return false;
        };
        let Some(client) = self
            .clients
            .get_mut(&(root.to_path_buf(), server_key.to_owned()))
        else {
            return false;
        };
        client.send_request(
            "textDocument/documentSymbol",
            json!({ "textDocument": { "uri": path_to_uri(path) } }),
            PendingRequest::DocumentSymbols {
                request_id,
                path: path.to_path_buf(),
            },
        );
        true
    }

    pub fn reset_unavailable(&mut self) {
        self.unavailable.clear();
    }

    pub fn shutdown_all(&mut self) {
        self.clients.clear();
    }

    fn ensure_client(
        &mut self,
        root: &Path,
        server_key: &str,
        cfg: &IdeLspConfig,
    ) -> Option<&mut LspClient> {
        let key = (root.to_path_buf(), server_key.to_owned());
        if !self.clients.contains_key(&key) {
            if self.unavailable.contains(server_key) {
                return None;
            }
            let Some((program, args)) = resolve_server_command(server_key, cfg) else {
                self.unavailable.insert(server_key.to_owned());
                return None;
            };
            match LspClient::spawn(
                server_key.to_owned(),
                &program,
                &args,
                root,
                self.proxy.clone(),
            ) {
                Some(client) => {
                    self.clients.insert(key.clone(), client);
                }
                None => {
                    self.unavailable.insert(server_key.to_owned());
                    return None;
                }
            }
        }
        self.clients.get_mut(&key)
    }
}

/// Map a file extension to `(server_group_key, lsp_language_id)`.
pub fn language_for_path(path: &Path) -> Option<(&'static str, &'static str)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some(("rust", "rust")),
        "ts" | "mts" | "cts" => Some(("typescript", "typescript")),
        "tsx" => Some(("typescript", "typescriptreact")),
        "js" | "mjs" | "cjs" => Some(("typescript", "javascript")),
        "jsx" => Some(("typescript", "javascriptreact")),
        "py" | "pyi" | "pyw" => Some(("python", "python")),
        "go" => Some(("go", "go")),
        "c" | "h" => Some(("cpp", "c")),
        "cc" | "cpp" | "cxx" | "hpp" | "hxx" => Some(("cpp", "cpp")),
        "java" => Some(("java", "java")),
        "kt" | "kts" => Some(("kotlin", "kotlin")),
        "rb" => Some(("ruby", "ruby")),
        "php" => Some(("php", "php")),
        "zig" => Some(("zig", "zig")),
        "toml" => Some(("toml", "toml")),
        _ => None,
    }
}

fn resolve_server_command(server_key: &str, cfg: &IdeLspConfig) -> Option<(String, Vec<String>)> {
    if let Some(custom) = cfg.servers.get(server_key) {
        return Some((custom.command.clone(), custom.args.clone()));
    }
    let candidates: &[(&str, &[&str])] = match server_key {
        "rust" => &[("rust-analyzer", &[])],
        "typescript" => &[("typescript-language-server", &["--stdio"])],
        "python" => &[
            ("pyright-langserver", &["--stdio"]),
            ("basedpyright-langserver", &["--stdio"]),
            ("pylsp", &[]),
        ],
        "go" => &[("gopls", &[])],
        "cpp" => &[("clangd", &[])],
        "java" => &[("jdtls", &[])],
        "kotlin" => &[("kotlin-language-server", &[])],
        "ruby" => &[("solargraph", &["stdio"])],
        "php" => &[("intelephense", &["--stdio"])],
        "zig" => &[("zls", &[])],
        "toml" => &[("taplo", &["lsp", "stdio"])],
        _ => &[],
    };
    for &(prog, args) in candidates {
        if crate::agents::resolve_executable(prog).is_some() {
            return Some((
                prog.to_owned(),
                args.iter().map(|s| (*s).to_owned()).collect(),
            ));
        }
    }
    None
}

// =========================================================================
// JSON-RPC 2.0 Framing & Message Handling
// =========================================================================

pub fn write_lsp_message<W: Write>(writer: &mut W, msg: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(msg)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(&body)?;
    writer.flush()
}

pub fn read_lsp_message<R: BufRead>(reader: &mut R) -> std::io::Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut header_line = String::new();
    loop {
        header_line.clear();
        let n = reader.read_line(&mut header_line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = header_line.trim();
        if trimmed.is_empty() {
            if content_length.is_some() {
                break;
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
            && let Ok(len) = v.trim().parse::<usize>()
        {
            content_length = Some(len);
        }
    }
    let len = content_length.unwrap_or(0);
    if len == 0 || len > 32 * 1024 * 1024 {
        return Ok(None);
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    let val: Value = serde_json::from_slice(&buf)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    Ok(Some(val))
}

fn handle_incoming_message(
    msg: Value,
    pending: &Arc<Mutex<HashMap<u64, PendingRequest>>>,
    writer_tx: &Sender<Value>,
    proxy: &EventLoopProxy<UserEvent>,
    language: &str,
    server_name: &str,
) {
    // 1. Server-initiated notifications (e.g. publishDiagnostics)
    if let Some(method) = msg.get("method").and_then(Value::as_str) {
        if method == "textDocument/publishDiagnostics"
            && let Some(params) = msg.get("params")
            && let Some(uri) = params.get("uri").and_then(Value::as_str)
            && let Some(path) = uri_to_path(uri)
        {
            let items = parse_diagnostics(params.get("diagnostics"));
            let _ = proxy.send_event(UserEvent::IdeLsp(LspEvent::Diagnostics { path, items }));
        } else if let Some(id) = msg.get("id") {
            // Reply with empty ok to server requests like workspace/configuration or client/registerCapability.
            let _ = writer_tx.send(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": Value::Null,
            }));
        }
        return;
    }

    // 2. Responses to client requests
    let Some(id) = msg.get("id").and_then(Value::as_u64) else {
        return;
    };
    let req = pending.lock().ok().and_then(|mut guard| guard.remove(&id));
    let Some(req) = req else {
        return;
    };
    let result = msg.get("result");

    match req {
        PendingRequest::Initialize => {
            let _ = writer_tx.send(json!({
                "jsonrpc": "2.0",
                "method": "initialized",
                "params": {},
            }));
            let _ = proxy.send_event(UserEvent::IdeLsp(LspEvent::ServerStarted {
                language: language.to_owned(),
                server_name: server_name.to_owned(),
            }));
        }
        PendingRequest::Definition {
            request_id,
            origin_path,
            origin_row,
            origin_col,
        } => {
            let locations = parse_locations(result);
            let _ = proxy.send_event(UserEvent::IdeLsp(LspEvent::Definition {
                request_id,
                origin_path,
                origin_row,
                origin_col,
                locations,
            }));
        }
        PendingRequest::References { request_id, symbol } => {
            let locations = parse_locations(result);
            let _ = proxy.send_event(UserEvent::IdeLsp(LspEvent::References {
                request_id,
                symbol,
                locations,
            }));
        }
        PendingRequest::Hover {
            request_id,
            path,
            row,
            col,
        } => {
            let text = parse_hover(result);
            let _ = proxy.send_event(UserEvent::IdeLsp(LspEvent::Hover {
                request_id,
                path,
                row,
                col,
                text,
            }));
        }
        PendingRequest::Completion {
            request_id,
            path,
            row,
            col,
        } => {
            let items = parse_completions(result);
            let _ = proxy.send_event(UserEvent::IdeLsp(LspEvent::Completion {
                request_id,
                path,
                row,
                col,
                items,
            }));
        }
        PendingRequest::Rename { request_id } => {
            let edits = parse_workspace_edit(result);
            let _ = proxy.send_event(UserEvent::IdeLsp(LspEvent::Rename { request_id, edits }));
        }
        PendingRequest::DocumentSymbols { request_id, path } => {
            let symbols = parse_document_symbols(result);
            let _ = proxy.send_event(UserEvent::IdeLsp(LspEvent::DocumentSymbols {
                request_id,
                path,
                symbols,
            }));
        }
    }
}

pub fn parse_diagnostics(raw: Option<&Value>) -> Vec<LspDiagnostic> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len().min(200));
    for item in arr.iter().take(200) {
        let Some(range) = item.get("range") else {
            continue;
        };
        let row = range
            .pointer("/start/line")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let col_start = range
            .pointer("/start/character")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let end_line = range
            .pointer("/end/line")
            .and_then(Value::as_u64)
            .unwrap_or(row as u64) as usize;
        let col_end = if end_line == row {
            range
                .pointer("/end/character")
                .and_then(Value::as_u64)
                .unwrap_or((col_start + 1) as u64) as usize
        } else {
            col_start + 1
        };
        let severity = match item.get("severity").and_then(Value::as_u64).unwrap_or(1) {
            1 => DiagnosticSeverity::Error,
            2 => DiagnosticSeverity::Warning,
            3 => DiagnosticSeverity::Info,
            _ => DiagnosticSeverity::Hint,
        };
        let message = item
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("")
            .to_owned();
        let source = item
            .get("source")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        out.push(LspDiagnostic {
            severity,
            row,
            col_start,
            col_end: col_end.max(col_start + 1),
            message,
            source,
        });
    }
    out
}

pub fn parse_locations(raw: Option<&Value>) -> Vec<LspLocation> {
    let Some(val) = raw else {
        return Vec::new();
    };
    let items: Vec<&Value> = if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if val.is_object() {
        vec![val]
    } else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.into_iter().take(100) {
        let uri = item
            .get("uri")
            .or_else(|| item.get("targetUri"))
            .and_then(Value::as_str);
        let range = item
            .get("range")
            .or_else(|| item.get("targetSelectionRange"))
            .or_else(|| item.get("targetRange"));
        if let (Some(uri), Some(range)) = (uri, range)
            && let Some(path) = uri_to_path(uri)
        {
            let row = range
                .pointer("/start/line")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let col = range
                .pointer("/start/character")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            out.push(LspLocation { path, row, col });
        }
    }
    out
}

pub fn parse_hover(raw: Option<&Value>) -> Option<String> {
    let contents = raw?.get("contents")?;
    if let Some(s) = contents.as_str() {
        return (!s.trim().is_empty()).then(|| s.trim().to_owned());
    }
    if let Some(v) = contents.get("value").and_then(Value::as_str) {
        return (!v.trim().is_empty()).then(|| v.trim().to_owned());
    }
    if let Some(arr) = contents.as_array() {
        let joined: Vec<&str> = arr
            .iter()
            .filter_map(|el| {
                el.as_str()
                    .or_else(|| el.get("value").and_then(Value::as_str))
            })
            .filter(|s| !s.trim().is_empty())
            .collect();
        if !joined.is_empty() {
            return Some(joined.join("\n"));
        }
    }
    None
}

pub fn parse_completions(raw: Option<&Value>) -> Vec<LspCompletionItem> {
    let Some(val) = raw else {
        return Vec::new();
    };
    let arr = val
        .as_array()
        .or_else(|| val.get("items").and_then(Value::as_array));
    let Some(arr) = arr else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter().take(40) {
        let Some(label) = item.get("label").and_then(Value::as_str) else {
            continue;
        };
        let insert_text = item
            .get("insertText")
            .and_then(Value::as_str)
            .unwrap_or(label)
            .to_owned();
        let detail = item
            .get("detail")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let kind_badge = match item.get("kind").and_then(Value::as_u64).unwrap_or(0) {
            2 | 3 => "fn",
            5 | 10 => "field",
            6 => "var",
            7 | 22 => "class",
            8 => "iface",
            9 => "mod",
            13 | 20 => "enum",
            14 => "kw",
            15 => "snip",
            _ => "sym",
        };
        out.push(LspCompletionItem {
            label: label.to_owned(),
            insert_text,
            detail,
            kind_badge,
        });
    }
    out
}

pub fn parse_workspace_edit(raw: Option<&Value>) -> LspWorkspaceEdit {
    let mut out = LspWorkspaceEdit::default();
    let Some(val) = raw else {
        return out;
    };
    if let Some(changes) = val.get("changes").and_then(Value::as_object) {
        for (uri, arr) in changes {
            if let Some(path) = uri_to_path(uri)
                && let Some(edits) = arr.as_array()
            {
                let parsed = parse_text_edits(edits);
                if !parsed.is_empty() {
                    out.changes.entry(path).or_default().extend(parsed);
                }
            }
        }
    }
    if let Some(doc_changes) = val.get("documentChanges").and_then(Value::as_array) {
        for entry in doc_changes {
            if let Some(uri) = entry.pointer("/textDocument/uri").and_then(Value::as_str)
                && let Some(path) = uri_to_path(uri)
                && let Some(edits) = entry.get("edits").and_then(Value::as_array)
            {
                let parsed = parse_text_edits(edits);
                if !parsed.is_empty() {
                    out.changes.entry(path).or_default().extend(parsed);
                }
            }
        }
    }
    out
}

fn parse_text_edits(arr: &[Value]) -> Vec<LspTextEdit> {
    let mut out = Vec::new();
    for item in arr {
        let Some(range) = item.get("range") else {
            continue;
        };
        let Some(new_text) = item.get("newText").and_then(Value::as_str) else {
            continue;
        };
        out.push(LspTextEdit {
            start_row: range
                .pointer("/start/line")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
            start_col: range
                .pointer("/start/character")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
            end_row: range
                .pointer("/end/line")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
            end_col: range
                .pointer("/end/character")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
            new_text: new_text.to_owned(),
        });
    }
    out
}

pub fn parse_document_symbols(raw: Option<&Value>) -> Vec<DocumentSymbol> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_doc_symbols(arr, None, &mut out);
    out
}

fn collect_doc_symbols(arr: &[Value], container: Option<&str>, out: &mut Vec<DocumentSymbol>) {
    for item in arr {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let kind = match item.get("kind").and_then(Value::as_u64).unwrap_or(0) {
            2..=4 => DefinitionKind::Module,
            5 | 23 => DefinitionKind::Class,
            6 => DefinitionKind::Method,
            7 | 8 => DefinitionKind::Field,
            10 => DefinitionKind::Enum,
            11 => DefinitionKind::Interface,
            12 | 9 => DefinitionKind::Function,
            13 | 14 => DefinitionKind::Variable,
            _ => DefinitionKind::TypeAlias,
        };
        let range = item
            .get("selectionRange")
            .or_else(|| item.get("range"))
            .or_else(|| item.pointer("/location/range"));
        let row = range
            .and_then(|r| r.pointer("/start/line"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let col = range
            .and_then(|r| r.pointer("/start/character"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let own_container = item
            .get("containerName")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or_else(|| container.map(ToOwned::to_owned));
        let detail = item
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let preview = if detail.is_empty() {
            name.to_owned()
        } else {
            format!("{name}  {detail}")
        };
        out.push(DocumentSymbol {
            name: name.to_owned(),
            kind,
            row,
            col,
            container: own_container,
            preview,
        });
        if let Some(children) = item.get("children").and_then(Value::as_array) {
            collect_doc_symbols(children, Some(name), out);
        }
    }
}

/// Convert a filesystem path to a `file://` URI suitable for LSP requests.
pub fn path_to_uri(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let encoded = percent_encode_uri_path(&raw);
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

/// Convert a `file://` URI returned by an LSP server back to a local `PathBuf`.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let stripped = uri.strip_prefix("file://")?;
    let decoded = percent_decode(stripped);
    #[cfg(windows)]
    {
        // Strip leading `/` before Windows drive letters like `/C:/Users/...`
        let trimmed =
            if decoded.len() >= 3 && decoded.starts_with('/') && decoded.as_bytes()[2] == b':' {
                &decoded[1..]
            } else {
                &decoded
            };
        Some(PathBuf::from(trimmed.replace('/', "\\")))
    }
    #[cfg(not(windows))]
    {
        Some(PathBuf::from(decoded))
    }
}

fn percent_encode_uri_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Apply LSP `TextEdit`s to a lines vector (sorted reverse so offsets stay valid).
pub fn apply_text_edits_to_lines(lines: &mut Vec<String>, edits: &[LspTextEdit]) -> usize {
    let mut sorted = edits.to_vec();
    sorted.sort_by_key(|a| std::cmp::Reverse((a.start_row, a.start_col)));
    let mut count = 0usize;
    for edit in sorted {
        if edit.start_row >= lines.len() {
            continue;
        }
        let end_row = edit.end_row.min(lines.len().saturating_sub(1));
        let start_byte =
            crate::editor::Editor::char_to_byte(&lines[edit.start_row], edit.start_col);
        let end_byte = crate::editor::Editor::char_to_byte(&lines[end_row], edit.end_col);
        let tail = lines[end_row][end_byte..].to_owned();
        lines[edit.start_row].truncate(start_byte);
        if edit.start_row < end_row {
            lines.drain((edit.start_row + 1)..=end_row);
        }
        let repl = edit.new_text.replace("\r\n", "\n");
        if let Some((first, rest)) = repl.split_once('\n') {
            lines[edit.start_row].push_str(first);
            let mut extra: Vec<String> = rest.split('\n').map(ToOwned::to_owned).collect();
            if let Some(last) = extra.last_mut() {
                last.push_str(&tail);
            }
            lines.splice((edit.start_row + 1)..(edit.start_row + 1), extra);
        } else {
            lines[edit.start_row].push_str(&repl);
            lines[edit.start_row].push_str(&tail);
        }
        count += 1;
    }
    count
}

#[cfg(test)]
#[path = "../tests/ide_lsp.rs"]
mod tests;
