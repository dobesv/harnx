// SPDX-License-Identifier: MIT OR Apache-2.0

//! Fixed limits moved from harnx-review's `policy` module.

pub(crate) const MIB: usize = 1024 * 1024;

pub(crate) const CONNECT_SECONDS: u64 = 10;
pub(crate) const REQUEST_SECONDS: u64 = 30;
pub(crate) const REDIRECTS: usize = 3;
/// Default response body cap; a request can raise or lower it.
pub const DEFAULT_MAX_BODY_BYTES: usize = MIB;

pub(crate) const CREDENTIAL_BYTES: usize = 16 * 1024;
pub(crate) const APP_KEY_BYTES: usize = 64 * 1024;
pub(crate) const APP_TOKEN_SKEW_SECONDS: i64 = 60;
pub(crate) const APP_JWT_SECONDS: i64 = 540;
/// Cached installation tokens are replaced this long before GitHub's expiry.
pub(crate) const APP_TOKEN_REFRESH_SECONDS: i64 = 300;
/// Positive repository → installation bindings. Misses are never cached.
pub(crate) const APP_INSTALLATION_CACHE_SECONDS: u64 = 30 * 60;
pub(crate) const APP_INSTALLATION_CACHE_ENTRIES: usize = 4096;
/// When the binding cache is full of live entries, evict the oldest 1/N of them at once.
pub(crate) const APP_INSTALLATION_CACHE_EVICT_FRACTION: usize = 16;
/// Prune threshold for per-installation token slots. When the map reaches it, inserting a
/// new installation first removes slots with no holder and no reusable token (missing or
/// inside the refresh window); insertion proceeds even if no slots are removed.
pub(crate) const APP_TOKEN_SLOTS: usize = 4096;
