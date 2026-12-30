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
pub(crate) const CACHE_IDLE_SECONDS: u64 = 14 * 86_400;
/// Deadline for a cold clone or warm fetch, enforced by the git supervisor even when the
/// service dies. Other git commands keep `GIT_TIMEOUT_SECONDS`.
pub(crate) const FETCH_TIMEOUT_SECONDS: u64 = 30 * 60;
/// Between SIGTERM and SIGKILL when the supervisor's deadline fires.
pub(crate) const GIT_KILL_GRACE_MILLIS: u64 = 2_000;
/// Abort a transfer slower than this many bytes per second for `HTTP_LOW_SPEED_SECONDS`.
pub(crate) const HTTP_LOW_SPEED_BYTES: u64 = 1024;
pub(crate) const HTTP_LOW_SPEED_SECONDS: u64 = 60;
/// Backoff bounds while polling a file lock without blocking a Tokio worker.
pub(crate) const LOCK_POLL_MIN_MILLIS: u64 = 5;
pub(crate) const LOCK_POLL_MAX_MILLIS: u64 = 100;
/// A request re-elects after losing a race with eviction at most this many times.
pub(crate) const CACHE_ACQUIRE_ATTEMPTS: usize = 3;
/// How long a cold publish keeps trying the read lock of the still-absent repo.
pub(crate) const COLD_PUBLISH_WAIT_MILLIS: u64 = 10_000;
/// How long a request waits on a writer job before answering 503 `preparing`.
pub(crate) const PREPARE_WAIT_MILLIS: u64 = 3_000;
/// Retry hint sent with 503 `preparing`.
pub(crate) const PREPARING_RETRY_SECONDS: u64 = 2;
/// Detached writer jobs one process runs at once; further mutations answer `preparing`.
pub(crate) const WRITER_JOBS: usize = 4;
/// A failed clone or fetch is not retried for the same work until this long has passed.
pub(crate) const PREPARE_FAILURE_BACKOFF_SECONDS: u64 = 180;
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
pub(crate) const HTTP_REQUESTS: usize = 32;
pub(crate) const HTTP_BODY_BYTES: usize = 128 * KIB;
/// For `POST .../submissions` only: 300 acknowledged threads take about 51 KiB, and a 16 KiB message
/// can grow to 96 KiB when escaped.
pub(crate) const SUBMISSION_BODY_BYTES: usize = 256 * KIB;
pub(crate) const HTTP_URL_BYTES: usize = 64 * KIB;
pub(crate) const HTTP_RESPONSE_BYTES: usize = 8 * MIB;
pub(crate) const HTTP_DEADLINE_SECONDS: u64 = 180;
/// All GitHub calls behind one `reviews_link`; leaves headroom inside the 60 s tool timeout.
pub(crate) const LINK_GITHUB_SECONDS: u64 = 40;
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
pub(crate) const NUMSTAT_FIELDS: usize = 3;
// Windows FILE_FLAG_OPEN_REPARSE_POINT: inspect the link, never open its target.
#[cfg(windows)]
pub(crate) const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

pub const GITHUB_LOGIN_BYTES: usize = 128;
