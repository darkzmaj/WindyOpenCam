// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Single-use recovery codes (80 bits each). Only SHA-256 digests are stored;
//! the plaintext is shown once to the user at generation time.

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub const COUNT: usize = 10;

fn normalise(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn digest(code: &str) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"WindyOpenCam recovery v1\0")
        .chain_update(normalise(code))
        .finalize()
        .into()
}

/// Returns (plaintext codes for display, digests to store).
pub fn generate() -> (Vec<String>, Vec<[u8; 32]>) {
    let mut codes = Vec::with_capacity(COUNT);
    for _ in 0..COUNT {
        let mut b = [0u8; 10];
        getrandom::getrandom(&mut b).expect("OS CSPRNG available");
        let s = crate::totp::base32(&b); // 16 chars
        codes.push(format!(
            "{}-{}-{}-{}",
            &s[0..4],
            &s[4..8],
            &s[8..12],
            &s[12..16]
        ));
    }
    let digests = codes.iter().map(|c| digest(c)).collect();
    (codes, digests)
}

/// Consumes a matching code. Returns true if one was found and removed.
pub fn consume(stored: &mut Vec<[u8; 32]>, code: &str) -> bool {
    if normalise(code).len() != 16 {
        return false;
    }
    let d = digest(code);
    let mut hit = None;
    for (i, s) in stored.iter().enumerate() {
        if bool::from(s.ct_eq(&d)) {
            hit = Some(i);
        }
    }
    hit.map(|i| stored.remove(i)).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_single_use_and_format_tolerant() {
        let (codes, mut stored) = generate();
        assert_eq!(codes.len(), COUNT);
        assert!(consume(
            &mut stored,
            &codes[3].to_lowercase().replace('-', " ")
        ));
        assert!(!consume(&mut stored, &codes[3]));
        assert_eq!(stored.len(), COUNT - 1);
        assert!(!consume(&mut stored, "AAAA-AAAA-AAAA-AAAA"));
        assert!(!consume(&mut stored, ""));
    }

    #[test]
    fn codes_are_unique() {
        let (codes, _) = generate();
        let set: std::collections::HashSet<_> = codes.iter().collect();
        assert_eq!(set.len(), COUNT);
    }
}
