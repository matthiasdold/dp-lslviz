//! `settings.yaml`: per-machine settings (UI.md §5.1). For now: the
//! default workspace, the recent workspaces and the theme.
//!
//! It lives in the OS config folder (`dirs::config_dir`):
//! `~/.config/dp-lslviz/` on Linux, `%APPDATA%\dp-lslviz\` on Windows,
//! `~/Library/Application Support/dp-lslviz/` on macOS. It is read once at
//! start and written (off the UI thread) when something in it changes.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::theme::ThemeChoice;

/// Recent workspaces kept.
const RECENT_MAX: usize = 8;

const HEADER: &str = "# dp-lslviz settings for this machine. Written by dp-lslviz.\n";

/// `#[derive(Serialize, Deserialize)]` generates the code that turns the
/// struct into YAML and back, field by field (like a Python dataclass with
/// pydantic). `#[serde(default)]`: a missing field takes its default, so an
/// older or hand-trimmed file still loads.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Settings {
    /// Opened at start when no `--workspace` is given.
    pub default_workspace: Option<PathBuf>,
    /// Most recent first.
    pub recent_workspaces: Vec<PathBuf>,
    pub theme: ThemeName,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeName {
    #[default]
    FollowOs,
    Dark,
    Light,
}

/// `From` is Rust's conversion trait: implementing `From<A> for B` gives
/// `B::from(a)` and `a.into()` (like a converting constructor in Python).
impl From<ThemeChoice> for ThemeName {
    fn from(t: ThemeChoice) -> ThemeName {
        match t {
            ThemeChoice::FollowOs => ThemeName::FollowOs,
            ThemeChoice::Dark => ThemeName::Dark,
            ThemeChoice::Light => ThemeName::Light,
        }
    }
}

impl From<ThemeName> for ThemeChoice {
    fn from(t: ThemeName) -> ThemeChoice {
        match t {
            ThemeName::FollowOs => ThemeChoice::FollowOs,
            ThemeName::Dark => ThemeChoice::Dark,
            ThemeName::Light => ThemeChoice::Light,
        }
    }
}

impl Settings {
    /// Puts `path` first in the recent workspaces.
    pub fn remember(&mut self, path: &Path) {
        self.recent_workspaces.retain(|p| p != path);
        self.recent_workspaces.insert(0, path.to_path_buf());
        self.recent_workspaces.truncate(RECENT_MAX);
    }

    pub fn to_yaml(&self) -> Result<String, String> {
        yaml_serde::to_string(self)
            .map(|s| format!("{HEADER}{s}"))
            .map_err(|e| e.to_string())
    }

    pub fn from_yaml(text: &str) -> Result<Settings, String> {
        yaml_serde::from_str(text).map_err(|e| e.to_string())
    }
}

/// Where `settings.yaml` lives, if the OS has a config folder.
pub fn path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("dp-lslviz").join("settings.yaml"))
}

/// The settings at start: from the file, or defaults. Also returns where
/// to save them: `None` if there is no config folder, or if the file is
/// broken (it is then left untouched, and the error is returned).
pub fn load() -> (Settings, Option<PathBuf>, Option<String>) {
    let Some(path) = path() else {
        return (Settings::default(), None, None);
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => match Settings::from_yaml(&text) {
            Ok(s) => (s, Some(path), None),
            Err(e) => {
                let msg = format!("{} is not valid, so it isn't changed: {e}", path.display());
                log::warn!("{msg}");
                (Settings::default(), None, Some(msg))
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            (Settings::default(), Some(path), None)
        }
        Err(e) => {
            let msg = format!("cannot read {}: {e}", path.display());
            log::warn!("{msg}");
            (Settings::default(), None, Some(msg))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_tolerate_missing_fields() {
        let mut s = Settings::default();
        s.remember(Path::new("/a.workspace.yaml"));
        s.remember(Path::new("/b.workspace.yaml"));
        s.remember(Path::new("/a.workspace.yaml"));
        assert_eq!(
            s.recent_workspaces,
            [
                PathBuf::from("/a.workspace.yaml"),
                PathBuf::from("/b.workspace.yaml")
            ]
        );
        s.theme = ThemeName::Dark;
        let text = s.to_yaml().expect("serialize");
        assert!(text.starts_with('#'));
        assert_eq!(Settings::from_yaml(&text).expect("parse"), s);
        let partial = Settings::from_yaml("theme: light\n").expect("partial file");
        assert_eq!(partial.theme, ThemeName::Light);
        assert!(partial.recent_workspaces.is_empty());
        for _ in 0..20 {
            s.remember(&PathBuf::from(format!(
                "/{}.yaml",
                s.recent_workspaces.len()
            )));
        }
        assert_eq!(s.recent_workspaces.len(), RECENT_MAX);
    }
}
