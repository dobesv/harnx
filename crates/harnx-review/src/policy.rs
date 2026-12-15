// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared defaults and wire/storage bounds. Keep policy values named at enforcement sites.

pub(crate) const KIB: usize = 1024;
pub(crate) const MIB: usize = KIB * KIB;
pub(crate) const GIB: u64 = (MIB as u64) * (KIB as u64);
pub(crate) const GIT_TIMEOUT_SECONDS: u64 = 120;
pub(crate) const GIT_PROCESSES: usize = 4;
pub(crate) const GIT_OUTPUT_BYTES: usize = 8 * MIB;
pub(crate) const RENDER_FILE_BYTES: usize = MIB;
pub(crate) const COMPARE_FILES: usize = 2_000;
pub(crate) const TREE_FILES: usize = 20_000;
pub(crate) const WORKTREE_BYTES: u64 = 128 * MIB as u64;
pub(crate) const REPOSITORY_BYTES: u64 = 2 * GIB;
pub(crate) const CACHE_BYTES: u64 = 10 * GIB;
pub(crate) const CACHE_REPOSITORIES: usize = 128;
pub(crate) const CACHE_IDLE_SECONDS: u64 = 7 * 86_400;
pub(crate) const FETCH_INTERVAL_SECONDS: u64 = 30;
pub(crate) const SIDECAR_BYTES: usize = 4 * KIB;
pub(crate) const CACHE_DIRECTORY_COUNT: usize = 4096;
pub(crate) const CACHE_FILE_COUNT: usize = 1_000_000;
pub(crate) const DISK_POLL_MILLIS: u64 = 200;
pub(crate) const IO_BUFFER_BYTES: usize = 8 * KIB;
pub(crate) const UTF8_MAX_CHARACTER_BYTES: usize = 4;
pub(crate) const TEXT_DIFF_MILLIS: u64 = 100;
pub(crate) const PATCH_CONTEXT_LINES: usize = 3;
pub(crate) const PATCH_SIZE_MULTIPLIER: usize = 3;
pub(crate) const QUOTE_LINE_SPAN: u32 = 200;
pub(crate) const QUOTE_BYTES: usize = 16 * KIB;
pub(crate) const GITHUB_CONNECT_SECONDS: u64 = 10;
pub(crate) const GITHUB_REQUEST_SECONDS: u64 = 30;
pub(crate) const GITHUB_REDIRECTS: usize = 3;
pub(crate) const GITHUB_RESPONSE_BYTES: usize = MIB;
pub(crate) const CREDENTIAL_BYTES: usize = 16 * KIB;
pub(crate) const APP_KEY_BYTES: usize = 64 * KIB;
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
pub(crate) const HTTP_REQUESTS: usize = 32;
pub(crate) const HTTP_BODY_BYTES: usize = 128 * KIB;
pub(crate) const HTTP_URL_BYTES: usize = 64 * KIB;
pub(crate) const HTTP_RESPONSE_BYTES: usize = 8 * MIB;
pub(crate) const HTTP_DEADLINE_SECONDS: u64 = 180;
pub(crate) const REPO_COMPONENT_BYTES: usize = 100;
pub(crate) const REF_BYTES: usize = 255;
pub(crate) const GIT_OID_HEX_BYTES: usize = 40;
/// GitHub returns up to 100 branch tips per GraphQL page.
pub(crate) const GITHUB_HEAD_PAGES: usize = 40;
pub(crate) const GITHUB_HEADS_PER_PAGE: usize = 100;
pub(crate) const PATH_BYTES: usize = 4096;
pub(crate) const MAPPING_BYTES: usize = 256;
pub(crate) const FINGERPRINT_HEX_BYTES: usize = 64;
pub(crate) const TREE_METADATA_FIELDS: usize = 4;
pub(crate) const RAW_RENAME_FIELDS: usize = 3;
pub(crate) const NUMSTAT_FIELDS: usize = 3;
// Windows FILE_FLAG_OPEN_REPARSE_POINT: inspect the link, never open its target.
#[cfg(windows)]
pub(crate) const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

pub const GITHUB_LOGIN_BYTES: usize = 128;
