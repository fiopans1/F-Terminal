use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::*;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn scratch_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-explorer-ops-{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn validates_names_and_rejects_separators_or_traversal() {
    assert!(validate_entry_name("").is_err());
    assert!(validate_entry_name("   ").is_err());
    assert!(validate_entry_name(".").is_err());
    assert!(validate_entry_name("..").is_err());
    assert!(validate_entry_name("a/b").is_err());
    assert!(validate_entry_name(r"a\b").is_err());
    assert_eq!(validate_entry_name("  foo.rs ").unwrap(), "foo.rs");
}

#[test]
fn creates_renames_duplicates_and_deletes_entries() {
    let root = scratch_dir();

    let file = create_entry(&root, "demo.rs", false).unwrap();
    fs::write(&file, "fn main() {}\n").unwrap();
    assert!(create_entry(&root, "demo.rs", false).is_err());

    let dup1 = duplicate_entry(&file).unwrap();
    assert_eq!(dup1.file_name().unwrap(), "demo copy.rs");
    assert_eq!(fs::read_to_string(&dup1).unwrap(), "fn main() {}\n");

    let dup2 = duplicate_entry(&file).unwrap();
    assert_eq!(dup2.file_name().unwrap(), "demo copy 2.rs");

    let renamed = rename_entry(&file, "renamed.rs").unwrap();
    assert_eq!(renamed.file_name().unwrap(), "renamed.rs");
    assert!(!file.exists());
    assert!(renamed.exists());

    // Case-only rename should succeed even on Windows/macOS.
    let recased = rename_entry(&renamed, "Renamed.rs").unwrap();
    assert!(recased.exists());

    assert_eq!(display_relative_path(&dup1, &root), "demo copy.rs");
    assert!(delete_entry(&root, &root).is_err());

    delete_entry(&dup1, &root).unwrap();
    assert!(!dup1.exists());

    let folder = create_entry(&root, "sub", true).unwrap();
    create_entry(&folder, "inner.txt", false).unwrap();
    let folder_copy = duplicate_entry(&folder).unwrap();
    assert!(folder_copy.join("inner.txt").is_file());

    delete_entry(&folder_copy, &root).unwrap();
    assert!(!folder_copy.exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn remaps_paths_inside_renamed_directories() {
    let old_dir = PathBuf::from("/repo/old");
    let new_dir = PathBuf::from("/repo/new");
    let file = PathBuf::from("/repo/old/nested/lib.rs");
    assert_eq!(
        remap_path_after_rename(&file, &old_dir, &new_dir),
        Some(PathBuf::from("/repo/new/nested/lib.rs"))
    );
    assert_eq!(
        remap_path_after_rename(&PathBuf::from("/repo/other/a.rs"), &old_dir, &new_dir),
        None
    );
}
