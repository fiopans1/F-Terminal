use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "f-terminal-sym-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        path
    }

    fn files(&self, rels: &[&str]) -> Vec<String> {
        rels.iter().map(|s| (*s).to_owned()).collect()
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn lines_of(content: &str) -> Vec<String> {
    content.lines().map(ToOwned::to_owned).collect()
}

fn col_of(lines: &[String], row: usize, needle: &str) -> usize {
    let byte = lines[row]
        .find(needle)
        .unwrap_or_else(|| panic!("'{needle}' not found in line {row}: {}", lines[row]));
    lines[row][..byte].chars().count()
}

fn resolve(
    ws: &TempWorkspace,
    path: &Path,
    content: &str,
    row: usize,
    col: usize,
    workspace_files: Vec<String>,
) -> (String, DefinitionLookup) {
    resolve_definition(&ResolveRequest {
        root: ws.root.clone(),
        path: path.to_path_buf(),
        row,
        col,
        allow_trailing_cursor: false,
        lines: lines_of(content),
        workspace_files,
        open_buffers: HashMap::new(),
    })
}

#[test]
fn hover_skips_keywords_comments_and_plain_strings() {
    let java_path = Path::new("App.java");
    let java_lines = lines_of(
        "public class App {\n    // UserService comment\n    String s = \"UserService\";\n    UserService svc;\n}\n",
    );
    // `public` keyword -> None
    assert_eq!(hover_symbol_at(java_path, &java_lines, 0, 1), None);
    // Comment -> None
    assert_eq!(
        hover_symbol_at(
            java_path,
            &java_lines,
            1,
            col_of(&java_lines, 1, "UserService")
        ),
        None
    );
    // String literal -> None
    assert_eq!(
        hover_symbol_at(
            java_path,
            &java_lines,
            2,
            col_of(&java_lines, 2, "UserService")
        ),
        None
    );
    // Real identifier -> Some
    let hovered = hover_symbol_at(
        java_path,
        &java_lines,
        3,
        col_of(&java_lines, 3, "UserService"),
    )
    .expect("type identifier should be hoverable");
    assert_eq!(hovered.label, "UserService");
    assert_eq!(hovered.col_start, 4);
    assert_eq!(hovered.col_end, 15);
}

#[test]
fn js_template_literal_allows_interpolated_expressions_and_skips_literal_text() {
    let path = Path::new("view.ts");
    let lines = lines_of("const msg = `hello world ${formatName(user)}`;\n");
    // Literal word inside backticks -> None
    assert_eq!(
        hover_symbol_at(path, &lines, 0, col_of(&lines, 0, "hello")),
        None
    );
    // Function inside `${...}` -> Some
    let hovered = hover_symbol_at(path, &lines, 0, col_of(&lines, 0, "formatName"))
        .expect("interpolated identifier should be hoverable");
    assert_eq!(hovered.label, "formatName");
}

#[test]
fn java_resolves_imports_receiver_fields_inheritance_and_static_imports() {
    let ws = TempWorkspace::new("java");
    let repo_src = r#"package com.acme.repo;

public interface UserRepository {
    String findById(String id);
}
"#;
    let other_repo_src = r#"package com.acme.other;

public class OrderRepository {
    public String findById(String id) {
        return id;
    }
}
"#;
    let base_src = r#"package com.acme.service;

public class BaseService {
    protected void audit(String msg) {}
}
"#;
    let strings_src = r#"package com.acme.util;

public final class Strings {
    public static String normalize(String s) {
        return s.trim();
    }
}
"#;
    let status_src = r#"package com.acme.service;

public enum Status {
    ACTIVE,
    DISABLED;
}
"#;
    let service_src = r#"package com.acme.service;

import com.acme.repo.UserRepository;
import static com.acme.util.Strings.normalize;

public class UserService extends BaseService {
    private final UserRepository repo;

    public UserService(UserRepository repo) {
        this.repo = repo;
    }

    @Override
    public String load(String id) {
        Status st = Status.ACTIVE;
        this.audit(normalize(id));
        return repo.findById(id);
    }
}
"#;

    let repo_p = ws.write("src/main/java/com/acme/repo/UserRepository.java", repo_src);
    ws.write(
        "src/main/java/com/acme/other/OrderRepository.java",
        other_repo_src,
    );
    let base_p = ws.write("src/main/java/com/acme/service/BaseService.java", base_src);
    let strings_p = ws.write("src/main/java/com/acme/util/Strings.java", strings_src);
    let status_p = ws.write("src/main/java/com/acme/service/Status.java", status_src);
    let service_p = ws.write(
        "src/main/java/com/acme/service/UserService.java",
        service_src,
    );

    let files = ws.files(&[
        "src/main/java/com/acme/repo/UserRepository.java",
        "src/main/java/com/acme/other/OrderRepository.java",
        "src/main/java/com/acme/service/BaseService.java",
        "src/main/java/com/acme/util/Strings.java",
        "src/main/java/com/acme/service/Status.java",
        "src/main/java/com/acme/service/UserService.java",
    ]);
    let lines = lines_of(service_src);

    // 1. Clicking `repo.findById(id)` infers `repo: UserRepository` and jumps directly
    //    to `UserRepository.findById` (ignoring `OrderRepository.findById`).
    let (_, res) = resolve(
        &ws,
        &service_p,
        service_src,
        16,
        col_of(&lines, 16, "findById"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, repo_p);
            assert_eq!(def.row, 3);
            assert_eq!(def.kind, DefinitionKind::Method);
        }
        other => panic!("expected direct Jump to UserRepository.findById, got {other:?}"),
    }

    // 2. Clicking `this.audit(...)` follows `extends BaseService` -> `BaseService.audit`.
    let (_, res) = resolve(
        &ws,
        &service_p,
        service_src,
        15,
        col_of(&lines, 15, "audit"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, base_p);
            assert_eq!(def.row, 3);
        }
        other => panic!("expected Jump to BaseService.audit, got {other:?}"),
    }

    // 3. Static import `normalize(id)` -> `Strings.normalize`.
    let (_, res) = resolve(
        &ws,
        &service_p,
        service_src,
        15,
        col_of(&lines, 15, "normalize"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, strings_p);
            assert_eq!(def.row, 3);
        }
        other => panic!("expected Jump to Strings.normalize, got {other:?}"),
    }

    // 4. Same-package enum constant `Status.ACTIVE` -> `Status.java` line 3.
    let (_, res) = resolve(
        &ws,
        &service_p,
        service_src,
        14,
        col_of(&lines, 14, "ACTIVE"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, status_p);
            assert_eq!(def.row, 3);
            assert_eq!(def.kind, DefinitionKind::Field);
        }
        other => panic!("expected Jump to Status.ACTIVE, got {other:?}"),
    }

    // 5. Same-package type `Status` -> `enum Status`.
    let (_, res) = resolve(
        &ws,
        &service_p,
        service_src,
        14,
        col_of(&lines, 14, "Status"),
        files,
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, status_p);
            assert_eq!(def.row, 2);
            assert_eq!(def.kind, DefinitionKind::Enum);
        }
        other => panic!("expected Jump to enum Status, got {other:?}"),
    }
}

#[test]
fn js_and_ts_resolve_imports_aliases_barrels_methods_and_module_paths() {
    let ws = TempWorkspace::new("js");
    let button_src = r#"export class Button {
    renderLabel() {
        return "ok";
    }
}
"#;
    let barrel_src = "export { Button } from './Button';\n";
    let auth_src = r#"export const verifyToken = (token: string) => token.length > 0;

export default class AuthClient {
    login(user: string) {
        return verifyToken(user);
    }
}
"#;
    let app_src = r#"import Auth, { verifyToken as checkTok } from './auth.js';
import { Button } from './components';

const api = {
    fetchUsers() {
        return [];
    },
};

export function run() {
    const client = new Auth();
    client.login('alice');
    checkTok('abc');
    const btn = new Button();
    btn.renderLabel();
    return api.fetchUsers();
}
"#;

    let button_p = ws.write("src/components/Button.tsx", button_src);
    ws.write("src/components/index.ts", barrel_src);
    let auth_p = ws.write("src/auth.ts", auth_src);
    let app_p = ws.write("src/app.ts", app_src);

    let files = ws.files(&[
        "src/components/Button.tsx",
        "src/components/index.ts",
        "src/auth.ts",
        "src/app.ts",
    ]);
    let lines = lines_of(app_src);

    // 1. Aliased named import `checkTok` across `.js` -> `.ts` ESM specifier -> `verifyToken`.
    let (_, res) = resolve(
        &ws,
        &app_p,
        app_src,
        12,
        col_of(&lines, 12, "checkTok"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, auth_p);
            assert_eq!(def.row, 0);
            assert_eq!(def.kind, DefinitionKind::Function);
        }
        other => panic!("expected Jump to verifyToken, got {other:?}"),
    }

    // 2. Default import `Auth` -> `export default class AuthClient`.
    let (_, res) = resolve(
        &ws,
        &app_p,
        app_src,
        10,
        col_of(&lines, 10, "Auth"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, auth_p);
            assert_eq!(def.row, 2);
            assert_eq!(def.kind, DefinitionKind::Class);
        }
        other => panic!("expected Jump to AuthClient, got {other:?}"),
    }

    // 2b. Method on aliased default-imported class (`const client = new Auth(); client.login()`).
    let (_, res) = resolve(
        &ws,
        &app_p,
        app_src,
        11,
        col_of(&lines, 11, "login"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, auth_p);
            assert_eq!(def.row, 3);
            assert_eq!(def.kind, DefinitionKind::Method);
        }
        other => panic!("expected Jump to AuthClient.login, got {other:?}"),
    }

    // 3. Barrel re-export `Button` (`./components` -> `./components/index.ts` -> `./Button.tsx`).
    let (_, res) = resolve(
        &ws,
        &app_p,
        app_src,
        13,
        col_of(&lines, 13, "Button"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, button_p);
            assert_eq!(def.row, 0);
            assert_eq!(def.kind, DefinitionKind::Class);
        }
        other => panic!("expected Jump through barrel to Button.tsx, got {other:?}"),
    }

    // 4. Inferred receiver method through barrel (`btn = new Button(); btn.renderLabel()`).
    let (_, res) = resolve(
        &ws,
        &app_p,
        app_src,
        14,
        col_of(&lines, 14, "renderLabel"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, button_p);
            assert_eq!(def.row, 1);
            assert_eq!(def.kind, DefinitionKind::Method);
        }
        other => panic!("expected Jump to Button.renderLabel, got {other:?}"),
    }

    // 5. Same-file object literal method `api.fetchUsers()`.
    let (_, res) = resolve(
        &ws,
        &app_p,
        app_src,
        15,
        col_of(&lines, 15, "fetchUsers"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, app_p);
            assert_eq!(def.row, 4);
            assert_eq!(def.kind, DefinitionKind::Method);
        }
        other => panic!("expected Jump to api.fetchUsers, got {other:?}"),
    }

    // 6. Direct Cmd+Click on module specifier string `'./auth.js'` -> opens `src/auth.ts`.
    let (_, res) = resolve(
        &ws,
        &app_p,
        app_src,
        0,
        col_of(&lines, 0, "./auth.js") + 2,
        files,
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, auth_p);
            assert_eq!(def.kind, DefinitionKind::Module);
        }
        other => panic!("expected Jump to auth.ts module, got {other:?}"),
    }
}

#[test]
fn python_resolves_imports_reexports_self_super_and_typed_receivers() {
    let ws = TempWorkspace::new("py");
    let init_src = "from .auth import AuthService\n";
    let base_src = r#"class BaseRepo:
    def connect(self):
        return True
"#;
    let auth_src = r#"from .base import BaseRepo

class AuthService(BaseRepo):
    """
    def verify(self):
        # docstring example must be ignored
        pass
    """
    def __init__(self):
        self.secret = "k"

    def verify(self, token: str) -> bool:
        return self._check(token)

    def _check(self, token: str) -> bool:
        self.connect()
        return bool(token)
"#;
    let main_src = r#"from app.services import AuthService

def handle(svc: AuthService):
    return svc.verify("tok")
"#;

    ws.write("app/services/__init__.py", init_src);
    let base_p = ws.write("app/services/base.py", base_src);
    let auth_p = ws.write("app/services/auth.py", auth_src);
    let main_p = ws.write("app/main.py", main_src);

    let files = ws.files(&[
        "app/services/__init__.py",
        "app/services/base.py",
        "app/services/auth.py",
        "app/main.py",
    ]);

    // 1. Package `__init__.py` re-export: `from app.services import AuthService` -> `auth.py`.
    let main_lines = lines_of(main_src);
    let (_, res) = resolve(
        &ws,
        &main_p,
        main_src,
        2,
        col_of(&main_lines, 2, "AuthService"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, auth_p);
            assert_eq!(def.row, 2);
            assert_eq!(def.kind, DefinitionKind::Class);
        }
        other => panic!("expected Jump to AuthService class, got {other:?}"),
    }

    // 2. Typed parameter `svc: AuthService` -> `svc.verify("tok")` skips docstring `def verify`
    //    and jumps directly to real `def verify` at line 11.
    let (_, res) = resolve(
        &ws,
        &main_p,
        main_src,
        3,
        col_of(&main_lines, 3, "verify"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, auth_p);
            assert_eq!(def.row, 11);
            assert_eq!(def.kind, DefinitionKind::Method);
        }
        other => panic!("expected Jump to AuthService.verify at line 11, got {other:?}"),
    }

    // 3. `self._check(token)` jumps to method inside enclosing class.
    let auth_lines = lines_of(auth_src);
    let (_, res) = resolve(
        &ws,
        &auth_p,
        auth_src,
        12,
        col_of(&auth_lines, 12, "_check"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, auth_p);
            assert_eq!(def.row, 14);
        }
        other => panic!("expected Jump to _check, got {other:?}"),
    }

    // 4. Inherited `self.connect()` resolves base class `BaseRepo.connect` via relative import.
    let (_, res) = resolve(
        &ws,
        &auth_p,
        auth_src,
        15,
        col_of(&auth_lines, 15, "connect"),
        files,
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, base_p);
            assert_eq!(def.row, 1);
        }
        other => panic!("expected Jump to BaseRepo.connect, got {other:?}"),
    }
}

#[test]
fn ambiguous_dynamic_method_returns_multiple_candidates_and_supports_unsaved_buffers() {
    let ws = TempWorkspace::new("multi");
    let a_src = "class Alpha:\n    def execute(self):\n        return 1\n";
    let b_src = "class Beta:\n    def execute(self):\n        return 2\n";
    let caller_src = "def run(worker):\n    return worker.execute()\n";

    let a_p = ws.write("alpha.py", a_src);
    let b_p = ws.write("beta.py", b_src);
    let caller_p = ws.write("caller.py", caller_src);
    let files = ws.files(&["alpha.py", "beta.py", "caller.py"]);
    let lines = lines_of(caller_src);

    let (_, res) = resolve(
        &ws,
        &caller_p,
        caller_src,
        1,
        col_of(&lines, 1, "execute"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Multiple(defs) => {
            assert_eq!(defs.len(), 2);
            let paths: Vec<PathBuf> = defs.iter().map(|d| d.path.clone()).collect();
            assert!(paths.contains(&a_p));
            assert!(paths.contains(&b_p));
        }
        other => panic!("expected Multiple candidates for ambiguous dynamic call, got {other:?}"),
    }

    // Clicking on the only definition itself returns AlreadyAtDefinition.
    let a_lines = lines_of(a_src);
    let (_, at_def) = resolve(
        &ws,
        &a_p,
        a_src,
        0,
        col_of(&a_lines, 0, "Alpha"),
        files.clone(),
    );
    assert_eq!(at_def, DefinitionLookup::AlreadyAtDefinition);

    // Unsaved open buffer introduces a new method `brand_new_fn` not yet written to disk.
    let mut open_buffers = HashMap::new();
    open_buffers.insert(
        a_p.clone(),
        lines_of("class Alpha:\n    def brand_new_fn(self):\n        return 99\n"),
    );
    let call_unsaved = "def f(x):\n    x.brand_new_fn()\n";
    let unsaved_lines = lines_of(call_unsaved);
    let (_, res) = resolve_definition(&ResolveRequest {
        root: ws.root.clone(),
        path: caller_p,
        row: 1,
        col: col_of(&unsaved_lines, 1, "brand_new_fn") + "brand_new_fn".len(),
        allow_trailing_cursor: true,
        lines: unsaved_lines,
        workspace_files: files,
        open_buffers,
    });
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, a_p);
            assert_eq!(def.row, 1);
        }
        other => {
            panic!("expected Jump to unsaved buffer method with F12 trailing cursor, got {other:?}")
        }
    }
}

#[test]
fn resolves_rust_and_go_definitions_and_extracts_document_outline() {
    let ws = TempWorkspace::new("rust-go");
    let lib_src =
        "pub struct Engine {\n    id: usize,\n}\n\nimpl Engine {\n    pub fn boot(&self) {}\n}\n";
    let main_src = "fn main() {\n    let e = Engine { id: 1 };\n    e.boot();\n}\n";
    let lib_p = ws.write("src/lib.rs", lib_src);
    let main_p = ws.write("src/main.rs", main_src);
    let files = ws.files(&["src/lib.rs", "src/main.rs"]);
    let main_lines = lines_of(main_src);

    let (_, res) = resolve(
        &ws,
        &main_p,
        main_src,
        1,
        col_of(&main_lines, 1, "Engine"),
        files.clone(),
    );
    match res {
        DefinitionLookup::Jump(def) => {
            assert_eq!(def.path, lib_p);
            assert_eq!(def.row, 0);
        }
        other => panic!("expected Jump to Rust struct Engine, got {other:?}"),
    }

    // Document outline across Rust, Go, Markdown, and TOML
    let rust_outline = crate::ide::symbols_extra::extract_document_symbols(
        Path::new("lib.rs"),
        &lines_of(lib_src),
    );
    assert!(rust_outline.iter().any(|s| s.name == "Engine"));
    assert!(rust_outline.iter().any(|s| s.name == "boot"));

    let go_lines = lines_of("package main\ntype Server struct{}\nfunc (s *Server) Run() {}\n");
    let go_outline =
        crate::ide::symbols_extra::extract_document_symbols(Path::new("main.go"), &go_lines);
    assert!(go_outline.iter().any(|s| s.name == "Server"));
    assert!(go_outline.iter().any(|s| s.name == "Run"));

    let md_lines = lines_of("# Architecture\n\n## Rendering\nText\n");
    let md_outline =
        crate::ide::symbols_extra::extract_document_symbols(Path::new("README.md"), &md_lines);
    assert_eq!(md_outline.len(), 2);
    assert_eq!(md_outline[0].name, "# Architecture");
    assert_eq!(md_outline[1].name, "## Rendering");

    let toml_lines = lines_of("[package]\nname = \"demo\"\n[dependencies]\nregex = \"1\"\n");
    let toml_outline =
        crate::ide::symbols_extra::extract_document_symbols(Path::new("Cargo.toml"), &toml_lines);
    assert_eq!(toml_outline.len(), 2);
    assert_eq!(toml_outline[0].name, "package");
}
