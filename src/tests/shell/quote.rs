use std::path::{Path, PathBuf};

use super::*;
use crate::shell::{CwdMode, ShellKind, TerminalProfile, windows_path_to_wsl, wsl_path_to_windows};

fn profile(id: &str, program: &str, cwd_mode: CwdMode) -> TerminalProfile {
    TerminalProfile {
        id: id.to_owned(),
        name: id.to_owned(),
        short: id.to_owned(),
        program: PathBuf::from(program),
        args: Vec::new(),
        env: Vec::new(),
        cwd_mode,
    }
}

#[test]
fn quotes_posix_and_fish_paths() {
    let bash = profile("unix:/bin/bash", "/bin/bash", CwdMode::Native);
    assert_eq!(
        format_dropped_path(Path::new("/tmp/simple.rs"), &bash),
        "/tmp/simple.rs "
    );
    assert_eq!(
        format_dropped_path(Path::new("/tmp/my file's.txt"), &bash),
        "'/tmp/my file'\\''s.txt' "
    );

    let fish = profile("unix:/usr/bin/fish", "/usr/bin/fish", CwdMode::Native);
    assert_eq!(
        format_dropped_path(Path::new(r"/tmp/a'b\c.txt"), &fish),
        r"'/tmp/a\'b\\c.txt' "
    );
}

#[test]
fn quotes_powershell_and_cmd_paths() {
    let pwsh = profile("windows:pwsh", "pwsh.exe", CwdMode::Native);
    assert_eq!(
        format_dropped_path(Path::new(r"C:\Users\dev\a.rs"), &pwsh),
        r"C:\Users\dev\a.rs "
    );
    assert_eq!(
        format_dropped_path(Path::new(r"C:\Users\O'Brien\My Project\a.rs"), &pwsh),
        r"'C:\Users\O''Brien\My Project\a.rs' "
    );

    let cmd = profile("windows:cmd", "cmd.exe", CwdMode::Native);
    assert_eq!(
        format_dropped_path(Path::new(r"C:\My Docs\a&b.txt"), &cmd),
        "\"C:\\My Docs\\a&b.txt\" "
    );
    assert_eq!(
        format_dropped_path(Path::new(r"C:\My Docs\"), &cmd),
        "\"C:\\My Docs\" "
    );
}

#[test]
fn translates_wsl_git_bash_and_cygwin_paths() {
    let wsl = profile(
        "windows:wsl:Ubuntu",
        "wsl.exe",
        CwdMode::Wsl {
            distro: Some("Ubuntu".to_owned()),
        },
    );
    assert_eq!(wsl.shell_kind(), ShellKind::Wsl);
    assert_eq!(
        format_dropped_path(Path::new(r"C:\Users\Me\My Repo\main.rs"), &wsl),
        "'/mnt/c/Users/Me/My Repo/main.rs' "
    );
    assert_eq!(
        format_dropped_path(Path::new(r"\\wsl.localhost\Ubuntu\home\me\app.rs"), &wsl),
        "/home/me/app.rs "
    );

    let git_bash = profile("windows:git-bash", "bash.exe", CwdMode::Native);
    assert_eq!(
        format_dropped_path(Path::new(r"D:\Work\app.rs"), &git_bash),
        "/d/Work/app.rs "
    );

    let cygwin = profile("windows:cygwin", "bash.exe", CwdMode::Native);
    assert_eq!(
        format_dropped_path(Path::new(r"D:\Work\app.rs"), &cygwin),
        "/cygdrive/d/Work/app.rs "
    );
}

#[test]
fn converts_wsl_paths_in_both_directions() {
    assert_eq!(
        windows_path_to_wsl(Path::new(r"C:\Projects\F-Terminal")),
        "/mnt/c/Projects/F-Terminal"
    );
    assert_eq!(
        windows_path_to_wsl(Path::new(r"\\wsl$\Debian\etc\hosts")),
        "/etc/hosts"
    );
    assert_eq!(
        wsl_path_to_windows("/mnt/c/Projects/F-Terminal", None),
        Some(PathBuf::from(r"C:\Projects\F-Terminal"))
    );
    assert_eq!(
        wsl_path_to_windows("/home/me/app.rs", Some("Ubuntu")),
        Some(PathBuf::from(r"\\wsl.localhost\Ubuntu\home\me\app.rs"))
    );
    assert_eq!(wsl_path_to_windows("/home/me/app.rs", None), None);
}
