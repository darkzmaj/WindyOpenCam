// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Minimal size-capped text log. Only states, reasons and scalar scores are
//! ever logged: never frames, embeddings, secrets or TOTP codes.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_BYTES: u64 = 1024 * 1024;

pub struct Logger {
    path: Option<PathBuf>,
    echo: bool,
    lock: Mutex<()>,
}

impl Logger {
    pub fn new(path: Option<PathBuf>, echo: bool) -> Self {
        Self {
            path,
            echo,
            lock: Mutex::new(()),
        }
    }

    pub fn log(&self, msg: &str) {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let line = format!("{ts} {msg}\n");
        if self.echo {
            print!("{line}");
        }
        let Some(p) = &self.path else { return };
        let _g = self.lock.lock();
        if fs::metadata(p)
            .map(|m| m.len() > MAX_BYTES)
            .unwrap_or(false)
        {
            let _ = fs::rename(p, p.with_extension("log.1"));
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
            let _ = f.write_all(line.as_bytes());
        }
    }
}
