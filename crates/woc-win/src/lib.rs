// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! Windows platform layer: capture, DPAPI, ACLs, named pipe, session, process.
#![cfg(windows)]

pub mod acl;
pub mod capture;
pub mod dpapi;
pub mod pipe;
pub mod process;
pub mod session;

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::Win32::Foundation::HANDLE;

/// Take ownership of a freshly opened Win32 handle (closed on drop).
pub(crate) fn own(h: HANDLE) -> OwnedHandle {
    // SAFETY: caller passes a valid handle it owns and will not close itself.
    unsafe { OwnedHandle::from_raw_handle(h.0) }
}

pub(crate) fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

/// UTF-16, NUL-terminated.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn wide_path(p: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
