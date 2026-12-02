// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Serialisable secret containers. Encryption at rest (DPAPI) and file ACLs
//! are applied by the platform layer; this module only defines contents.

use crate::totp::TotpState;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Admin-only store: readable by SYSTEM and Administrators.
#[derive(Serialize, Deserialize, Clone, Default, Zeroize, ZeroizeOnDrop)]
pub struct AdminSecrets {
    pub version: u32,
    /// Hex-encoded TOTP secret.
    pub totp_secret_hex: String,
    #[zeroize(skip)]
    pub totp_state: TotpState,
    /// Hex SHA-256 digests of unused recovery codes.
    pub recovery_digests: Vec<String>,
}

impl std::fmt::Debug for AdminSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AdminSecrets { .. redacted .. }")
    }
}

/// Service store: readable by SYSTEM, Administrators and the service SID.
/// Holds derived biometric templates (never images) and the config MAC key.
#[derive(Serialize, Deserialize, Clone, Default, Zeroize, ZeroizeOnDrop)]
pub struct ServiceSecrets {
    pub version: u32,
    pub config_mac_key_hex: String,
    /// L2-normalised face embeddings of the owner.
    pub owner_templates: Vec<Vec<f32>>,
    /// Derived calibration (no images); see `calibration::Calibration`.
    pub calibration_json: String,
}

impl std::fmt::Debug for ServiceSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ServiceSecrets {{ templates: {}, calibrated: {} }}",
            self.owner_templates.len(),
            !self.calibration_json.is_empty()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_secrets() {
        let mut a = AdminSecrets::default();
        a.totp_secret_hex = "deadbeef".into();
        assert!(!format!("{a:?}").contains("deadbeef"));
        let mut s = ServiceSecrets::default();
        s.config_mac_key_hex = "cafebabe".into();
        s.owner_templates = vec![vec![0.5; 4]];
        let d = format!("{s:?}");
        assert!(!d.contains("cafebabe") && !d.contains("0.5"));
    }
}
