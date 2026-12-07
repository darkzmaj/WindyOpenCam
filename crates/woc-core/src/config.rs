// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Configuration schema, defaults, validation and integrity MAC.
//!
//! The config file is written only by the elevated, TOTP-gated admin tool and
//! is protected by a file DACL. The MAC is defense in depth against writes that
//! bypass the admin tool (e.g. a mis-set ACL); it is not a boundary against
//! administrators, who can rewrite both the file and the key.

use crate::launch::StartupApp;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// Diagnostic mode computes and reports lock decisions but never locks.
/// It is the default until the user has validated behaviour on their setup.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Diagnostic,
    Enforce,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CameraFailPolicy {
    /// Lock after `camera_fail_ms` without frames (fail closed).
    #[default]
    Lock,
    /// Keep the session unlocked and only report.
    Ignore,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CameraConfig {
    /// Media Foundation symbolic link; `None` = first camera.
    pub device: Option<String>,
    pub width: u32,
    pub height: u32,
    /// Capture rate requested from the driver.
    pub capture_fps: u32,
    /// Frames per second actually analysed (frames in between are dropped).
    pub analysis_fps: u32,
}

impl Default for CameraConfig {
    fn default() -> Self {
        Self {
            device: None,
            width: 640,
            height: 480,
            capture_fps: 30,
            analysis_fps: 15,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PresenceConfig {
    /// Confirmation time for a rear-facing head before locking.
    pub rear_confirm_ms: u64,
    /// Confirmation time for an empty seat before locking.
    pub absent_confirm_ms: u64,
    /// Body-presence score below which the seat counts as empty (hysteresis low).
    pub absent_enter: f32,
    /// Body-presence score above which the seat counts as occupied again (hysteresis high).
    pub absent_exit: f32,
    /// Rear-evidence value (calibrated signal, see `calibration::RearFeature`)
    /// at or below which, with no face visible and a body present, the head is
    /// classified as rear-facing. Set by calibration; 0 disables.
    #[serde(alias = "rear_skin_max")] // name used by v0.1 configs
    pub rear_threshold: f32,
    /// Detector score from which a face counts as "someone is there" (looking
    /// down, partly hidden). Identity still needs `recognition.min_face_score`.
    pub presence_face_score: f32,
    /// Bounded timeout: body present, no face visible, not classified rear-facing.
    pub uncertain_max_ms: u64,
    pub camera_fail_ms: u64,
    pub camera_fail_policy: CameraFailPolicy,
    /// A confidently unknown frontal face with no owner visible for this long locks.
    pub intruder_confirm_ms: u64,
    /// An unverified (non-frontal) face overlapping the last owner box by at
    /// least this IoU is treated as the owner (track continuity).
    pub owner_track_iou: f32,
    /// Maximum gap between consecutive owner sightings for track continuity.
    /// Short by design: after a longer gap a face must be re-verified.
    pub owner_track_ms: u64,
    /// How long a continuously tracked (but not re-verified, e.g. profile)
    /// face keeps counting as the owner after the last real match. After
    /// that it is unverified and the uncertainty timeout applies.
    pub track_max_unverified_ms: u64,
    /// Lock only when nobody is in view (empty seat, or no face and the seat
    /// no longer looks like the owner). Every other lock reason is ignored.
    pub leave_only: bool,
    /// Leave-only mode: no face visible at all for this long counts as gone
    /// (does not rely on the empty-seat background model).
    pub no_face_ms: u64,
    /// Leave-only mode: fraction of the seat region that must differ from the
    /// last owner-visible frame to count as gone (looking away changes little).
    pub gone_change: f32,
}

impl Default for PresenceConfig {
    fn default() -> Self {
        Self {
            rear_confirm_ms: 400,
            absent_confirm_ms: 500,
            absent_enter: 0.08,
            absent_exit: 0.15,
            rear_threshold: 0.10,
            presence_face_score: 0.5,
            uncertain_max_ms: 120_000,
            camera_fail_ms: 5_000,
            camera_fail_policy: CameraFailPolicy::Lock,
            intruder_confirm_ms: 1_500,
            owner_track_iou: 0.3,
            owner_track_ms: 5_000,
            track_max_unverified_ms: 600_000,
            leave_only: false,
            no_face_ms: 3_000,
            gone_change: 0.7, // measured: seated 0.3-0.46, left 0.86-0.91
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct RecognitionConfig {
    /// Cosine similarity at or above which a face is the enrolled owner.
    /// OpenCV's documented SFace threshold is 0.363; we default stricter.
    pub match_threshold: f32,
    /// Cosine similarity below which a frontal face is confidently someone else.
    pub unknown_threshold: f32,
    /// Identity is only evaluated for faces with |yaw| at or below this (degrees).
    pub frontal_max_yaw: f32,
    pub min_face_score: f32,
}

impl Default for RecognitionConfig {
    fn default() -> Self {
        Self {
            match_threshold: 0.45,
            unknown_threshold: 0.25,
            frontal_max_yaw: 45.0,
            min_face_score: 0.8,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PostUnlockConfig {
    /// After a native Windows unlock, require the owner's face within the
    /// window or re-lock. Off by default: enable only after enrollment is validated.
    pub enabled: bool,
    pub window_ms: u64,
    /// Consecutive re-locks after which verification is suspended until the
    /// owner is recognised once (prevents a lockout loop).
    pub max_relocks: u32,
    /// Also require a fresh thumbs-up from the owner within the window (the
    /// face match alone no longer confirms the unlock).
    pub require_thumbs_up: bool,
}

impl Default for PostUnlockConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            window_ms: 10_000,
            max_relocks: 2,
            require_thumbs_up: false,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct AuthorizationConfig {
    /// Run the thumbs-up authorization pipeline while Windows is locked
    /// (camera stays on while locked). Diagnostic only: it never unlocks.
    pub enabled: bool,
    /// Strict mode: the thumbs-up hand must be next to the verified face and
    /// be seen as a fist/open hand first (stronger against accomplices and
    /// photos, but fussier). Off: owner's face + a fresh thumbs-up anywhere.
    pub strict: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub mode: Mode,
    /// SID of the Windows account that owns this setup. The service only
    /// monitors that user's console session and the agent only launches
    /// startup apps for that user. `None` = monitor any user, launch nothing.
    pub owner_sid: Option<String>,
    pub camera: CameraConfig,
    pub presence: PresenceConfig,
    pub recognition: RecognitionConfig,
    pub post_unlock: PostUnlockConfig,
    pub authorization: AuthorizationConfig,
    pub startup: Vec<StartupApp>,
}

fn check(ok: bool, msg: &str, errs: &mut Vec<String>) {
    if !ok {
        errs.push(msg.to_string());
    }
}

fn unit(x: f32) -> bool {
    x.is_finite() && (0.0..=1.0).contains(&x)
}

impl Config {
    /// Rejects values that are out of range or that could make the system
    /// unusable (e.g. sub-100 ms lock timers).
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut e = Vec::new();
        let c = &self.camera;
        check(
            (160..=1920).contains(&c.width) && (120..=1080).contains(&c.height),
            "camera size out of range",
            &mut e,
        );
        check(
            (1..=60).contains(&c.capture_fps),
            "capture_fps must be 1..=60",
            &mut e,
        );
        check(
            (1..=30).contains(&c.analysis_fps) && c.analysis_fps <= c.capture_fps,
            "analysis_fps must be 1..=30 and <= capture_fps",
            &mut e,
        );
        if let Some(d) = &c.device {
            check(
                !d.is_empty() && d.len() <= 512 && !d.contains('\0'),
                "camera.device invalid",
                &mut e,
            );
        }
        let p = &self.presence;
        check(
            (300..=10_000).contains(&p.rear_confirm_ms),
            "rear_confirm_ms must be 300..=10000",
            &mut e,
        );
        check(
            (300..=60_000).contains(&p.absent_confirm_ms),
            "absent_confirm_ms must be 300..=60000",
            &mut e,
        );
        check(
            unit(p.absent_enter) && unit(p.absent_exit) && p.absent_enter < p.absent_exit,
            "absent_enter < absent_exit, both in 0..1",
            &mut e,
        );
        check(
            unit(p.presence_face_score) && p.presence_face_score >= 0.2,
            "presence_face_score must be 0.2..=1",
            &mut e,
        );
        check(
            unit(p.rear_threshold),
            "rear_threshold must be in 0..1",
            &mut e,
        );
        check(
            (5_000..=3_600_000).contains(&p.uncertain_max_ms),
            "uncertain_max_ms must be 5s..=1h",
            &mut e,
        );
        check(
            unit(p.gone_change) && p.gone_change >= 0.05,
            "gone_change must be 0.05..=1",
            &mut e,
        );
        check(
            (2_000..=600_000).contains(&p.no_face_ms),
            "no_face_ms must be 2s..=10min",
            &mut e,
        );
        check(
            (1_000..=600_000).contains(&p.camera_fail_ms),
            "camera_fail_ms must be 1s..=10min",
            &mut e,
        );
        check(
            (300..=60_000).contains(&p.intruder_confirm_ms),
            "intruder_confirm_ms must be 300..=60000",
            &mut e,
        );
        check(
            unit(p.owner_track_iou) && p.owner_track_iou > 0.0,
            "owner_track_iou must be in (0,1]",
            &mut e,
        );
        check(
            (200..=10_000).contains(&p.owner_track_ms),
            "owner_track_ms must be 200..=10000",
            &mut e,
        );
        check(
            (30_000..=3_600_000).contains(&p.track_max_unverified_ms),
            "track_max_unverified_ms must be 30s..=1h",
            &mut e,
        );
        let r = &self.recognition;
        check(
            unit(r.match_threshold)
                && unit(r.unknown_threshold)
                && r.unknown_threshold < r.match_threshold,
            "unknown_threshold < match_threshold, both in 0..1",
            &mut e,
        );
        check(
            r.frontal_max_yaw.is_finite() && (5.0..=60.0).contains(&r.frontal_max_yaw),
            "frontal_max_yaw must be 5..=60",
            &mut e,
        );
        check(
            unit(r.min_face_score),
            "min_face_score must be in 0..1",
            &mut e,
        );
        let u = &self.post_unlock;
        check(
            (2_000..=120_000).contains(&u.window_ms),
            "post_unlock.window_ms must be 2s..=120s",
            &mut e,
        );
        check(
            (1..=10).contains(&u.max_relocks),
            "post_unlock.max_relocks must be 1..=10",
            &mut e,
        );
        if let Some(sid) = &self.owner_sid {
            check(
                sid.starts_with("S-1-")
                    && sid.len() <= 184
                    && sid[2..].bytes().all(|b| b.is_ascii_digit() || b == b'-'),
                "owner_sid is not a SID",
                &mut e,
            );
        }
        check(self.startup.len() <= 64, "at most 64 startup apps", &mut e);
        for (i, a) in self.startup.iter().enumerate() {
            if let Err(m) = a.validate() {
                e.push(format!("startup[{i}]: {m}"));
            }
        }
        if e.is_empty() {
            Ok(())
        } else {
            Err(e)
        }
    }

    pub fn from_toml(s: &str) -> Result<Self, String> {
        if s.len() > 256 * 1024 {
            return Err("config too large".into());
        }
        let c: Config = toml::from_str(s).map_err(|e| e.to_string())?;
        c.validate().map_err(|v| v.join("; "))?;
        Ok(c)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("config serialises")
    }
}

type HmacSha256 = Hmac<Sha256>;

/// HMAC-SHA256 over the exact config bytes.
pub fn config_mac(key: &[u8], bytes: &[u8]) -> [u8; 32] {
    let mut m = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    m.update(b"WindyOpenCam config v1\0");
    m.update(bytes);
    m.finalize().into_bytes().into()
}

pub fn verify_config_mac(key: &[u8], bytes: &[u8], mac: &[u8]) -> bool {
    let mut m = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    m.update(b"WindyOpenCam config v1\0");
    m.update(bytes);
    m.verify_slice(mac).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_diagnostic() {
        let c = Config::default();
        c.validate().unwrap();
        assert_eq!(c.mode, Mode::Diagnostic);
        assert!(!c.post_unlock.enabled);
    }

    #[test]
    fn toml_roundtrip() {
        let c = Config::default();
        assert_eq!(Config::from_toml(&c.to_toml()).unwrap(), c);
    }

    #[test]
    fn accepts_v01_rear_skin_max_name() {
        let c = Config::from_toml(
            "[presence]
rear_skin_max = 0.0",
        )
        .unwrap();
        assert_eq!(c.presence.rear_threshold, 0.0);
    }

    #[test]
    fn rejects_unknown_fields_and_bad_ranges() {
        assert!(Config::from_toml("bogus = 1").is_err());
        assert!(Config::from_toml("[presence]\nrear_confirm_ms = 10").is_err());
        assert!(Config::from_toml("[presence]\nabsent_enter = 0.5\nabsent_exit = 0.2").is_err());
        assert!(Config::from_toml("[recognition]\nmatch_threshold = nan").is_err());
    }

    #[test]
    fn mac_detects_tamper() {
        let k = [7u8; 32];
        let m = config_mac(&k, b"mode = \"enforce\"");
        assert!(verify_config_mac(&k, b"mode = \"enforce\"", &m));
        assert!(!verify_config_mac(&k, b"mode = \"diagnostic\"", &m));
        assert!(!verify_config_mac(&[8u8; 32], b"mode = \"enforce\"", &m));
    }
}
