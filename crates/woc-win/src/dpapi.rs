// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! DPAPI wrappers (CryptProtectData / CryptUnprotectData).
use anyhow::{Context, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN,
    CRYPT_INTEGER_BLOB,
};

fn blob(d: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: d.len() as u32,
        pbData: d.as_ptr() as *mut u8,
    }
}

/// Copy a DPAPI-allocated output blob, zero it, and LocalFree it.
fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if out.pbData.is_null() {
        return Vec::new();
    }
    // SAFETY: DPAPI returned a LocalAlloc'd buffer of cbData bytes that we now own.
    let v = unsafe {
        let s = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let v = s.to_vec();
        s.fill(0);
        LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        v
    };
    v
}

pub fn protect(data: &[u8], entropy: &[u8], machine_scope: bool) -> Result<Vec<u8>> {
    let input = blob(data);
    let ent = blob(entropy);
    let mut out = CRYPT_INTEGER_BLOB::default();
    let flags = CRYPTPROTECT_UI_FORBIDDEN
        | if machine_scope {
            CRYPTPROTECT_LOCAL_MACHINE
        } else {
            0
        };
    // SAFETY: blobs point to live slices for the duration of the call; out is a valid out-param.
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            Some(&ent),
            None,
            None,
            flags,
            &mut out,
        )
    }
    .context("CryptProtectData failed")?;
    Ok(take(out))
}

pub fn unprotect(blob_in: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    let input = blob(blob_in);
    let ent = blob(entropy);
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: as in `protect`.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&ent),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    }
    .context("CryptUnprotectData failed")?;
    Ok(take(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_user_and_machine() {
        for machine in [false, true] {
            let b = protect(b"secret-bytes", b"ent", machine).unwrap();
            assert_ne!(b, b"secret-bytes");
            assert_eq!(unprotect(&b, b"ent").unwrap(), b"secret-bytes");
        }
    }

    #[test]
    fn wrong_entropy_fails() {
        let b = protect(b"x", b"right", false).unwrap();
        assert!(unprotect(&b, b"wrong").is_err());
    }
}
