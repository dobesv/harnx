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
/// The record gets the layout `creation_initializer` resolves for
/// `initializer`; a cohort session skips an ID whose own stream exists.
pub async fn reserve_short_session_id(
    store: &crate::nats_session_metadata::SessionMetadataStore,
    initializer: &crate::nats_session_metadata::SessionInitializer,
) -> anyhow::Result<String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    reserve_short_session_id_from(store, initializer, now).await
}

/// [`reserve_short_session_id`] with `first_second` as the first candidate.
async fn reserve_short_session_id_from(
    store: &crate::nats_session_metadata::SessionMetadataStore,
    initializer: &crate::nats_session_metadata::SessionInitializer,
    first_second: u64,
) -> anyhow::Result<String> {
    let initializer = store.creation_initializer(initializer)?;
    let mut seconds = first_second;
    loop {
        let candidate = encode_timestamp_session_id(seconds);
        seconds = seconds.saturating_add(1);
        if own_stream_blocks(store, &initializer, &candidate).await? {
            continue;
        }
        let metadata =
            crate::nats_session_metadata::SessionMetadata::new(&candidate, initializer.clone());
        if store.create(&metadata).await?.is_some() {
            make_cohort_record_legacy_if_own_stream(store, &metadata).await;
            return Ok(candidate);
        }
    }
}

/// Whether a new session asking for `initializer`'s layout can't be a cohort
/// session at the generated ID `candidate` because the key's own
/// `SESSION_<hash>` stream exists. A cohort session never has a stream of
/// its own, and every operation that looks at that stream first would take
/// it for a legacy one. A short ID is skipped for another, which is free; an
/// invocation's session takes the ID as a legacy session instead, so a
/// replay that scans from the same start finds its record there. A legacy
/// session's log is that stream, so it never blocks one.
async fn own_stream_blocks(
    store: &crate::nats_session_metadata::SessionMetadataStore,
    initializer: &crate::SessionInitializer,
    candidate: &str,
) -> anyhow::Result<bool> {
    if initializer.log_layout() != crate::session_log_layout::SessionLogLayout::Cohort {
        return Ok(false);
    }
    crate::nats_session_log::NatsSessionLog::new(
        store.jetstream().clone(),
        initializer.session_key(candidate),
    )
    .own_stream_exists()
    .await
}

/// After this call created `created`, check whether the key's own
/// `SESSION_<hash>` stream exists after all, and if so make the record a
/// legacy one, whose log that stream is. Answers the record as stored after
/// that rewrite, at its new revision, and `None` when it left the record
/// alone. A handle that may create that stream reads the record before it
/// creates one, and can have read it before this record existed; this
/// lookup, made after the write, catches a create that came later. It is
/// the rule `claim_layout` applies when it sees the stream before the
/// write: a key whose own stream exists gets a legacy session. The creator
/// has not returned the session yet, but another process that knows the ID
/// can read the record between its write and this rewrite, such as the
/// stream creator retrying after its "read its record again" error, and
/// write entry 1 under the cohort prefix; its later appends follow that
/// entry, while every other process reads the legacy record and the own
/// stream. The rewrite happens only while the record still names the
/// location this call wrote, so a record that has since been replaced is
/// left alone. Nothing is deleted, so a message already in the stream stays
/// the session's entry. A failed lookup or rewrite is logged and leaves the
/// cohort record as created: it is written and valid.
///
/// Only for a record this call is known to have created: after a lost
/// acknowledgement the record found may be another creator's, already in
/// use, and making it legacy would orphan the entries in its cohort log.
pub(crate) async fn make_cohort_record_legacy_if_own_stream(
    store: &crate::nats_session_metadata::SessionMetadataStore,
    created: &crate::nats_session_metadata::SessionMetadata,
) -> Option<crate::nats_session_metadata::MetadataRecord> {
    let location = crate::nats_session_metadata::session_log_location(created).ok()??;
    let key = created.storage_key();
    let session_log = crate::nats_session_log::NatsSessionLog::new(store.jetstream().clone(), &key);
    match session_log.own_stream_exists().await {
        Ok(true) => {}
        Ok(false) => return None,
        Err(error) => {
            log::warn!("Created cohort session '{key}', but looking for a stream of its own failed: {error:#}");
            return None;
        }
    }
    let rewritten = store
        .patch_if_stored(&key, |metadata| {
            if crate::nats_session_metadata::session_log_location(metadata)?.as_ref()
                != Some(&location)
            {
                return Ok(false);
            }
            metadata
                .extensions
                .remove(crate::nats_session_metadata::SESSION_LOG_NAMESPACE);
            Ok(true)
        })
        .await;
    rewritten.unwrap_or_else(|error| {
        log::warn!("Created cohort session '{key}' beside a stream of its own, but making it legacy failed: {error:#}");
        None
    })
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
/// A failed preparation may reuse only a same-invocation race winner. The
/// candidate is checked again once preparation completes, since another
/// attempt may have taken it meanwhile. The scan skips only candidates that
/// hold another invocation's record: a cohort session whose candidate has a
/// stream of its own takes that candidate as a legacy session. Skipping it
/// would leave the candidate without a record, the orphan-stream sweep could
/// later remove that stream, and a replay would then find the candidate
/// vacant and create a second session for the same invocation.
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
        // Resolved once, after preparation, so a replay that finds its own
        // record never reaches the agent name check.
        let Some(initial) = &prepared else {
            match prepare
                .as_mut()
                .await
                .and_then(|initial| store.creation_initializer(&initial))
            {
                Ok(initial) => prepared = Some(initial),
                Err(error) => return reservation.recover_preparation(seconds, error).await,
            }
            // Preparation awaits I/O, during which another attempt can take
            // this candidate: check it again.
            continue;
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
    /// A candidate without a record is `Vacant`, whatever streams exist:
    /// only a record moves the scan on. A skip for a stream would leave the
    /// candidate without a record, so the orphan-stream sweep, which removes
    /// `SESSION_` streams that have none, could later remove that stream,
    /// and a replay would then find the candidate vacant and create a second
    /// session for the same invocation. [`Self::create`] decides the layout
    /// instead.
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

    /// Create `candidate`'s record from `initial`, a legacy one when a
    /// cohort session was asked for but the key's own stream exists, as
    /// `claim_layout` does for a named session.
    async fn create(
        &self,
        candidate: &str,
        initial: &crate::SessionInitializer,
    ) -> anyhow::Result<bool> {
        let own_stream = own_stream_blocks(self.store, initial, candidate).await;
        self.create_after_lookup(candidate, initial, own_stream)
            .await
    }

    /// [`Self::create`] with the answer of its lookup of the key's own
    /// stream. A failed lookup recovers like a failed create: another
    /// attempt for the same invocation can have taken the candidate while
    /// this one looked, and returning the lookup's error then would fail a
    /// call whose session is already reserved.
    async fn create_after_lookup(
        &self,
        candidate: &str,
        initial: &crate::SessionInitializer,
        own_stream: anyhow::Result<bool>,
    ) -> anyhow::Result<bool> {
        let own_stream = match own_stream {
            Ok(own_stream) => own_stream,
            Err(error) => return self.recover_failed_create(candidate, error).await,
        };
        let initial = if own_stream {
            initial
                .clone()
                .with_log_layout(crate::session_log_layout::SessionLogLayout::Legacy)?
        } else {
            initial.clone()
        };
        let mut metadata =
            crate::nats_session_metadata::SessionMetadata::new(candidate, initial.clone());
        metadata.creation_invocation = Some(self.invocation.into());
        match self.store.create(&metadata).await {
            Ok(Some(_)) => {
                make_cohort_record_legacy_if_own_stream(self.store, &metadata).await;
                Ok(true)
            }
            Ok(None) => Ok(false),
            Err(error) => self.recover_failed_create(candidate, error).await,
        }
    }

    /// `store.create` can fail after its metadata write committed (lost ACK,
    /// or activity creation failed and rollback lost to a concurrent edit),
    /// and the lookup before it can fail after another attempt's write.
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

    impl OrphanReservation {
        fn reservation<'a>(&'a self, invocation: &'a str) -> InvocationReservation<'a> {
            InvocationReservation {
                store: &self.store,
                initializer: &self.initializer,
                invocation,
            }
        }

        /// What `create` answers for `candidate` when its lookup of the
        /// key's own stream fails.
        async fn create_after_failed_lookup(
            &self,
            invocation: &str,
            candidate: &str,
        ) -> anyhow::Result<bool> {
            self.reservation(invocation)
                .create_after_lookup(
                    candidate,
                    &self.initializer,
                    Err(anyhow::anyhow!("injected lookup error")),
                )
                .await
        }
    }

    /// Another attempt for the same invocation took the candidate, then this
    /// attempt's lookup of the key's own stream fails: the session is
    /// reserved, so the lookup's error must not fail the call. Only a
    /// candidate still free returns that error.
    #[tokio::test]
    async fn nats_failed_own_stream_lookup_recovers_the_invocations_record() -> anyhow::Result<()> {
        harnx_core::require_nextest();
        let Some(mut seeded) = seed_metadata_without_activity().await? else {
            return Ok(());
        };
        let taken = seeded.candidate.clone();
        assert!(
            seeded
                .create_after_failed_lookup("parent/call", &taken)
                .await?
        );
        assert!(seeded.store.get_activity(&seeded.key).await?.is_some());
        assert!(
            !seeded
                .create_after_failed_lookup("parent/other", &taken)
                .await?
        );
        let free = encode_timestamp_session_id(ORPHAN_SECONDS + 1);
        let error = seeded
            .create_after_failed_lookup("parent/call", &free)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "injected lookup error");
        let free_key = seeded.initializer.session_key(&free);
        assert!(seeded.store.get(&free_key).await?.is_none());
        let _ = seeded.nats.kill();
        let _ = seeded.nats.wait();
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

    const FIRST_SECOND: u64 = 1_780_000_100;

    /// A broker and its metadata store; `None` (skip) without `nats-server`.
    async fn creation_broker() -> anyhow::Result<
        Option<(
            crate::nats_test_common::NatsServerHandle,
            crate::nats_session_metadata::SessionMetadataStore,
        )>,
    > {
        let Some(server) = crate::nats_test_common::spawn_nats_server().await? else {
            return Ok(None);
        };
        let js = async_nats::jetstream::new(async_nats::connect(server.url()).await?);
        let store = crate::nats_session_metadata::SessionMetadataStore::ensure(&js, 1).await?;
        Ok(Some((server, store)))
    }

    /// Create the empty `SESSION_<hash>` stream reading `candidate` before
    /// it has a record leaves behind.
    async fn seed_own_stream(
        store: &crate::nats_session_metadata::SessionMetadataStore,
        initializer: &crate::SessionInitializer,
        candidate: &str,
    ) -> anyhow::Result<()> {
        let key = initializer.session_key(candidate);
        store
            .jetstream()
            .create_stream(async_nats::jetstream::stream::Config {
                name: crate::nats_session_log::stream_name_for_session(&key),
                subjects: vec![crate::nats_session_log::subject_for_session(&key)],
                ..Default::default()
            })
            .await?;
        Ok(())
    }

    /// A broker whose first candidate, `FIRST_SECOND`, has an empty stream
    /// of its own and no record, with a cohort initializer for one agent.
    struct SeededCandidate {
        _server: crate::nats_test_common::NatsServerHandle,
        store: crate::nats_session_metadata::SessionMetadataStore,
        cohort: crate::SessionInitializer,
        first: String,
    }

    async fn seeded_candidate() -> anyhow::Result<Option<SeededCandidate>> {
        harnx_core::require_nextest();
        let Some((server, store)) = creation_broker().await? else {
            return Ok(None);
        };
        let cohort = crate::SessionInitializer::named("alpha", Default::default())
            .with_log_layout(crate::session_log_layout::SessionLogLayout::Cohort)?;
        let first = encode_timestamp_session_id(FIRST_SECOND);
        seed_own_stream(&store, &cohort, &first).await?;
        Ok(Some(SeededCandidate {
            _server: server,
            store,
            cohort,
            first,
        }))
    }

    async fn recorded_location(
        store: &crate::nats_session_metadata::SessionMetadataStore,
        initializer: &crate::SessionInitializer,
        id: &str,
    ) -> anyhow::Result<Option<crate::session_log_layout::CohortLocation>> {
        let record = store
            .get(&initializer.session_key(id))
            .await?
            .expect("the reservation created a record");
        crate::nats_session_metadata::session_log_location(&record.metadata)
    }

    /// A generated ID is skipped for a cohort session when its key's own
    /// stream exists, since another ID is free; a legacy session's log is
    /// that stream, so it takes the ID.
    #[tokio::test]
    async fn nats_short_reservation_skips_an_id_whose_own_stream_exists() -> anyhow::Result<()> {
        let Some(SeededCandidate {
            _server,
            store,
            cohort,
            first,
        }) = seeded_candidate().await?
        else {
            return Ok(());
        };
        let legacy = cohort
            .clone()
            .with_log_layout(crate::session_log_layout::SessionLogLayout::Legacy)?;

        let reserved = reserve_short_session_id_from(&store, &cohort, FIRST_SECOND).await?;
        assert_eq!(reserved, encode_timestamp_session_id(FIRST_SECOND + 1));
        assert!(recorded_location(&store, &cohort, &reserved)
            .await?
            .is_some());

        let reserved = reserve_short_session_id_from(&store, &legacy, FIRST_SECOND).await?;
        assert_eq!(reserved, first);
        assert!(recorded_location(&store, &legacy, &reserved)
            .await?
            .is_none());

        let name = "a".repeat(101);
        let unnamable = crate::SessionInitializer::named(name.clone(), Default::default())
            .with_log_layout(crate::session_log_layout::SessionLogLayout::Cohort)?;
        let message = reserve_short_session_id_from(&store, &unnamable, FIRST_SECOND)
            .await
            .expect_err("an unnamable agent's session must be refused")
            .to_string();
        assert!(
            message.contains(&format!("cannot create a session for agent '{name}'")),
            "{message}"
        );
        assert!(message.contains("longer than 100 bytes"), "{message}");
        Ok(())
    }

    /// Replay `parent/call`'s reservation from `started_at_ms` with a
    /// preparation that counts its calls, and return the ID and the count.
    async fn replay_counting_preparation(
        store: &crate::nats_session_metadata::SessionMetadataStore,
        initializer: &crate::SessionInitializer,
        started_at_ms: u64,
    ) -> anyhow::Result<(String, usize)> {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let replayed = reserve_invocation_session_id_with_initializer(
            store,
            initializer,
            "parent/call",
            started_at_ms,
            |_| {
                calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                async { anyhow::bail!("a replay must not prepare the session again") }
            },
        )
        .await?;
        Ok((replayed, calls.into_inner()))
    }

    /// An invocation's cohort session whose first candidate has a stream of
    /// its own takes that candidate as a legacy session, and a replay finds
    /// it there without running any part of preparation. The scan looks only
    /// at records, so the replay still finds it with the stream gone, rather
    /// than creating a second session there.
    #[tokio::test]
    async fn nats_invocation_reservation_takes_an_id_whose_own_stream_exists_as_legacy(
    ) -> anyhow::Result<()> {
        let Some(SeededCandidate {
            _server,
            store,
            cohort,
            first,
        }) = seeded_candidate().await?
        else {
            return Ok(());
        };
        let started_at_ms = FIRST_SECOND * 1000;

        let reserved =
            reserve_invocation_session_id(&store, &cohort, "parent/call", started_at_ms).await?;
        assert_eq!(reserved, first);
        assert!(recorded_location(&store, &cohort, &reserved)
            .await?
            .is_none());
        let replayed = replay_counting_preparation(&store, &cohort, started_at_ms).await?;
        assert_eq!(replayed, (first.clone(), 0));

        store
            .jetstream()
            .delete_stream(crate::nats_session_log::stream_name_for_session(
                &cohort.session_key(&first),
            ))
            .await?;
        let replayed = replay_counting_preparation(&store, &cohort, started_at_ms).await?;
        assert_eq!(replayed, (first, 0));
        Ok(())
    }

    /// A stream of the candidate's own appears while this attempt prepares,
    /// a concurrent attempt of the same invocation takes that candidate as
    /// a legacy session, and this attempt's preparation fails: recovery
    /// finds the winner instead of returning the error.
    #[tokio::test]
    async fn nats_failed_preparation_recovers_a_winner_at_an_id_with_its_own_stream(
    ) -> anyhow::Result<()> {
        let Some(SeededCandidate {
            _server,
            store,
            cohort,
            ..
        }) = seeded_candidate().await?
        else {
            return Ok(());
        };
        let second = FIRST_SECOND + 10;
        let started_at_ms = second * 1000;
        let candidate = encode_timestamp_session_id(second);
        let reserved = reserve_invocation_session_id_with_initializer(
            &store,
            &cohort,
            "parent/call",
            started_at_ms,
            |_| async {
                seed_own_stream(&store, &cohort, &candidate).await?;
                let winner =
                    reserve_invocation_session_id(&store, &cohort, "parent/call", started_at_ms)
                        .await?;
                assert_eq!(winner, candidate);
                anyhow::bail!("this attempt's preparation fails")
            },
        )
        .await?;
        assert_eq!(reserved, candidate);
        assert!(recorded_location(&store, &cohort, &reserved)
            .await?
            .is_none());
        Ok(())
    }

    /// Reserve for `parent/call` from the start of `second`, with `prepare`
    /// as preparation.
    async fn reserve_from_second<F, Fut>(
        store: &crate::nats_session_metadata::SessionMetadataStore,
        initializer: &crate::SessionInitializer,
        second: u64,
        prepare: F,
    ) -> anyhow::Result<String>
    where
        F: FnOnce(crate::SessionInitializer) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<crate::SessionInitializer>>,
    {
        reserve_invocation_session_id_with_initializer(
            store,
            initializer,
            "parent/call",
            second * 1000,
            prepare,
        )
        .await
    }

    /// This attempt finds a candidate vacant, and while it prepares, the
    /// candidate's own stream appears, or a concurrent attempt of the same
    /// invocation reserves it. Once prepared, this attempt checks the
    /// candidate again: it takes the first as a legacy session, and finds
    /// the concurrent attempt's record at the second, so both attempts
    /// return the one reservation.
    #[tokio::test]
    async fn nats_prepared_attempt_rechecks_a_candidate_changed_while_it_prepared(
    ) -> anyhow::Result<()> {
        let Some(SeededCandidate {
            _server,
            store,
            cohort,
            ..
        }) = seeded_candidate().await?
        else {
            return Ok(());
        };
        // Clear of the seeded candidate and the race test's candidates.
        let [streamed, taken] = [FIRST_SECOND + 20, FIRST_SECOND + 30];
        let with_stream = encode_timestamp_session_id(streamed);
        let reserved = reserve_from_second(&store, &cohort, streamed, |initializer| async {
            seed_own_stream(&store, &cohort, &with_stream).await?;
            Ok(initializer)
        })
        .await?;
        assert_eq!(reserved, with_stream);
        assert!(recorded_location(&store, &cohort, &reserved)
            .await?
            .is_none());

        let winner = std::sync::Mutex::new(None);
        let reserved = reserve_from_second(&store, &cohort, taken, |initializer| async {
            let concurrent =
                reserve_invocation_session_id(&store, &cohort, "parent/call", taken * 1000);
            *winner.lock().unwrap() = Some(concurrent.await?);
            Ok(initializer)
        })
        .await?;
        assert_eq!(reserved, encode_timestamp_session_id(taken));
        assert_eq!(winner.into_inner().unwrap(), Some(reserved.clone()));
        assert!(recorded_location(&store, &cohort, &reserved)
            .await?
            .is_some());
        Ok(())
    }

    /// A cohort record this call created, for `FIRST_SECOND + offset`.
    async fn created_cohort_record(
        store: &crate::nats_session_metadata::SessionMetadataStore,
        cohort: &crate::SessionInitializer,
        offset: u64,
    ) -> anyhow::Result<crate::nats_session_metadata::SessionMetadata> {
        let id = encode_timestamp_session_id(FIRST_SECOND + offset);
        let metadata = crate::nats_session_metadata::SessionMetadata::new(&id, cohort.clone());
        anyhow::ensure!(store.create(&metadata).await?.is_some(), "{id} was taken");
        Ok(metadata)
    }

    /// The record creator's check after its write. Without a stream of the
    /// key's own it leaves the cohort record alone. With one, it makes the
    /// record legacy, at a new revision, but only while the record still
    /// names the location this call wrote: one replaced by another
    /// incarnation's is left alone. No reservation leaves a gap between its
    /// lookup and its write to create the stream in, so this calls the check
    /// directly.
    #[tokio::test]
    async fn nats_the_record_creator_makes_only_its_own_new_record_legacy() -> anyhow::Result<()> {
        let Some(SeededCandidate {
            _server,
            store,
            cohort,
            ..
        }) = seeded_candidate().await?
        else {
            return Ok(());
        };
        let created = created_cohort_record(&store, &cohort, 40).await?;
        let id = created.session_id.clone();
        assert!(make_cohort_record_legacy_if_own_stream(&store, &created)
            .await
            .is_none());
        assert!(recorded_location(&store, &cohort, &id).await?.is_some());
        let before = store.get(&created.storage_key()).await?.unwrap().revision;
        seed_own_stream(&store, &cohort, &id).await?;
        let rewritten = make_cohort_record_legacy_if_own_stream(&store, &created)
            .await
            .expect("the record was made legacy");
        assert!(crate::nats_session_metadata::session_log_location(&rewritten.metadata)?.is_none());
        let stored = store.get(&created.storage_key()).await?.unwrap();
        assert_eq!(rewritten.revision, stored.revision);
        assert!(
            stored.revision > before,
            "revision {before} -> {}",
            stored.revision
        );
        assert!(recorded_location(&store, &cohort, &id).await?.is_none());

        let overwritten = created_cohort_record(&store, &cohort, 50).await?;
        let replacement = crate::nats_session_metadata::SessionMetadata::new(
            &overwritten.session_id,
            cohort.clone(),
        );
        let replaced = crate::nats_session_metadata::session_log_location(&replacement)?;
        assert_ne!(
            replaced,
            crate::nats_session_metadata::session_log_location(&overwritten)?
        );
        store
            .kv_store()
            .put(
                crate::nats_session_metadata::metadata_key(&overwritten.storage_key()),
                serde_json::to_vec(&replacement)?.into(),
            )
            .await?;
        seed_own_stream(&store, &cohort, &overwritten.session_id).await?;
        assert!(
            make_cohort_record_legacy_if_own_stream(&store, &overwritten)
                .await
                .is_none()
        );
        assert_eq!(
            recorded_location(&store, &cohort, &overwritten.session_id).await?,
            replaced
        );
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
