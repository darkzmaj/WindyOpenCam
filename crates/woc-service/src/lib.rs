// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Shared service-side code: protected storage, logging and the vision
//! pipeline. Used by `woc-service`, `woc-admin` and (config only) `woc-agent`.

#![cfg(windows)]

pub mod log;
pub mod pipeline;
pub mod store;
