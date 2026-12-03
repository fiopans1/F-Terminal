use std::path::PathBuf;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

/// How the working directory should be handed to the shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CwdMode {
    /// The shell understands the platform-native path.
    Native,
    /// Start through wsl.exe, optionally in a specific distribution.
    #[cfg_attr(not(windows), allow(dead_code))]
    Wsl { distro: Option<String> },
}

/// One launchable shell profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalProfile {
    pub id: String,
    pub name: String,
    /// Compact badge shown in the sidebar picker.
    pub short: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd_mode: CwdMode,
}

/// All detected shells plus the one used by default.
#[derive(Clone, Debug)]
pub struct ShellCatalog {
    pub profiles: Vec<TerminalProfile>,
    pub default_id: String,
}

impl ShellCatalog {
    pub fn detect(preferred: Option<&str>) -> Self {
        let mut profiles = Vec::new();

        #[cfg(unix)]
        unix::detect(&mut profiles, preferred);
        #[cfg(windows)]
        windows::detect(&mut profiles, preferred);
        #[cfg(not(any(unix, windows)))]
        {
            let _ = preferred;
            profiles.push(fallback_profile());
        }

        if profiles.is_empty() {
            profiles.push(fallback_profile());
        }

        if let Some(preferred) = preferred
            && let Some(index) = profiles.iter().position(|profile| {
                profile.id == preferred
                    || profile.name.eq_ignore_ascii_case(preferred)
                    || profile.short.eq_ignore_ascii_case(preferred)
                    || profile
                        .program
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| {
                            name.eq_ignore_ascii_case(preferred)
                                || name
                                    .strip_suffix(".exe")
                                    .is_some_and(|stem| stem.eq_ignore_ascii_case(preferred))
                        })
            })
        {
            let profile = profiles.remove(index);
            profiles.insert(0, profile);
        }

        let default_id = profiles[0].id.clone();
        Self {
            profiles,
            default_id,
        }
    }

    pub fn get(&self, id: &str) -> Option<&TerminalProfile> {
        self.profiles.iter().find(|profile| profile.id == id)
    }

    pub fn restore_profile(&mut self, id: &str) -> bool {
        if self.get(id).is_some() {
            return true;
        }
        // A named WSL profile can be launched before the distro list arrives.
        let Some(distro) = id
            .strip_prefix("windows:wsl:")
            .filter(|name| !name.is_empty())
        else {
            return false;
        };
        let Some(base) = self.get("windows:wsl") else {
            return false;
        };
        self.profiles.push(base.wsl_distro(distro));
        true
    }

    /// Add profiles discovered after startup (for example WSL distributions),
    /// preserving the current default profile. Returns how many were added.
    pub fn merge_profiles(&mut self, profiles: Vec<TerminalProfile>) -> usize {
        let mut added = 0;
        for profile in profiles {
            if self
                .profiles
                .iter()
                .all(|existing| existing.id != profile.id)
            {
                self.profiles.push(profile);
                added += 1;
            }
        }
        added
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.profiles.iter().position(|profile| profile.id == id)
    }

    pub fn default_profile(&self) -> &TerminalProfile {
        self.get(&self.default_id)
            .unwrap_or_else(|| &self.profiles[0])
    }
}

impl TerminalProfile {
    fn wsl_distro(&self, distro: &str) -> Self {
        Self {
            id: format!("windows:wsl:{distro}"),
            name: format!("{distro} (WSL)"),
            short: self.short.clone(),
            program: self.program.clone(),
            args: vec!["-d".to_owned(), distro.to_owned()],
            env: self.env.clone(),
            cwd_mode: CwdMode::Wsl {
                distro: Some(distro.to_owned()),
            },
        }
    }
}

/// Detect shell profiles that are too slow to enumerate during startup.
///
/// On Windows this queries WSL for its installed distributions. The call can
/// take seconds, so callers must run it on a worker thread.
#[cfg(windows)]
pub fn detect_extra_profiles() -> Vec<TerminalProfile> {
    windows::wsl_profiles()
}

/// Translate a Windows path into the Linux path expected by `wsl.exe --cd`.
pub fn wsl_directory(path: &std::path::Path) -> Option<String> {
    #[cfg(windows)]
    {
        let value = path.to_string_lossy();
        for prefix in [r"\\wsl$\", r"\\wsl.localhost\"] {
            if let Some(rest) = value.strip_prefix(prefix) {
                let (_distro, linux) = rest.split_once('\\')?;
                return Some(format!("/{}", linux.replace('\\', "/")));
            }
        }
        path.is_absolute().then(|| value.into_owned())
    }

    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

fn fallback_profile() -> TerminalProfile {
    #[cfg(windows)]
    let program = PathBuf::from("cmd.exe");
    #[cfg(not(windows))]
    let program = PathBuf::from("/bin/sh");

    TerminalProfile {
        id: "fallback".to_owned(),
        name: "Shell".to_owned(),
        short: "sh".to_owned(),
        program,
        args: Vec::new(),
        env: Vec::new(),
        cwd_mode: CwdMode::Native,
    }
}
