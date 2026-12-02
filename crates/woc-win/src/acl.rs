// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! Service SID derivation and file ACL helpers (SDDL based).
use crate::{wide, wide_path};
use anyhow::{anyhow, bail, Context, Result};
use sha1::{Digest, Sha1};
use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::os::windows::io::FromRawHandle;
use std::path::Path;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW,
    SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    GetSecurityDescriptorDacl, LookupAccountNameW, ACL, DACL_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    SID_NAME_USE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, DeleteFileW, MoveFileExW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE,
    FILE_SHARE_NONE, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

/// LocalAlloc'd pointer freed on drop.
struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: pointer came from a Win32 API documented to require LocalFree.
            unsafe { LocalFree(Some(HLOCAL(self.0))) };
        }
    }
}

pub(crate) fn sid_to_string(sid: PSID) -> Result<String> {
    let mut p = PWSTR::null();
    // SAFETY: sid is a valid SID; p receives a LocalAlloc'd string.
    unsafe { ConvertSidToStringSidW(sid, &mut p) }.context("ConvertSidToStringSid")?;
    let _g = Local(p.0 as *mut c_void);
    // SAFETY: p is a valid NUL-terminated wide string.
    Ok(unsafe { p.to_string() }?)
}

/// S-1-5-80-<5 LE dwords of SHA1(UPPERCASE UTF-16LE name)>.
pub fn compute_service_sid(name: &str) -> String {
    let mut bytes = Vec::new();
    for u in name.to_uppercase().encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let h = Sha1::digest(&bytes);
    let mut s = String::from("S-1-5-80");
    for c in h.chunks_exact(4) {
        s.push_str(&format!(
            "-{}",
            u32::from_le_bytes([c[0], c[1], c[2], c[3]])
        ));
    }
    s
}

fn lookup_sid(account: &str) -> Result<String> {
    let name = wide(account);
    let (mut sid_len, mut dom_len) = (0u32, 0u32);
    let mut usage = SID_NAME_USE(0);
    // SAFETY: size-query call; null buffers with zero lengths are permitted.
    let _ = unsafe {
        LookupAccountNameW(
            PCWSTR::null(),
            PCWSTR(name.as_ptr()),
            None,
            &mut sid_len,
            None,
            &mut dom_len,
            &mut usage,
        )
    };
    if sid_len == 0 {
        bail!("account not found: {account}");
    }
    let mut sid = vec![0u8; sid_len as usize];
    let mut dom = vec![0u16; dom_len.max(1) as usize];
    // SAFETY: buffers sized per the first call.
    unsafe {
        LookupAccountNameW(
            PCWSTR::null(),
            PCWSTR(name.as_ptr()),
            Some(PSID(sid.as_mut_ptr() as *mut c_void)),
            &mut sid_len,
            Some(PWSTR(dom.as_mut_ptr())),
            &mut dom_len,
            &mut usage,
        )
    }
    .context("LookupAccountName")?;
    sid_to_string(PSID(sid.as_mut_ptr() as *mut c_void))
}

/// SID string of `NT SERVICE\<name>`. Uses LookupAccountName, falling back to
/// the SHA1 computation (e.g. before the service is installed).
pub fn service_sid_string(name: &str) -> Result<String> {
    Ok(lookup_sid(&format!("NT SERVICE\\{name}")).unwrap_or_else(|_| compute_service_sid(name)))
}

/// Parsed SDDL -> security descriptor (freed on drop).
struct Sd(Local);
impl Sd {
    fn parse(sddl: &str) -> Result<Self> {
        let w = wide(sddl);
        let mut psd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: w is NUL-terminated; psd receives a LocalAlloc'd descriptor.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(w.as_ptr()),
                SDDL_REVISION_1,
                &mut psd,
                None,
            )
        }
        .context("invalid SDDL")?;
        Ok(Sd(Local(psd.0)))
    }
    fn psd(&self) -> PSECURITY_DESCRIPTOR {
        PSECURITY_DESCRIPTOR(self.0 .0)
    }
}

/// Replace the file's DACL with the SDDL's DACL, marked protected (no inheritance).
pub fn set_file_sddl(path: &Path, sddl: &str) -> Result<()> {
    let sd = Sd::parse(sddl)?;
    let (mut present, mut defaulted) = (windows::core::BOOL(0), windows::core::BOOL(0));
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: sd is a valid descriptor; out-params are valid.
    unsafe { GetSecurityDescriptorDacl(sd.psd(), &mut present, &mut dacl, &mut defaulted) }
        .context("GetSecurityDescriptorDacl")?;
    if !present.as_bool() {
        bail!("SDDL has no DACL");
    }
    let p = wide_path(path);
    // SAFETY: p is NUL-terminated; dacl points into sd which outlives the call.
    let rc = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(p.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(dacl),
            None,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(anyhow!("SetNamedSecurityInfo failed: {rc:?}"));
    }
    Ok(())
}

/// DACL of the file as an SDDL string.
pub fn get_file_sddl(path: &Path) -> Result<String> {
    let p = wide_path(path);
    let mut psd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: p NUL-terminated; psd receives a LocalAlloc'd descriptor.
    let rc = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(p.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut psd,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(anyhow!("GetNamedSecurityInfo failed: {rc:?}"));
    }
    let _g = Local(psd.0);
    let mut s = PWSTR::null();
    // SAFETY: psd valid; s receives a LocalAlloc'd string.
    unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            psd,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut s,
            None,
        )
    }
    .context("ConvertSecurityDescriptorToStringSecurityDescriptor")?;
    let _g2 = Local(s.0 as *mut c_void);
    // SAFETY: s is NUL-terminated.
    Ok(unsafe { s.to_string() }?)
}

/// SID of a local or domain account name (e.g. `MACHINE\user`).
pub fn account_sid(account: &str) -> Result<String> {
    lookup_sid(account)
}

/// Owner SID of a file or directory.
pub fn get_file_owner(path: &Path) -> Result<String> {
    use windows::Win32::Security::OWNER_SECURITY_INFORMATION;
    let p = wide_path(path);
    let mut owner = PSID::default();
    let mut psd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: p NUL-terminated; owner points into psd, freed by the guard after use.
    let rc = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(p.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            &mut psd,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(anyhow!("GetNamedSecurityInfo(owner) failed: {rc:?}"));
    }
    let _g = Local(psd.0);
    sid_to_string(owner)
}

/// Sets the owner of a file or directory (requires the SID to be an owner-capable
/// group of the caller, e.g. Administrators in an elevated token).
pub fn set_file_owner(path: &Path, sid: &str) -> Result<()> {
    use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows::Win32::Security::OWNER_SECURITY_INFORMATION;
    let w = wide(sid);
    let mut psid = PSID::default();
    // SAFETY: w NUL-terminated; psid receives a LocalAlloc'd SID freed by the guard.
    unsafe { ConvertStringSidToSidW(PCWSTR(w.as_ptr()), &mut psid) }.context("invalid SID")?;
    let _g = Local(psid.0);
    let p = wide_path(path);
    // SAFETY: p NUL-terminated; psid valid for the call.
    let rc = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(p.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(psid),
            None,
            None,
            None,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(anyhow!("SetNamedSecurityInfo(owner) failed: {rc:?}"));
    }
    Ok(())
}

/// Write via a same-directory temp file created with the SDDL's security, then
/// atomically replace `path`.
pub fn write_file_atomic_with_sddl(path: &Path, bytes: &[u8], sddl: &str) -> Result<()> {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let sd = Sd::parse(sddl)?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0 .0,
        bInheritHandle: false.into(),
    };
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("path has no file name"))?
        .to_string_lossy();
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{name}.{}.{n}.tmp", std::process::id()));
    let tw = wide_path(&tmp);
    // SAFETY: tw NUL-terminated; sa and its descriptor live across the call.
    let h = unsafe {
        CreateFileW(
            PCWSTR(tw.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            Some(&sa),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .context("CreateFileW (temp)")?;
    // SAFETY: h is a fresh valid file handle; File takes ownership and closes it.
    let mut f = unsafe { File::from_raw_handle(h.0) };
    let cleanup = |e: anyhow::Error| {
        // SAFETY: tw is NUL-terminated.
        let _ = unsafe { DeleteFileW(PCWSTR(tw.as_ptr())) };
        e
    };
    f.write_all(bytes)
        .and_then(|_| f.sync_all())
        .map_err(|e| cleanup(e.into()))?;
    drop(f);
    let pw = wide_path(path);
    // SAFETY: both paths NUL-terminated.
    unsafe {
        MoveFileExW(
            PCWSTR(tw.as_ptr()),
            PCWSTR(pw.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| cleanup(anyhow::Error::new(e).context("MoveFileExW")))?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const TI: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

    #[test]
    fn sid_derivation_matches_known() {
        assert_eq!(compute_service_sid("TrustedInstaller"), TI);
        assert_eq!(compute_service_sid("trustedinstaller"), TI);
    }

    #[test]
    fn lookup_matches_computation() {
        assert_eq!(service_sid_string("TrustedInstaller").unwrap(), TI);
    }

    #[test]
    fn uninstalled_service_falls_back() {
        let s = service_sid_string("WindyOpenCamNotInstalledXyz").unwrap();
        assert_eq!(s, compute_service_sid("WindyOpenCamNotInstalledXyz"));
    }

    /// SDDL granting SYSTEM and the current user.
    pub(crate) fn user_sddl() -> String {
        format!(
            "D:P(A;;FA;;;SY)(A;;FA;;;{})",
            crate::session::current_user_sid().unwrap()
        )
    }

    #[test]
    fn owner_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let me = crate::session::current_user_sid().unwrap();
        assert_eq!(get_file_owner(d.path()).unwrap(), me);
        set_file_owner(d.path(), &me).unwrap();
        // A normal user cannot hand ownership to LocalSystem.
        assert!(
            set_file_owner(d.path(), "S-1-5-18").is_err() || crate::session::is_elevated().unwrap()
        );
    }

    #[test]
    fn atomic_write_and_readback() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.bin");
        let sddl = user_sddl();
        write_file_atomic_with_sddl(&f, b"one", &sddl).unwrap();
        write_file_atomic_with_sddl(&f, b"two", &sddl).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"two");
        let got = get_file_sddl(&f).unwrap();
        assert!(got.starts_with("D:P"), "{got}");
        assert!(got.contains("(A;;FA;;;SY)"), "{got}");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "temp left behind"
        );
        set_file_sddl(&f, &sddl).unwrap();
        assert!(get_file_sddl(&f).unwrap().starts_with("D:P"));
    }
}
