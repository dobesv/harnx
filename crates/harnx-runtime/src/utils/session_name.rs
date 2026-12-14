//! Session ID generation and reservation.
//!
//! Harnx session IDs have two formats:
//! - **Canonical short IDs**: 6-character base64url strings encoding a Unix-seconds
//!   timestamp (e.g., `"A1b2C3"`). Created via [`reserve_short_session_id`] for
//!   collision safety against the canonical NATS metadata store.
//! - **Legacy UUID v7**: 36-character UUIDs (e.g., `"01948a3f-7b1c-7123-8901-abcdef123456"`).
//!   Readers must tolerate both; see `config::session_meta::session_recency_key` for
//!   dual-format decoding.
//!
//! New sessions must reserve a short ID through the canonical metadata store.
//! Do **not** use `nats_worker::new_remote_session_id()` — it returns a raw UUID v7
//! and is test-only. All production paths route through `Config::reserve_new_session_id`,
//! `NatsSession::new` (when `config.session_id` is None), or the HTTP POST endpoint.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn git_branch() -> String {
    Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub fn git_remote() -> Option<String> {
    Command::new("git")
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Encode a Unix timestamp (seconds) as a 6-char base64url session ID.
pub fn encode_timestamp_session_id(seconds: u64) -> String {
    URL_SAFE_NO_PAD.encode((seconds as u32).to_be_bytes())
}

/// A stand-in with the serialized size of any ID the timestamp generator can
/// return. `encode_timestamp_session_id` always encodes exactly four bytes, so
/// every result has the same length, and its base64url alphabet never needs
/// JSON escaping. Size checks that run before reservation measure this value.
pub(crate) fn generated_session_id_size_bound() -> String {
    encode_timestamp_session_id(u64::from(u32::MAX))
}

/// Decode a 6-char base64url session ID back to Unix seconds. Returns None if not a valid short ID.
pub fn decode_timestamp_session_id(id: &str) -> Option<u64> {
    if id.len() != 6 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(id).ok()?;
    let bytes: [u8; 4] = bytes.try_into().ok()?;
    Some(u32::from_be_bytes(bytes) as u64)
}

/// Atomically reserve a collision-safe short session ID in canonical metadata.
pub async fn reserve_short_session_id(
    store: &crate::nats_session_metadata::SessionMetadataStore,
    initializer: &crate::nats_session_metadata::SessionInitializer,
) -> anyhow::Result<String> {
    let mut seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    loop {
        let candidate = encode_timestamp_session_id(seconds);
        let metadata =
            crate::nats_session_metadata::SessionMetadata::new(&candidate, initializer.clone());
        match store.create(&metadata).await? {
            Some(_) => return Ok(candidate),
            None => seconds = seconds.saturating_add(1),
        }
    }
}

/// Replay an allocation from the same starting timestamp. The winning metadata
/// record stores its allocation identity in the same CAS that reserves the ID,
/// so a crash before the invocation checkpoint cannot orphan a new session.
pub async fn reserve_invocation_session_id(
    store: &crate::nats_session_metadata::SessionMetadataStore,
    initializer: &crate::nats_session_metadata::SessionInitializer,
    invocation: &str,
    started_at_ms: u64,
) -> anyhow::Result<String> {
    reserve_invocation_session_id_with_initializer(
        store,
        initializer,
        invocation,
        started_at_ms,
        |initializer| std::future::ready(Ok(initializer)),
    )
    .await
}

/// Prepare initial state once, after checking for a same-invocation reservation.
/// Candidate collisions reuse preparation, never another invocation's record.
/// A failed preparation may reuse only a same-invocation race winner.
pub(crate) async fn reserve_invocation_session_id_with_initializer<F, Fut>(
    store: &crate::nats_session_metadata::SessionMetadataStore,
    initializer: &crate::nats_session_metadata::SessionInitializer,
    invocation: &str,
    started_at_ms: u64,
    prepare: F,
) -> anyhow::Result<String>
where
    F: FnOnce(crate::SessionInitializer) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<crate::SessionInitializer>>,
{
    let reservation = InvocationReservation {
        store,
        initializer,
        invocation,
    };
    // Keep even invoking the callback lazy: an existing reservation must not
    // execute any part of child initialization.
    let mut prepare = std::pin::pin!(async { prepare(initializer.clone()).await });
    let mut prepared = None;
    let mut seconds = std::time::Duration::from_millis(started_at_ms).as_secs();
    loop {
        let candidate = encode_timestamp_session_id(seconds);
        match reservation.existing(&candidate).await? {
            // A replay can find metadata that an earlier attempt committed
            // without its activity; finish the reservation before reusing it.
            ReservationStatus::Own => {
                reservation.confirm_own(&candidate).await?;
                return Ok(candidate);
            }
            ReservationStatus::Occupied => {
                seconds += 1;
                continue;
            }
            ReservationStatus::Vacant => {}
        }
        let initial = match &prepared {
            Some(initial) => initial,
            None => match prepare.as_mut().await {
                Ok(initial) => prepared.insert(initial),
                Err(error) => return reservation.recover_preparation(seconds, error).await,
            },
        };
        if reservation.create(&candidate, initial).await? {
            return Ok(candidate);
        }
        // Recheck this candidate after a competing reservation, including a
        // concurrent observer recovering the very same invocation.
    }
}

enum ReservationStatus {
    Own,
    Occupied,
    Vacant,
}

struct InvocationReservation<'a> {
    store: &'a crate::nats_session_metadata::SessionMetadataStore,
    initializer: &'a crate::SessionInitializer,
    invocation: &'a str,
}

impl InvocationReservation<'_> {
    async fn existing(&self, candidate: &str) -> anyhow::Result<ReservationStatus> {
        let Some(existing) = self
            .store
            .get(&self.initializer.session_key(candidate))
            .await?
        else {
            return Ok(ReservationStatus::Vacant);
        };
        if existing.metadata.creation_invocation.as_deref() != Some(self.invocation) {
            return Ok(ReservationStatus::Occupied);
        }
        existing.metadata.validate_initializer(self.initializer)?;
        Ok(ReservationStatus::Own)
    }

    async fn create(
        &self,
        candidate: &str,
        initial: &crate::SessionInitializer,
    ) -> anyhow::Result<bool> {
        let mut metadata =
            crate::nats_session_metadata::SessionMetadata::new(candidate, initial.clone());
        metadata.creation_invocation = Some(self.invocation.into());
        match self.store.create(&metadata).await {
            Ok(revision) => Ok(revision.is_some()),
            Err(error) => self.recover_failed_create(candidate, error).await,
        }
    }

    /// `store.create` can fail after its metadata write committed (lost ACK,
    /// or activity creation failed and rollback lost to a concurrent edit).
    /// Accept our own record only once its reserved activity exists too.
    async fn recover_failed_create(
        &self,
        candidate: &str,
        error: anyhow::Error,
    ) -> anyhow::Result<bool> {
        match self.existing(candidate).await? {
            ReservationStatus::Own => {
                self.confirm_own(candidate).await?;
                Ok(true)
            }
            ReservationStatus::Occupied => Ok(false),
            ReservationStatus::Vacant => Err(error),
        }
    }

    /// Idempotently complete the two-key reservation for a recovered record.
    async fn confirm_own(&self, candidate: &str) -> anyhow::Result<()> {
        self.store
            .confirm_reserved_activity(&self.initializer.session_key(candidate))
            .await
    }

    /// A concurrent attempt can commit while this attempt's parent read fails.
    /// Scan occupied candidates as usual, but never accept a foreign winner.
    async fn recover_preparation(
        &self,
        mut seconds: u64,
        error: anyhow::Error,
    ) -> anyhow::Result<String> {
        loop {
            let candidate = encode_timestamp_session_id(seconds);
            match self.existing(&candidate).await? {
                ReservationStatus::Own => {
                    self.confirm_own(&candidate).await?;
                    return Ok(candidate);
                }
                ReservationStatus::Occupied => seconds += 1,
                ReservationStatus::Vacant => return Err(error),
            }
        }
    }
}

/// Generate a unique session ID starting from current time, retrying +1 second until exists(candidate) is false.
pub fn generate_session_id(exists: impl Fn(&str) -> bool) -> String {
    let mut seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    loop {
        let candidate = encode_timestamp_session_id(seconds);
        if !exists(&candidate) {
            return candidate;
        }
        seconds = seconds.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_session_id_roundtrip() {
        let seconds = 1_735_689_600_u64;
        let id = encode_timestamp_session_id(seconds);
        assert_eq!(id.len(), 6);
        assert_eq!(decode_timestamp_session_id(&id), Some(seconds));
    }
    #[test]
    fn generated_session_id_size_bound_matches_every_generated_id() {
        let bound = serde_json::to_vec(&generated_session_id_size_bound())
            .unwrap()
            .len();
        // u64 inputs above u32::MAX truncate, so these span the whole domain.
        for seconds in [0, 1, 1_780_000_000, u64::from(u32::MAX), u64::MAX] {
            let id = encode_timestamp_session_id(seconds);
            assert_eq!(serde_json::to_vec(&id).unwrap().len(), bound, "{id}");
            assert_eq!(bound, id.len() + 2, "base64url needs no JSON escaping");
        }
        let generated = generate_session_id(|_| false);
        assert_eq!(serde_json::to_vec(&generated).unwrap().len(), bound);
    }

    #[test]
    fn timestamp_session_id_decode_rejects_invalid_inputs() {
        assert_eq!(decode_timestamp_session_id("short"), None);
        assert_eq!(decode_timestamp_session_id("toolong7"), None);
        assert_eq!(decode_timestamp_session_id("!!!!!!"), None);
    }

    const ORPHAN_SECONDS: u64 = 1_780_000_000;

    /// Seed the half of a reservation a failed create leaves: metadata owned
    /// by `parent/call` with no activity record. Returns `None` (skip) when
    /// `nats-server` is not installed.
    async fn seed_metadata_without_activity() -> anyhow::Result<Option<OrphanReservation>> {
        let Some((url, nats, dir)) = crate::nats_worker::tests::spawn_test_nats().await else {
            eprintln!("skipping: nats-server binary not found");
            return Ok(None);
        };
        let js = async_nats::jetstream::new(async_nats::connect(&url).await?);
        let store = crate::nats_session_metadata::SessionMetadataStore::ensure(&js, 1).await?;
        let initializer = crate::SessionInitializer::named("metis", Default::default());
        let candidate = encode_timestamp_session_id(ORPHAN_SECONDS);
        let key = initializer.session_key(&candidate);
        let mut metadata =
            crate::nats_session_metadata::SessionMetadata::new(&candidate, initializer.clone());
        metadata.creation_invocation = Some("parent/call".into());
        store
            .kv_store()
            .create(
                &crate::nats_session_metadata::metadata_key(&key),
                serde_json::to_vec(&metadata)?.into(),
            )
            .await?;
        assert!(store.get_activity(&key).await?.is_none());
        Ok(Some(OrphanReservation {
            nats,
            _dir: dir,
            store,
            initializer,
            candidate,
            key,
        }))
    }

    struct OrphanReservation {
        nats: crate::nats_worker::tests::TestNatsServer,
        _dir: tempfile::TempDir,
        store: crate::nats_session_metadata::SessionMetadataStore,
        initializer: crate::SessionInitializer,
        candidate: String,
        key: String,
    }

    /// A create whose metadata committed but whose activity is missing (lost
    /// ACK, or failed activity create plus failed rollback) must not be
    /// reported as a finished reservation until activity exists.
    #[tokio::test]
    async fn nats_failed_create_recovery_completes_reserved_activity_for_own_record(
    ) -> anyhow::Result<()> {
        harnx_core::require_nextest();
        let Some(OrphanReservation {
            mut nats,
            _dir,
            store,
            initializer,
            candidate,
            key,
        }) = seed_metadata_without_activity().await?
        else {
            return Ok(());
        };
        let reservation = InvocationReservation {
            store: &store,
            initializer: &initializer,
            invocation: "parent/call",
        };
        let recovered = reservation
            .recover_failed_create(&candidate, anyhow::anyhow!("injected create error"))
            .await?;
        assert!(recovered, "own committed record is the reservation");
        assert!(
            store.get_activity(&key).await?.is_some(),
            "recovery must complete reserved activity before reporting success"
        );

        let foreign = InvocationReservation {
            invocation: "parent/other",
            ..reservation
        };
        assert!(
            !foreign
                .recover_failed_create(&candidate, anyhow::anyhow!("injected create error"))
                .await?
        );
        let _ = nats.kill();
        let _ = nats.wait();
        Ok(())
    }

    /// Replaying the same invocation after a partial create reuses the own
    /// record without re-running preparation, and repairs missing activity.
    #[tokio::test]
    async fn nats_own_reservation_replay_completes_reserved_activity() -> anyhow::Result<()> {
        harnx_core::require_nextest();
        let Some(OrphanReservation {
            mut nats,
            _dir,
            store,
            initializer,
            candidate,
            key,
        }) = seed_metadata_without_activity().await?
        else {
            return Ok(());
        };
        let reserved = reserve_invocation_session_id_with_initializer(
            &store,
            &initializer,
            "parent/call",
            ORPHAN_SECONDS * 1000,
            |_| async { anyhow::bail!("replay must not re-run preparation") },
        )
        .await?;
        assert_eq!(reserved, candidate);
        assert!(
            store.get_activity(&key).await?.is_some(),
            "own-reservation replay must complete reserved activity"
        );
        let _ = nats.kill();
        let _ = nats.wait();
        Ok(())
    }

    #[test]
    fn generate_session_id_retries_on_collision() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let first = encode_timestamp_session_id(now);
        let second = encode_timestamp_session_id(now + 1);
        let generated = generate_session_id(|candidate| candidate == first);

        assert_eq!(generated, second);
        assert!(generated
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }
}
