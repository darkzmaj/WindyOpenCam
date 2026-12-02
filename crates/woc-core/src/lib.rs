// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Platform-independent, unit-testable policy logic. No I/O, no OS calls
//! (except the OS CSPRNG via `getrandom`).

pub mod auth;
pub mod calibration;
pub mod config;
pub mod identity;
pub mod launch;
pub mod presence;
pub mod recovery;
pub mod secrets;
pub mod totp;

/// Lowercase hex encoding (no dependency for a few lines).
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Strict lowercase/uppercase hex decoding.
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}
