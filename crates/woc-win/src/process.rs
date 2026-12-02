// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! Process enumeration and detached spawning.
use crate::{own, raw, wide, wide_path};
use anyhow::{bail, Context, Result};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    CreateProcessW, OpenProcess, QueryFullProcessImageNameW, CREATE_NEW_PROCESS_GROUP,
    CREATE_UNICODE_ENVIRONMENT, DETACHED_PROCESS, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWMINNOACTIVE;

/// Full image paths of all processes we can query (others are skipped).
pub fn running_image_paths() -> Result<Vec<PathBuf>> {
    // SAFETY: plain snapshot call.
    let snap = own(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .context("CreateToolhelp32Snapshot")?);
    let mut e = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut pids = Vec::new();
    // SAFETY: e.dwSize is set; snap is valid.
    let mut ok = unsafe { Process32FirstW(raw(&snap), &mut e) }.is_ok();
    while ok {
        pids.push(e.th32ProcessID);
        // SAFETY: as above.
        ok = unsafe { Process32NextW(raw(&snap), &mut e) }.is_ok();
    }
    let mut out = Vec::new();
    for pid in pids {
        // SAFETY: failure (e.g. protected process) is simply skipped.
        let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
            continue;
        };
        let h = own(h);
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        // SAFETY: buf has `len` u16s.
        if unsafe {
            QueryFullProcessImageNameW(
                raw(&h),
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        }
        .is_ok()
        {
            out.push(PathBuf::from(std::ffi::OsString::from_wide(
                &buf[..len as usize],
            )));
        }
    }
    Ok(out)
}

/// Quote one argument per the MSVCRT/CommandLineToArgvW rules.
pub fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        return arg.to_string();
    }
    let mut s = String::from("\"");
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                // double the backslashes preceding a quote, then escape the quote
                s.extend(std::iter::repeat('\\').take(backslashes * 2 + 1));
                s.push('"');
                backslashes = 0;
            }
            _ => {
                s.extend(std::iter::repeat('\\').take(backslashes));
                backslashes = 0;
                s.push(c);
            }
        }
    }
    // backslashes before the closing quote must be doubled
    s.extend(std::iter::repeat('\\').take(backslashes * 2));
    s.push('"');
    s
}

pub fn build_command_line(exe: &Path, args: &[String]) -> String {
    let mut s = quote_arg(&exe.to_string_lossy());
    for a in args {
        s.push(' ');
        s.push_str(&quote_arg(a));
    }
    s
}

/// Start `exe` detached (no shell, no handle inheritance). Returns the PID.
pub fn spawn_detached(
    exe: &Path,
    args: &[String],
    cwd: Option<&Path>,
    minimized: bool,
) -> Result<u32> {
    if !exe.is_absolute() {
        bail!("executable path must be absolute: {}", exe.display());
    }
    if !exe.is_file() {
        bail!("executable not found: {}", exe.display());
    }
    if args.iter().any(|a| a.contains('\0')) {
        bail!("argument contains NUL");
    }
    let app = wide_path(exe);
    let mut cmd = wide(&build_command_line(exe, args));
    let cwd_w = cwd.map(wide_path);
    let mut si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    if minimized {
        si.dwFlags |= STARTF_USESHOWWINDOW;
        si.wShowWindow = SW_SHOWMINNOACTIVE.0 as u16;
    }
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: all buffers are NUL-terminated and outlive the call; cmd is mutable as required.
    unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT | CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS,
            None,
            cwd_w
                .as_ref()
                .map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr())),
            &si,
            &mut pi,
        )
    }
    .with_context(|| format!("CreateProcessW failed for {}", exe.display()))?;
    // SAFETY: handles returned by CreateProcessW are ours to close.
    unsafe {
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(pi.dwProcessId)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote_arg("abc"), "abc");
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(quote_arg("a b"), "\"a b\"");
        assert_eq!(quote_arg("a\"b"), r#""a\"b""#);
        assert_eq!(quote_arg(r"a\b"), r"a\b");
        assert_eq!(quote_arg(r"a b\"), r#""a b\\""#);
        assert_eq!(quote_arg(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(
            quote_arg(r"C:\Program Files\x\"),
            r#""C:\Program Files\x\\""#
        );
        assert_eq!(quote_arg(r#"\\"x y"#), r#""\\\\\"x y""#);
    }

    #[test]
    fn spawn_and_enumerate() {
        assert!(spawn_detached(Path::new("notepad.exe"), &[], None, true).is_err());
        assert!(spawn_detached(Path::new(r"C:\nonexistent\x.exe"), &[], None, true).is_err());
        let cmd = PathBuf::from(std::env::var("SystemRoot").unwrap()).join(r"System32\cmd.exe");
        // cmd.exe exits immediately; verifies tricky args are accepted and a PID returned.
        let pid = spawn_detached(
            &cmd,
            &["/c".into(), "exit".into(), "a b\\".into(), "q\"x".into()],
            None,
            true,
        )
        .unwrap();
        assert!(pid > 0);
        let all = running_image_paths().unwrap();
        assert!(!all.is_empty());
    }

    /// Round-trip through the real CommandLineToArgvW.
    #[test]
    fn roundtrip_with_system_parser() {
        use windows::Win32::UI::Shell::CommandLineToArgvW;
        let args = [
            "plain",
            "with space",
            "q\"uote",
            r"trail\",
            r"trail space\",
            r#"a\\"b c"#,
            "",
            r#"\"#,
        ];
        let exe = PathBuf::from(r"C:\Program Files\app.exe");
        let line = wide(&build_command_line(&exe, &args.map(String::from)));
        let mut n = 0i32;
        // SAFETY: line is NUL-terminated.
        let argv = unsafe { CommandLineToArgvW(PCWSTR(line.as_ptr()), &mut n) };
        assert!(!argv.is_null());
        let mut got = Vec::new();
        for i in 0..n as usize {
            // SAFETY: argv has n valid NUL-terminated entries.
            got.push(unsafe { (*argv.add(i)).to_string().unwrap() });
        }
        // SAFETY: argv was allocated with LocalAlloc.
        unsafe {
            windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(
                argv as *mut _,
            )))
        };
        assert_eq!(got[0], exe.to_string_lossy());
        assert_eq!(&got[1..], &args);
    }
}
