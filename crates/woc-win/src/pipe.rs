// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! Named pipe `\\.\pipe\WindyOpenCam`: line protocol, anti-squatting server,
//! and a client that verifies the pipe object is owned by the service SID.
use crate::{own, raw, wide};
use anyhow::{anyhow, bail, Context, Result};
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::OwnedHandle;
use std::sync::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_GENERIC_READ, FILE_SHARE_NONE, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

pub const PIPE_NAME: &str = r"\\.\pipe\WindyOpenCam";
const BUF: u32 = 64 * 1024;

/// Server end: hands out connected pipe instances.
pub struct PipeServer {
    name: String,
    sddl: String,
    /// Next instance, already created so clients never see "no pipe" between accepts.
    pending: Mutex<Option<OwnedHandle>>,
}

fn create_instance(name: &str, sddl: &str, first: bool) -> Result<OwnedHandle> {
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::PSECURITY_DESCRIPTOR;
    let sw = wide(sddl);
    let mut psd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: sw NUL-terminated; psd receives a LocalAlloc'd descriptor freed below.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sw.as_ptr()),
            SDDL_REVISION_1,
            &mut psd,
            None,
        )
    }
    .context("invalid pipe SDDL")?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: psd.0,
        bInheritHandle: false.into(),
    };
    let nw = wide(name);
    let open = PIPE_ACCESS_DUPLEX
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            Default::default()
        };
    // SAFETY: nw NUL-terminated; sa and psd live across the call.
    let h = unsafe {
        CreateNamedPipeW(
            PCWSTR(nw.as_ptr()),
            open,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            BUF,
            BUF,
            0,
            Some(&sa),
        )
    };
    // SAFETY: psd came from the Convert call above and is no longer needed.
    unsafe {
        windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(psd.0)))
    };
    if h.is_invalid() {
        return Err(anyhow!(windows::core::Error::from_thread())).context(if first {
            "CreateNamedPipe (first instance; is another server already running?)"
        } else {
            "CreateNamedPipe"
        });
    }
    Ok(own(h))
}

impl PipeServer {
    /// Create the first instance of `\\.\pipe\WindyOpenCam`; fails if the name is already taken.
    /// The SDDL should set the owner (`O:<service SID>`) so clients can verify the server.
    pub fn create(sddl: &str) -> Result<Self> {
        Self::create_named(PIPE_NAME, sddl)
    }

    pub(crate) fn create_named(name: &str, sddl: &str) -> Result<Self> {
        let first = create_instance(name, sddl, true)?;
        Ok(Self {
            name: name.into(),
            sddl: sddl.into(),
            pending: Mutex::new(Some(first)),
        })
    }

    /// Block until a client connects.
    pub fn accept(&self) -> Result<PipeConn> {
        let inst = match self.pending.lock().map_err(|_| anyhow!("poisoned"))?.take() {
            Some(i) => i,
            None => create_instance(&self.name, &self.sddl, false)?,
        };
        // SAFETY: inst is a valid server pipe handle; synchronous connect.
        if let Err(e) = unsafe { ConnectNamedPipe(raw(&inst), None) } {
            if e.code() != ERROR_PIPE_CONNECTED.to_hresult() {
                // Keep the instance (disconnect and reuse it) so the server never
                // releases its last handle: the name must not become free to squat.
                // SAFETY: inst is a valid server pipe handle.
                let _ = unsafe { windows::Win32::System::Pipes::DisconnectNamedPipe(raw(&inst)) };
                *self.pending.lock().map_err(|_| anyhow!("poisoned"))? = Some(inst);
                return Err(anyhow::Error::new(e).context("ConnectNamedPipe"));
            }
        }
        // The connected instance keeps the name alive while the spare is created.
        if let Ok(next) = create_instance(&self.name, &self.sddl, false) {
            *self.pending.lock().map_err(|_| anyhow!("poisoned"))? = Some(next);
        }
        Ok(PipeConn::new(inst))
    }
}

/// A connected pipe with `\n`-delimited UTF-8 lines.
pub struct PipeConn {
    f: File,
    buf: Vec<u8>,
}

impl PipeConn {
    fn new(h: OwnedHandle) -> Self {
        Self {
            f: File::from(h),
            buf: Vec::new(),
        }
    }

    /// Terminal-services session id of the connected client (server side).
    pub fn client_session_id(&self) -> Result<u32> {
        use std::os::windows::io::AsRawHandle;
        let mut id = 0u32;
        let h = windows::Win32::Foundation::HANDLE(self.f.as_raw_handle());
        // SAFETY: h is the valid pipe handle owned by self.f.
        unsafe { windows::Win32::System::Pipes::GetNamedPipeClientSessionId(h, &mut id) }
            .context("GetNamedPipeClientSessionId")?;
        Ok(id)
    }

    pub fn send_line(&mut self, line: &str) -> Result<()> {
        if line.contains('\n') {
            bail!("line contains newline");
        }
        let mut msg = Vec::with_capacity(line.len() + 1);
        msg.extend_from_slice(line.as_bytes());
        msg.push(b'\n');
        self.f.write_all(&msg).context("pipe write")?;
        Ok(())
    }

    /// Next line without its terminator (a trailing `\r` is also stripped).
    /// Errors if the line exceeds `max_len` bytes, is not UTF-8, or the peer
    /// closed the pipe (io::ErrorKind::UnexpectedEof in the chain).
    pub fn recv_line(&mut self, max_len: usize) -> Result<String> {
        loop {
            if let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
                if i > max_len {
                    bail!("line exceeds {max_len} bytes");
                }
                let mut line: Vec<u8> = self.buf.drain(..=i).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return String::from_utf8(line).map_err(|_| anyhow!("line is not valid UTF-8"));
            }
            if self.buf.len() > max_len {
                bail!("line exceeds {max_len} bytes");
            }
            let mut chunk = [0u8; 4096];
            let n = match self.f.read(&mut chunk) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => 0,
                Err(e) => return Err(e).context("pipe read"),
            };
            if n == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof))
                    .context("pipe closed");
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }
}

/// Connect and verify the pipe object is OWNED by `expected_service_sid`.
///
/// The service creates the pipe with `O:<service SID>` in its SDDL. Only a
/// token carrying that SID as an owner-capable group (the service itself, or
/// an administrator who could subvert the service anyway) can create an object
/// with that owner, so a squatting non-admin process cannot pass. This avoids
/// opening the server's process token, which a normal user generally may not
/// do for a service. The client opens read-only: the protocol is one-way.
pub fn connect_verified(expected_service_sid: &str) -> Result<PipeConn> {
    let want = expected_service_sid.to_string();
    connect_verified_with(PIPE_NAME, FILE_GENERIC_READ.0, move |owner| owner == want)
}

/// Test seam: same flow with caller-supplied pipe name, access mask and owner check.
pub(crate) fn connect_verified_with(
    name: &str,
    access: u32,
    accept: impl FnOnce(&str) -> bool,
) -> Result<PipeConn> {
    let nw = wide(name);
    let mut handle = None;
    for _ in 0..10 {
        // SAFETY: nw NUL-terminated. SQOS_IDENTIFICATION stops the server impersonating us.
        match unsafe {
            CreateFileW(
                PCWSTR(nw.as_ptr()),
                access,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                None,
            )
        } {
            Ok(h) => {
                handle = Some(own(h));
                break;
            }
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                // SAFETY: nw NUL-terminated.
                let _ = unsafe { WaitNamedPipeW(PCWSTR(nw.as_ptr()), 1000) };
            }
            Err(e) => return Err(anyhow::Error::new(e).context("open pipe")),
        }
    }
    let h = handle.ok_or_else(|| anyhow!("pipe busy"))?;
    let owner = pipe_owner_sid(&h)?;
    if !accept(&owner) {
        bail!("pipe owner {owner} is not the WindyOpenCam service; refusing");
    }
    Ok(PipeConn::new(h))
}

fn pipe_owner_sid(h: &OwnedHandle) -> Result<String> {
    use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
    use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: h is valid and was opened with READ_CONTROL (part of FILE_GENERIC_READ);
    // `owner` points into `sd`, which is freed after the SID is copied to a String.
    let rc = unsafe {
        GetSecurityInfo(
            raw(h),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut sd),
        )
    };
    if rc.is_err() {
        bail!("GetSecurityInfo(pipe owner) failed: {rc:?}");
    }
    let s = crate::acl::sid_to_string(owner);
    // SAFETY: sd was allocated by GetSecurityInfo.
    unsafe {
        windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(sd.0)))
    };
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};

    const RW: u32 = GENERIC_READ.0 | GENERIC_WRITE.0;

    fn name(tag: &str) -> String {
        format!(r"\\.\pipe\WindyOpenCamTest-{}-{tag}", std::process::id())
    }

    fn sddl(owner: &str) -> String {
        format!(
            "O:{owner}D:P(A;;GA;;;SY)(A;;GA;;;{})",
            crate::session::current_user_sid().unwrap()
        )
    }

    #[test]
    fn roundtrip_and_owner_verification() {
        let me = crate::session::current_user_sid().unwrap();
        let n = name("rt");
        let srv = PipeServer::create_named(&n, &sddl(&me)).unwrap();
        // anti-squatting: second first-instance with the same name must fail
        assert!(PipeServer::create_named(&n, &sddl(&me)).is_err());
        let t = std::thread::spawn(move || {
            let mut c = srv.accept().unwrap();
            assert_eq!(
                c.client_session_id().unwrap(),
                crate::session::active_console_session_id()
            );
            let l = c.recv_line(64).unwrap();
            c.send_line(&format!("echo:{l}")).unwrap();
            assert!(c.recv_line(8).is_err()); // oversize line rejected
            loop {
                // A probe that connects and closes at once makes accept fail
                // (ERROR_NO_DATA); the service loop retries, so does the test.
                let Ok(mut c2) = srv.accept() else { continue };
                if let Ok(l) = c2.recv_line(64) {
                    assert_eq!(l, "second");
                    break;
                }
            }
        });
        let me2 = me.clone();
        let mut c = connect_verified_with(&n, RW, move |o| o == me2).unwrap();
        c.send_line("hello").unwrap();
        assert_eq!(c.recv_line(64).unwrap(), "echo:hello");
        c.send_line("this line is far too long").unwrap();
        drop(c);
        // wrong owner is rejected
        assert!(connect_verified_with(&n, RW, |o| o == "S-1-5-19").is_err());
        let mut c2 = connect_verified_with(&n, RW, move |o| o == me).unwrap();
        c2.send_line("second").unwrap();
        t.join().unwrap();
    }

    #[test]
    fn production_check_rejects_pipe_not_owned_by_service() {
        let me = crate::session::current_user_sid().unwrap();
        let n = name("prod");
        let srv = PipeServer::create_named(&n, &sddl(&me)).unwrap();
        let t = std::thread::spawn(move || {
            let _ = srv.accept();
        });
        let want = crate::acl::compute_service_sid("WindyOpenCam");
        assert!(connect_verified_with(&n, FILE_GENERIC_READ.0, |o| o == want).is_err());
        t.join().unwrap();
    }

    #[test]
    fn non_admin_cannot_claim_service_owner() {
        let n = name("own");
        let svc = crate::acl::compute_service_sid("WindyOpenCam");
        assert!(PipeServer::create_named(&n, &format!("O:{svc}D:P(A;;GA;;;WD)")).is_err());
    }
}
