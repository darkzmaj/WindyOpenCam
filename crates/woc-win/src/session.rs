// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! Session / token helpers.
use crate::{acl::sid_to_string, own, raw};
use anyhow::{bail, Context, Result};
use std::ffi::c_void;
use std::os::windows::io::OwnedHandle;
use windows::core::PWSTR;
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TokenUser, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW, WTSSessionInfoEx,
    WTSINFOEXW, WTS_CURRENT_SERVER_HANDLE, WTS_SESSIONSTATE_LOCK,
};
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub fn lock_workstation() -> Result<()> {
    // SAFETY: no arguments; must be called from the interactive session.
    unsafe { LockWorkStation() }.context("LockWorkStation failed")
}

/// Session id of the physical console, or 0xFFFFFFFF if none is attached.
pub fn active_console_session_id() -> u32 {
    // SAFETY: no preconditions.
    unsafe { WTSGetActiveConsoleSessionId() }
}

pub fn is_session_locked(session_id: u32) -> Result<bool> {
    let mut buf = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: out-params are valid; buffer is freed with WTSFreeMemory below.
    unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session_id,
            WTSSessionInfoEx,
            &mut buf,
            &mut len,
        )
    }
    .context("WTSQuerySessionInformation failed")?;
    let res = if buf.is_null() || (len as usize) < std::mem::size_of::<WTSINFOEXW>() {
        None
    } else {
        // SAFETY: buffer holds a WTSINFOEXW of at least size_of bytes (checked); read unaligned to be safe.
        let info = unsafe { std::ptr::read_unaligned(buf.0 as *const WTSINFOEXW) };
        // SAFETY: Level 1 is the only defined level; union read of its flags.
        Some(unsafe { info.Data.WTSInfoExLevel1.SessionFlags } as u32)
    };
    // SAFETY: buf was allocated by WTSQuerySessionInformation.
    unsafe { WTSFreeMemory(buf.0 as *mut c_void) };
    match res {
        // Win8+: SessionFlags == WTS_SESSIONSTATE_LOCK (0) means locked, UNLOCK (1) unlocked.
        Some(f) => Ok(f == WTS_SESSIONSTATE_LOCK),
        None => bail!("unexpected WTSSessionInfoEx buffer"),
    }
}

pub(crate) fn current_process_token() -> Result<OwnedHandle> {
    let mut t = Default::default();
    // SAFETY: pseudo-handle is valid; t receives a new token handle.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t) }
        .context("OpenProcessToken")?;
    Ok(own(t))
}

/// Fetch a variable-length token information blob (8-byte aligned).
fn token_info(
    token: &OwnedHandle,
    class: windows::Win32::Security::TOKEN_INFORMATION_CLASS,
) -> Result<Vec<u64>> {
    let mut need = 0u32;
    // SAFETY: size query with null buffer.
    let _ = unsafe { GetTokenInformation(raw(token), class, None, 0, &mut need) };
    if need == 0 {
        bail!("GetTokenInformation size query failed");
    }
    let mut buf = vec![0u64; (need as usize).div_ceil(8)];
    // SAFETY: buf has at least `need` bytes.
    unsafe {
        GetTokenInformation(
            raw(token),
            class,
            Some(buf.as_mut_ptr() as *mut c_void),
            need,
            &mut need,
        )
    }
    .context("GetTokenInformation")?;
    Ok(buf)
}

fn token_user_sid(token: &OwnedHandle) -> Result<String> {
    let buf = token_info(token, TokenUser)?;
    // SAFETY: buffer was filled with a TOKEN_USER (SID pointer points inside buf).
    let tu = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    sid_to_string(tu.User.Sid)
}

/// String SID of the current process user.
pub fn current_user_sid() -> Result<String> {
    token_user_sid(&current_process_token()?)
}

pub fn is_elevated() -> Result<bool> {
    let t = current_process_token()?;
    let mut e = TOKEN_ELEVATION::default();
    let mut ret = 0u32;
    // SAFETY: e is a TOKEN_ELEVATION-sized buffer.
    unsafe {
        GetTokenInformation(
            raw(&t),
            TokenElevation,
            Some(&mut e as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
    }
    .context("GetTokenInformation(TokenElevation)")?;
    Ok(e.TokenIsElevated != 0)
}

/// `DOMAIN\user` signed in to the session, or `None` if no user is signed in.
pub fn session_user(session_id: u32) -> Result<Option<String>> {
    let mut buf = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: out-params valid; buffer freed with WTSFreeMemory below.
    unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session_id,
            WTSSessionInfoEx,
            &mut buf,
            &mut len,
        )
    }
    .context("WTSQuerySessionInformation failed")?;
    let res = if buf.is_null() || (len as usize) < std::mem::size_of::<WTSINFOEXW>() {
        None
    } else {
        // SAFETY: size checked; unaligned read of a plain-data struct.
        let info = unsafe { std::ptr::read_unaligned(buf.0 as *const WTSINFOEXW) };
        // SAFETY: Level 1 is the only defined level.
        let l1 = unsafe { info.Data.WTSInfoExLevel1 };
        let s = |a: &[u16]| {
            String::from_utf16_lossy(&a[..a.iter().position(|&c| c == 0).unwrap_or(a.len())])
        };
        let (user, dom) = (s(&l1.UserName), s(&l1.DomainName));
        (!user.is_empty()).then(|| {
            if dom.is_empty() {
                user
            } else {
                format!("{dom}\\{user}")
            }
        })
    };
    // SAFETY: buf was allocated by WTSQuerySessionInformation.
    unsafe { WTSFreeMemory(buf.0 as *mut c_void) };
    Ok(res)
}

/// SID of the user signed in to the session.
pub fn session_user_sid(session_id: u32) -> Result<Option<String>> {
    session_user(session_id)?
        .map(|u| crate::acl::account_sid(&u))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_queries_work() {
        let id = active_console_session_id();
        println!("console session {id}, elevated={:?}", is_elevated());
        assert!(current_user_sid().unwrap().starts_with("S-1-5-"));
        if id != 0xFFFF_FFFF {
            println!("locked={:?}", is_session_locked(id));
            // The console user is us when tests run interactively.
            if let Ok(Some(sid)) = session_user_sid(id) {
                assert_eq!(sid, current_user_sid().unwrap());
            }
        }
        is_elevated().unwrap();
    }
}
