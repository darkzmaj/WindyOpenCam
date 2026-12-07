// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Protected storage under `%ProgramData%\WindyOpenCam`.
//!
//! Every file is written atomically with an explicit protected DACL. Secret
//! stores are additionally DPAPI-encrypted (machine scope) with a per-store
//! entropy label. The DACL is the access boundary; DPAPI binds blobs to this
//! machine and keeps them unreadable in backups/images.

use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use woc_core::config::{config_mac, verify_config_mac, Config};
use woc_core::secrets::{AdminSecrets, ServiceSecrets};
use zeroize::Zeroize;

pub const SERVICE_NAME: &str = "WindyOpenCam";
const ENTROPY_SERVICE: &[u8] = b"WindyOpenCam service store v1";
const ENTROPY_ADMIN: &[u8] = b"WindyOpenCam admin store v1";
const MAX_FILE: u64 = 4 * 1024 * 1024;

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("WindyOpenCam")
}
pub fn config_path() -> PathBuf {
    data_dir().join("config.toml")
}
pub fn config_mac_path() -> PathBuf {
    data_dir().join("config.mac")
}
pub fn service_store_path() -> PathBuf {
    data_dir().join("service.bin")
}
pub fn admin_store_path() -> PathBuf {
    data_dir().join("admin.bin")
}
pub fn log_dir() -> PathBuf {
    data_dir().join("logs")
}

/// Directory containing the running executable's `models` folder.
pub fn models_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("models")))
        .unwrap_or_else(|| PathBuf::from("models"))
}

pub fn service_sid() -> Result<String> {
    woc_win::acl::service_sid_string(SERVICE_NAME)
}

// SDDL: SY = LocalSystem, BA = Administrators, BU = Users, IU = Interactive.
pub fn sddl_data_dir(svc: &str) -> String {
    format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x1200a9;;;{svc})(A;;0x1200a9;;;BU)")
}
pub fn sddl_config(svc: &str) -> String {
    format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{svc})(A;;FR;;;BU)")
}
pub fn sddl_service_store(svc: &str) -> String {
    format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{svc})")
}
pub fn sddl_admin_store() -> String {
    "D:P(A;;FA;;;SY)(A;;FA;;;BA)".to_string()
}
pub fn sddl_log_dir(svc: &str) -> String {
    format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{svc})")
}
/// Owner = service SID so clients can verify the server (see woc-win pipe).
/// Interactive users get FILE_GENERIC_READ only: no FILE_CREATE_PIPE_INSTANCE,
/// so they cannot add server instances.
pub fn sddl_pipe(svc: &str) -> String {
    format!("O:{svc}D:P(A;;GA;;;SY)(A;;GA;;;{svc})(A;;FR;;;IU)")
}

fn read_bounded(p: &std::path::Path) -> Result<Option<Vec<u8>>> {
    match std::fs::metadata(p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("stat {}", p.display())),
        Ok(m) if m.len() > MAX_FILE => bail!("{} is too large", p.display()),
        Ok(_) => {}
    }
    Ok(Some(
        std::fs::read(p).with_context(|| format!("read {}", p.display()))?,
    ))
}

const SID_SYSTEM: &str = "S-1-5-18";
const SID_ADMINS: &str = "S-1-5-32-544";

fn is_reparse_point(p: &std::path::Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(p)
        .map(|m| m.file_attributes() & 0x400 != 0)
        .unwrap_or(false)
}

/// True if `p` exists, is not a reparse point, and is owned by SYSTEM or
/// Administrators (i.e. a standard user could not have planted it).
pub fn trusted_path(p: &std::path::Path) -> bool {
    !is_reparse_point(p)
        && woc_win::acl::get_file_owner(p).is_ok_and(|o| o == SID_SYSTEM || o == SID_ADMINS)
}

/// Creates (or re-secures) a directory: refuses reparse points, forces the
/// owner to Administrators (a pre-created directory would otherwise keep a
/// standard user as owner with implicit WRITE_DAC), then sets the DACL.
fn secure_dir(p: &std::path::Path, sddl: &str) -> Result<()> {
    if is_reparse_point(p) {
        bail!(
            "{} is a reparse point (junction/symlink); refusing. Delete it and retry.",
            p.display()
        );
    }
    std::fs::create_dir_all(p)?;
    if is_reparse_point(p) {
        bail!("{} became a reparse point; refusing", p.display());
    }
    woc_win::acl::set_file_owner(p, SID_ADMINS)
        .with_context(|| format!("take ownership of {}", p.display()))?;
    woc_win::acl::set_file_sddl(p, sddl)?;
    Ok(())
}

/// Creates the data and log directories with their owner and DACLs (admin only).
pub fn ensure_dirs() -> Result<()> {
    let svc = service_sid()?;
    secure_dir(&data_dir(), &sddl_data_dir(&svc))?;
    secure_dir(&log_dir(), &sddl_log_dir(&svc))?;
    // Remove anything a standard user may have planted before setup.
    for f in [
        config_path(),
        config_mac_path(),
        service_store_path(),
        admin_store_path(),
    ] {
        if f.exists() && !trusted_path(&f) {
            std::fs::remove_file(&f)
                .with_context(|| format!("remove untrusted {}", f.display()))?;
        }
    }
    Ok(())
}

fn load_secret<T: serde::de::DeserializeOwned>(path: PathBuf, entropy: &[u8]) -> Result<Option<T>> {
    let Some(blob) = read_bounded(&path)? else {
        return Ok(None);
    };
    let mut plain = woc_win::dpapi::unprotect(&blob, entropy)
        .with_context(|| format!("decrypt {} (tampered or wrong machine?)", path.display()))?;
    let r = serde_json::from_slice(&plain).with_context(|| format!("parse {}", path.display()));
    plain.zeroize();
    r.map(Some)
}

fn save_secret<T: serde::Serialize>(
    path: PathBuf,
    entropy: &[u8],
    value: &T,
    sddl: &str,
) -> Result<()> {
    let mut plain = serde_json::to_vec(value)?;
    let blob = woc_win::dpapi::protect(&plain, entropy, true);
    plain.zeroize();
    woc_win::acl::write_file_atomic_with_sddl(&path, &blob?, sddl)
}

pub fn load_service_secrets() -> Result<Option<ServiceSecrets>> {
    load_secret(service_store_path(), ENTROPY_SERVICE)
}
pub fn save_service_secrets(s: &ServiceSecrets) -> Result<()> {
    save_secret(
        service_store_path(),
        ENTROPY_SERVICE,
        s,
        &sddl_service_store(&service_sid()?),
    )
}
pub fn load_admin_secrets() -> Result<Option<AdminSecrets>> {
    load_secret(admin_store_path(), ENTROPY_ADMIN)
}
pub fn save_admin_secrets(s: &AdminSecrets) -> Result<()> {
    save_secret(admin_store_path(), ENTROPY_ADMIN, s, &sddl_admin_store())
}

/// Loads and validates the config. With `mac_key`, the MAC must verify.
/// A missing config file yields the (diagnostic-mode) defaults.
/// Marker error: config.toml does not match its MAC (modified outside woc-admin).
#[derive(Debug)]
pub struct ConfigTampered;
impl std::fmt::Display for ConfigTampered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("config MAC mismatch: config.toml was modified outside woc-admin")
    }
}
impl std::error::Error for ConfigTampered {}

pub fn load_config(mac_key: Option<&[u8]>) -> Result<Config> {
    let Some(bytes) = read_bounded(&config_path())? else {
        return Ok(Config::default());
    };
    // Without the MAC key (agent), ownership is the integrity check: only an
    // administrator-owned file in an administrator-owned directory is used.
    if mac_key.is_none() && !(trusted_path(&data_dir()) && trusted_path(&config_path())) {
        bail!("config.toml or its directory is not owned by SYSTEM/Administrators; ignoring it");
    }
    if let Some(k) = mac_key {
        let mac = read_bounded(&config_mac_path())?.ok_or(ConfigTampered)?;
        let mac = woc_core::unhex(String::from_utf8_lossy(&mac).trim()).ok_or(ConfigTampered)?;
        if !verify_config_mac(k, &bytes, &mac) {
            return Err(ConfigTampered.into());
        }
    }
    Config::from_toml(std::str::from_utf8(&bytes).context("config is not UTF-8")?)
        .map_err(|e| anyhow::anyhow!("invalid config: {e}"))
}

pub fn save_config(cfg: &Config, mac_key: &[u8]) -> Result<()> {
    cfg.validate()
        .map_err(|e| anyhow::anyhow!("invalid config: {}", e.join("; ")))?;
    let svc = service_sid()?;
    let text = cfg.to_toml();
    let mac = woc_core::hex(&config_mac(mac_key, text.as_bytes()));
    woc_win::acl::write_file_atomic_with_sddl(&config_path(), text.as_bytes(), &sddl_config(&svc))?;
    woc_win::acl::write_file_atomic_with_sddl(
        &config_mac_path(),
        mac.as_bytes(),
        &sddl_config(&svc),
    )
}

pub fn new_mac_key_hex() -> String {
    let mut k = [0u8; 32];
    getrandom::getrandom(&mut k).expect("OS CSPRNG available");
    let h = woc_core::hex(&k);
    k.zeroize();
    h
}
