// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Startup application definitions and launch planning.
//!
//! Apps are launched by the per-user agent with the user's own token, so the
//! launcher cannot raise privileges. The list itself is admin-protected.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    /// Once per logon session (default).
    #[default]
    Logon,
    /// Also on every unlock.
    EveryUnlock,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct StartupApp {
    pub name: String,
    pub path: PathBuf,
    pub args: Vec<String>,
    pub working_dir: Option<PathBuf>,
    pub enabled: bool,
    /// Lower runs first; ties keep list order.
    pub order: i32,
    pub delay_ms: u64,
    pub minimized: bool,
    pub skip_if_running: bool,
    pub trigger: Trigger,
}

impl Default for StartupApp {
    fn default() -> Self {
        Self {
            name: String::new(),
            path: PathBuf::new(),
            args: vec![],
            working_dir: None,
            enabled: true,
            order: 0,
            delay_ms: 0,
            minimized: false,
            skip_if_running: true,
            trigger: Trigger::Logon,
        }
    }
}

fn is_drive_absolute(p: &Path) -> bool {
    // Reject UNC/device paths (\\server\..., \\?\...) to avoid launching from
    // network shares or namespace tricks; require "C:\..." form.
    let s = p.to_string_lossy();
    let b = s.as_bytes();
    b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

impl StartupApp {
    pub fn validate(&self) -> Result<(), String> {
        if self.name.is_empty() || self.name.len() > 128 || self.name.chars().any(char::is_control)
        {
            return Err("name must be 1..=128 printable chars".into());
        }
        let s = self.path.to_string_lossy();
        if !is_drive_absolute(&self.path) || s.len() > 1024 || s.contains('\0') || s.contains("..")
        {
            return Err("path must be an absolute local path without '..'".into());
        }
        if !s.to_ascii_lowercase().ends_with(".exe") {
            return Err("only .exe targets are allowed (no scripts, shortcuts or URLs)".into());
        }
        if self.args.len() > 64 || self.args.iter().any(|a| a.len() > 2048 || a.contains('\0')) {
            return Err("too many or too long arguments".into());
        }
        if let Some(w) = &self.working_dir {
            if !is_drive_absolute(w) || w.to_string_lossy().contains('\0') {
                return Err("working_dir must be an absolute local path".into());
            }
        }
        if self.delay_ms > 600_000 {
            return Err("delay_ms must be <= 600000".into());
        }
        Ok(())
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .replace('/', "\\")
        .eq_ignore_ascii_case(&b.to_string_lossy().replace('/', "\\"))
}

/// Indices of apps to launch now, in launch order.
/// - `trigger`: the event that happened (logon or unlock).
/// - `launched`: per-index flags of apps already launched this logon session.
/// - `running`: image paths of currently running processes (for duplicates).
pub fn plan(
    apps: &[StartupApp],
    trigger: Trigger,
    launched: &[bool],
    running: &[PathBuf],
) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..apps.len())
        .filter(|&i| {
            let a = &apps[i];
            let already = launched.get(i).copied().unwrap_or(false);
            let wanted = match trigger {
                Trigger::Logon => !already,
                Trigger::EveryUnlock => a.trigger == Trigger::EveryUnlock || !already,
            };
            a.enabled
                && wanted
                && a.validate().is_ok()
                && !(a.skip_if_running && running.iter().any(|r| same_path(r, &a.path)))
        })
        .collect();
    idx.sort_by_key(|&i| (apps[i].order, i));
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, path: &str, order: i32) -> StartupApp {
        StartupApp {
            name: name.into(),
            path: path.into(),
            order,
            ..Default::default()
        }
    }

    #[test]
    fn validation_rejects_dangerous_targets() {
        assert!(app("a", r"C:\Tools\a.exe", 0).validate().is_ok());
        for bad in [
            r"a.exe",
            r"\\server\share\a.exe",
            r"\\?\C:\a.exe",
            r"C:\Tools\..\Windows\cmd.exe",
            r"C:\x\run.bat",
            r"C:\x\y.lnk",
            "https://x/y.exe",
        ] {
            assert!(app("a", bad, 0).validate().is_err(), "{bad}");
        }
        assert!(app("", r"C:\a.exe", 0).validate().is_err());
    }

    #[test]
    fn ordering_once_per_session_and_duplicates() {
        let mut apps = vec![
            app("b", r"C:\b.exe", 2),
            app("a", r"C:\a.exe", 1),
            app("c", r"C:\c.exe", 1),
        ];
        apps[2].trigger = Trigger::EveryUnlock;
        assert_eq!(plan(&apps, Trigger::Logon, &[], &[]), vec![1, 2, 0]);
        // After logon all launched: unlock re-launches only EveryUnlock apps.
        assert_eq!(plan(&apps, Trigger::EveryUnlock, &[true; 3], &[]), vec![2]);
        assert!(plan(&apps, Trigger::Logon, &[true; 3], &[]).is_empty());
        // Already running (case-insensitive) is skipped.
        assert_eq!(
            plan(&apps, Trigger::Logon, &[], &[PathBuf::from(r"c:\A.EXE")]),
            vec![2, 0]
        );
        apps[0].enabled = false;
        assert_eq!(plan(&apps, Trigger::Logon, &[], &[]), vec![1, 2]);
    }
}
