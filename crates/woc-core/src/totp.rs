// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! RFC 6238 TOTP (HMAC-SHA1, 6 digits, 30 s) with replay prevention and
//! persistent rate limiting. TOTP is a second factor only: the admin tool
//! additionally requires an elevated Windows administrator token.

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use subtle::ConstantTimeEq;

pub const PERIOD: u64 = 30;
pub const DIGITS: u32 = 6;
pub const SECRET_LEN: usize = 20;
const FAIL_WINDOW_S: u64 = 15 * 60;
const FREE_FAILURES: usize = 5;
const MAX_LOCKOUT_S: u64 = 3600;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct TotpState {
    /// Highest time step ever accepted; codes at or below it are replays.
    pub last_step: u64,
    /// Unix timestamps of recent failures (pruned to the window).
    pub failures: Vec<u64>,
    pub locked_until: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TotpError {
    Malformed,
    Invalid,
    Replay,
    RateLimited { retry_after_s: u64 },
}

impl std::fmt::Display for TotpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TotpError::Malformed => write!(f, "code must be 6 digits"),
            TotpError::Invalid => write!(f, "invalid code"),
            TotpError::Replay => write!(f, "code already used"),
            TotpError::RateLimited { retry_after_s } => {
                write!(f, "too many failures; retry in {retry_after_s} s")
            }
        }
    }
}

pub fn hotp(secret: &[u8], counter: u64) -> u32 {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(&counter.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let off = (h[19] & 0x0f) as usize;
    let bin = u32::from_be_bytes([h[off] & 0x7f, h[off + 1], h[off + 2], h[off + 3]]);
    bin % 10u32.pow(DIGITS)
}

pub fn generate_secret() -> [u8; SECRET_LEN] {
    let mut s = [0u8; SECRET_LEN];
    getrandom::getrandom(&mut s).expect("OS CSPRNG available");
    s
}

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32 without padding.
pub fn base32(data: &[u8]) -> String {
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for &b in data {
        buf = (buf << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            out.push(B32[((buf >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
        buf &= 0xff; // keep only unconsumed bits (bits < 8 here)
    }
    if bits > 0 {
        out.push(B32[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// `otpauth://` provisioning URI for authenticator apps (shown once, locally).
pub fn provisioning_uri(secret: &[u8], account: &str) -> String {
    let acct: String = account
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    format!("otpauth://totp/WindyOpenCam:{acct}?secret={}&issuer=WindyOpenCam&algorithm=SHA1&digits=6&period=30", base32(secret))
}

/// Verifies a code at `now` (unix seconds), accepting one step of clock skew.
/// Mutates `state`; the caller must persist it whether or not this succeeds.
pub fn verify(secret: &[u8], code: &str, now: u64, state: &mut TotpState) -> Result<(), TotpError> {
    state
        .failures
        .retain(|&f| now.saturating_sub(f) < FAIL_WINDOW_S && f <= now);
    if now < state.locked_until {
        return Err(TotpError::RateLimited {
            retry_after_s: state.locked_until - now,
        });
    }
    let code = code.trim();
    if code.len() != DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(fail(state, now, TotpError::Malformed));
    }
    let want: u32 = code.parse().map_err(|_| TotpError::Malformed)?;
    let step = now / PERIOD;
    let mut matched = None;
    // Check every candidate (no early exit) to keep timing uniform.
    for s in step.saturating_sub(1)..=step + 1 {
        if bool::from(hotp(secret, s).to_be_bytes().ct_eq(&want.to_be_bytes())) {
            matched = Some(s);
        }
    }
    match matched {
        Some(s) if s <= state.last_step => Err(fail(state, now, TotpError::Replay)),
        Some(s) => {
            state.last_step = s;
            state.failures.clear();
            Ok(())
        }
        None => Err(fail(state, now, TotpError::Invalid)),
    }
}

fn fail(state: &mut TotpState, now: u64, e: TotpError) -> TotpError {
    record_failure(state, now);
    e
}

/// Records a failed second-factor attempt (TOTP or recovery code) and applies
/// the exponential lockout. Shared so both factors use one rate limit.
pub fn record_failure(state: &mut TotpState, now: u64) {
    state
        .failures
        .retain(|&f| now.saturating_sub(f) < FAIL_WINDOW_S && f <= now);
    state.failures.push(now);
    let n = state.failures.len();
    if n >= FREE_FAILURES {
        let exp = (n - FREE_FAILURES).min(10) as u32;
        state.locked_until = now + (60u64 << exp).min(MAX_LOCKOUT_S);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 6238 Appendix B (SHA1 seed "12345678901234567890"), last 6 digits.
    #[test]
    fn rfc6238_vectors() {
        let k = b"12345678901234567890";
        for (t, code) in [
            (59u64, 287082u32),
            (1111111109, 81804),
            (1111111111, 50471),
            (1234567890, 5924),
            (2000000000, 279037),
        ] {
            assert_eq!(hotp(k, t / 30), code, "t={t}");
        }
    }

    #[test]
    fn base32_rfc4648() {
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32(b"f"), "MY");
        assert_eq!(base32(&[0xff; 20]).len(), 32);
    }

    #[test]
    fn accepts_once_then_rejects_replay() {
        let k = b"12345678901234567890";
        let mut st = TotpState::default();
        let now = 1_700_000_000;
        let code = format!("{:06}", hotp(k, now / 30));
        assert_eq!(verify(k, &code, now, &mut st), Ok(()));
        assert_eq!(verify(k, &code, now + 1, &mut st), Err(TotpError::Replay));
        let old = format!("{:06}", hotp(k, now / 30 - 1));
        assert_eq!(verify(k, &old, now + 2, &mut st), Err(TotpError::Replay));
    }

    #[test]
    fn skew_window_is_one_step() {
        let k = b"12345678901234567890";
        let now = 1_700_000_000;
        let mut st = TotpState::default();
        assert!(verify(k, &format!("{:06}", hotp(k, now / 30 + 1)), now, &mut st).is_ok());
        let mut st = TotpState::default();
        assert_eq!(
            verify(k, &format!("{:06}", hotp(k, now / 30 + 2)), now, &mut st),
            Err(TotpError::Invalid)
        );
    }

    #[test]
    fn rate_limits_and_rejects_malformed() {
        let k = b"12345678901234567890";
        let now = 1_700_000_000;
        let mut st = TotpState::default();
        assert_eq!(verify(k, "12a456", now, &mut st), Err(TotpError::Malformed));
        for _ in 0..4 {
            let _ = verify(k, "000000", now, &mut st);
        }
        let good = format!("{:06}", hotp(k, now / 30));
        assert!(matches!(
            verify(k, &good, now, &mut st),
            Err(TotpError::RateLimited { .. })
        ));
        let later = format!("{:06}", hotp(k, (now + 61) / 30));
        assert_eq!(verify(k, &later, now + 61, &mut st), Ok(()));
    }
}
