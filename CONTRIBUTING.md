# Contributing to WindyOpenCam

Thank you for your interest in contributing. By contributing you agree that your contributions are licensed under the same terms as the project.

## License

WindyOpenCam is licensed under the **GNU General Public License v3.0 only** (`GPL-3.0-only`). See [LICENSE](LICENSE).

Every contribution you submit is licensed under GPL-3.0-only.

### Trademark

The "WindyOpenCam" name and branding are not licensed under the GPL. Forks and redistributions must not use the name or branding in a way that suggests they are the official project, unless permitted in writing.

## SPDX headers

Add this header as the first line of every new source file:

```rust
// SPDX-License-Identifier: GPL-3.0-only
```

## Developer Certificate of Origin (DCO)

Every commit must be signed off to certify that you have the right to submit it under the project license, following the [Developer Certificate of Origin](https://developercertificate.org/). Add the sign-off with:

```
git commit -s
```

This adds a trailer such as:

```
Signed-off-by: Your Name <you@example.com>
```

Commits without a `Signed-off-by` line will be asked to be amended before merge.

## Before opening a pull request

Run these checks from the repository root and make sure they pass:

```
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Dependencies

- New dependencies must use licenses compatible with GPL-3.0.
- Every new dependency must be added to [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) with its name, version, and license.
- Prefer the standard library or an existing dependency over adding a new one.

## Project rules

- **No telemetry.** The software must not collect or send usage data, crash reports, or any other information anywhere.
- **No network code.** The application must work fully offline. Do not add code that opens network connections.
- **No saving camera frames.** Camera images must be processed in memory and discarded. Do not write frames, thumbnails, or recordings to disk or to logs.
- **Fail closed.** Never weaken fail-closed defaults. This includes the Diagnostic mode default and the lock-on-camera-failure behaviour.

## Security-sensitive changes

Changes touching the following areas need a **second reviewer** before merge:

- `woc-core`: presence, TOTP, and configuration logic.
- `woc-win`: ACL, named pipe, and DPAPI code.
- The service (`woc-service`).

If you are unsure whether your change falls into these areas, say so in the pull request and the maintainers will decide.

To report a vulnerability, follow [SECURITY.md](SECURITY.md). Do not open a public pull request or issue for security problems.
