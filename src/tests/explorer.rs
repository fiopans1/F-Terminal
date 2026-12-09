use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn scratch_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-explorer-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn lists_directories_first_and_expands_them() {
    let root = scratch_dir();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("README.md"), "hello").unwrap();
    fs::write(root.join("src").join("main.rs"), "fn main() {}").unwrap();

    let mut explorer = FileExplorer::new(root.clone());
    assert_eq!(explorer.rows.len(), 2);
    assert!(explorer.rows[0].is_dir);
    assert_eq!(explorer.rows[0].name, "src");
    assert_eq!(explorer.rows[1].name, "README.md");

    explorer.toggle(&root.join("src"));
    assert_eq!(explorer.rows.len(), 3);
    assert_eq!(explorer.rows[1].name, "main.rs");
    assert_eq!(explorer.rows[1].depth, 1);

    explorer.toggle(&root.join("src"));
    assert_eq!(explorer.rows.len(), 2);

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn sorts_names_case_insensitively_with_directories_first() {
    let root = scratch_dir();
    fs::create_dir(root.join("zFolder")).unwrap();
    fs::create_dir(root.join("BFolder")).unwrap();
    fs::write(root.join("a.txt"), b"").unwrap();
    fs::write(root.join("C.txt"), b"").unwrap();

    let explorer = FileExplorer::new(root.clone());
    let names: Vec<_> = explorer.rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["BFolder", "zFolder", "a.txt", "C.txt"]);

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn expands_deeply_nested_directories_past_previous_depth_cap() {
    let root = scratch_dir();
    let segments = [
        "src", "main", "java", "com", "acme", "platform", "billing", "domain", "service", "impl",
        "v2", "internal", "handlers",
    ];
    let mut current = root.clone();
    let mut dirs = Vec::new();
    for seg in segments {
        current = current.join(seg);
        fs::create_dir(&current).unwrap();
        dirs.push(current.clone());
    }
    let leaf = current.join("InvoiceService.java");
    fs::write(&leaf, "class InvoiceService {}").unwrap();

    let mut explorer = FileExplorer::new(root.clone());
    for dir in &dirs {
        explorer.toggle_expanded(dir);
    }
    explorer.rebuild();

    let leaf_row = explorer
        .rows
        .iter()
        .find(|row| row.name == "InvoiceService.java")
        .expect("deep Java leaf file should render");
    assert_eq!(leaf_row.depth, segments.len());
    assert_eq!(explorer.rows.len(), segments.len() + 1);

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn lists_more_than_800_rows_in_large_directories() {
    let root = scratch_dir();
    let dir = root.join("many");
    fs::create_dir(&dir).unwrap();
    for i in 0..900 {
        fs::write(dir.join(format!("file_{i:04}.txt")), b"").unwrap();
    }

    let mut explorer = FileExplorer::new(root.clone());
    explorer.toggle(&dir);
    assert_eq!(explorer.rows.len(), 901);

    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn stops_recursion_on_cyclic_directory_symlinks() {
    let root = scratch_dir();
    let sub = root.join("sub");
    fs::create_dir(&sub).unwrap();
    let loop_link = sub.join("loop");
    std::os::unix::fs::symlink(&root, &loop_link).unwrap();

    let mut explorer = FileExplorer::new(root.clone());
    explorer.toggle_expanded(&sub);
    explorer.toggle_expanded(&loop_link);
    explorer.rebuild();

    // `sub` and `loop` appear, but expanding `loop` does not recurse back into `root`.
    assert_eq!(explorer.rows.len(), 2);

    fs::remove_dir_all(root).unwrap();
}
