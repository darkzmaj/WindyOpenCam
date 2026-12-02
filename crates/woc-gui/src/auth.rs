// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Second-factor gate and first-time setup, mirroring `woc-admin`.
//! Codes are never logged or persisted; only rate-limit/replay state is.

use anyhow::{bail, Context, Result};
use std::time::{SystemTime, UNIX_EPOCH};
use woc_core::config::Config;
use woc_core::secrets::{AdminSecrets, ServiceSecrets};
use woc_core::{hex, recovery, totp, unhex};
use woc_service::store;

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Verifies a TOTP (6 chars) or recovery code against `a`, updating its
/// replay/rate-limit state. `Ok(Some(n))` = recovery code used, `n` left.
/// The caller must persist `a` after every call, success or not.
pub fn check_code(a: &mut AdminSecrets, input: &str, now: u64) -> Result<Option<usize>, String> {
    let input = input.trim();
    if input.len() == 6 {
        let secret = unhex(&a.totp_secret_hex).ok_or("corrupt TOTP secret")?;
        totp::verify(&secret, input, now, &mut a.totp_state)
            .map(|_| None)
            .map_err(|e| e.to_string())
    } else {
        if now < a.totp_state.locked_until {
            return Err("too many failures; try again later".into());
        }
        let mut digests: Vec<[u8; 32]> = a
            .recovery_digests
            .iter()
            .filter_map(|h| unhex(h).and_then(|v| v.try_into().ok()))
            .collect();
        let hit = recovery::consume(&mut digests, input);
        a.recovery_digests = digests.iter().map(|d| hex(d)).collect();
        if hit {
            Ok(Some(a.recovery_digests.len()))
        } else {
            totp::record_failure(&mut a.totp_state, now);
            Err("authentication failed".into())
        }
    }
}

/// Loads the admin store, checks the code and persists the new state.
pub fn login(input: &str) -> Result<Option<usize>, String> {
    let mut a = store::load_admin_secrets()
        .map_err(|e| format!("{e:#}"))?
        .ok_or("not set up")?;
    let r = check_code(&mut a, input, now_unix());
    store::save_admin_secrets(&a).map_err(|e| format!("could not save auth state: {e:#}"))?;
    r
}

/// A freshly generated TOTP secret awaiting confirmation.
pub struct PendingSetup {
    pub secret: [u8; totp::SECRET_LEN],
    pub uri: String,
    pub key: String,
}

impl Drop for PendingSetup {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.secret.zeroize();
        self.uri.zeroize();
        self.key.zeroize();
    }
}

impl PendingSetup {
    pub fn new() -> Self {
        let secret = totp::generate_secret();
        Self {
            uri: totp::provisioning_uri(&secret, "admin"),
            key: totp::base32(&secret),
            secret,
        }
    }
}

/// Checks the confirmation code without writing anything.
pub fn confirm_code(p: &PendingSetup, code: &str, now: u64) -> Result<totp::TotpState, String> {
    let mut st = totp::TotpState::default();
    totp::verify(&p.secret, code.trim(), now, &mut st).map_err(|e| e.to_string())?;
    Ok(st)
}

/// Writes all stores exactly like `woc-admin setup` (fresh default config
/// with the console user as owner). Returns the recovery codes (shown once)
/// and the owner account name, if known.
pub fn write_setup(p: &PendingSetup, st: totp::TotpState) -> Result<(Vec<String>, Option<String>)> {
    if store::load_admin_secrets()?.is_some() {
        bail!("already set up");
    }
    store::ensure_dirs()?;
    let mut a = AdminSecrets::default();
    a.version = 1;
    a.totp_secret_hex = hex(&p.secret);
    a.totp_state = st;
    let (codes, digests) = recovery::generate();
    a.recovery_digests = digests.iter().map(|d| hex(d)).collect();
    store::save_admin_secrets(&a)?;
    let mut s: ServiceSecrets = store::load_service_secrets()?.unwrap_or_default();
    if s.config_mac_key_hex.is_empty() {
        s.version = 1;
        s.config_mac_key_hex = store::new_mac_key_hex();
        store::save_service_secrets(&s)?;
    }
    // Always start from defaults: never sign a config that existed before setup.
    let mut cfg = Config::default();
    let console = woc_win::session::active_console_session_id();
    cfg.owner_sid = woc_win::session::session_user_sid(console).ok().flatten();
    let user = woc_win::session::session_user(console).ok().flatten();
    let key = unhex(&s.config_mac_key_hex).context("corrupt config MAC key")?;
    store::save_config(&cfg, &key)?;
    Ok((codes, user))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admin(secret: &[u8], codes: &[&str]) -> AdminSecrets {
        let mut a = AdminSecrets::default();
        a.totp_secret_hex = hex(secret);
        a.recovery_digests = codes.iter().map(|c| hex(&recovery::digest(c))).collect();
        a
    }

    #[test]
    fn totp_and_replay() {
        let secret = [7u8; 20];
        let mut a = admin(&secret, &[]);
        let now = 1_700_000_000u64;
        let code = format!("{:06}", totp::hotp(&secret, now / totp::PERIOD));
        assert_eq!(check_code(&mut a, &code, now), Ok(None));
        // Same code again is a replay.
        assert!(check_code(&mut a, &code, now).is_err());
        assert!(check_code(&mut a, "000000", now + 90).is_err());
    }

    #[test]
    fn recovery_single_use_and_lockout() {
        let mut a = admin(&[1u8; 20], &["abcd-efgh-ijkl-mnop"]);
        let now = 1_700_000_000;
        assert!(check_code(&mut a, "aaaa-aaaa-aaaa-aaaa", now).is_err());
        assert_eq!(check_code(&mut a, "abcd-efgh-ijkl-mnop", now), Ok(Some(0)));
        assert!(check_code(&mut a, "abcd-efgh-ijkl-mnop", now).is_err());
        for _ in 0..20 {
            let _ = check_code(&mut a, "bbbb-bbbb-bbbb-bbbb", now);
        }
        assert!(a.totp_state.locked_until > now);
        assert!(check_code(&mut a, "abcd-efgh-ijkl-mnop", now)
            .unwrap_err()
            .contains("later"));
    }

    #[test]
    fn setup_confirmation() {
        let p = PendingSetup::new();
        let now = 1_700_000_000u64;
        let good = format!("{:06}", totp::hotp(&p.secret, now / totp::PERIOD));
        assert!(confirm_code(&p, &good, now).is_ok());
        assert!(confirm_code(&p, "12ab", now).is_err());
    }
}
