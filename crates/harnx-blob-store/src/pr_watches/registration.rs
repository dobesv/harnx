//! Registering and renewing watches.

use super::record::{check_storage_key, encode, unavailable, watch_key};
use super::{PrWatch, PrWatches, StoredPrWatch, WriteError, RECORD_VERSION};
use async_nats::jetstream::kv;
use chrono::{DateTime, Utc};
use serde_json::Value;

/// Writes retried on a lost race inside [`PrWatches::upsert_registration`]
/// before it reports a conflict.
const UPSERT_ATTEMPTS: usize = 8;

/// What a registration asks for.
#[derive(Clone, Debug)]
pub struct Registration {
    pub storage_key: String,
    pub session_id: String,
    pub agent: Option<String>,
    pub session_created_at: DateTime<Utc>,
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub pr_url: String,
    pub route: Value,
    pub now: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Baseline cursors for a new or replaced record. Ignored on renewal.
    pub cursors: Value,
    pub next_poll_at: DateTime<Utc>,
}

/// What [`PrWatches::upsert_registration`] did to the stored record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistrationKind {
    /// No live record existed; a new one was written.
    Created,
    /// The same session incarnation registered again: route, expiry and
    /// schedule were refreshed, and generation, cursors and pending kept.
    Renewed,
    /// A different incarnation of the session (recreated under the same id)
    /// registered: the old record was replaced by a new generation with no
    /// pending batch.
    Replaced,
}

/// Outcome of [`PrWatches::upsert_registration`].
#[derive(Clone, Debug, PartialEq)]
pub struct Registered {
    pub stored: StoredPrWatch,
    pub kind: RegistrationKind,
}

impl From<Registration> for PrWatch {
    /// A new record: fresh generation, no pending batch, baseline cursors.
    fn from(registration: Registration) -> Self {
        Self {
            version: RECORD_VERSION,
            storage_key: registration.storage_key,
            session_id: registration.session_id,
            agent: registration.agent,
            session_created_at: registration.session_created_at,
            owner: registration.owner,
            repo: registration.repo,
            number: registration.number,
            pr_url: registration.pr_url,
            route: registration.route,
            created_at: registration.now,
            expires_at: registration.expires_at,
            generation: uuid::Uuid::new_v4().simple().to_string(),
            batch_seq: 0,
            pending: None,
            cursors: registration.cursors,
            last_error: None,
            last_activity_at: registration.now,
            next_poll_at: registration.next_poll_at,
        }
    }
}

impl PrWatch {
    /// The record after the same session incarnation registered again.
    fn renewed(&self, registration: &Registration) -> Self {
        Self {
            route: registration.route.clone(),
            expires_at: registration.expires_at,
            last_activity_at: registration.now,
            next_poll_at: registration.next_poll_at,
            ..self.clone()
        }
    }
}

/// The record to write for `registration`, given the live one if any.
fn plan(
    current: Option<&StoredPrWatch>,
    registration: &Registration,
) -> (PrWatch, RegistrationKind) {
    let Some(current) = current else {
        return (registration.clone().into(), RegistrationKind::Created);
    };
    if current.watch.session_created_at == registration.session_created_at {
        (
            current.watch.renewed(registration),
            RegistrationKind::Renewed,
        )
    } else {
        (registration.clone().into(), RegistrationKind::Replaced)
    }
}

/// One read-plan-write round; `Conflict` when another writer got in first.
async fn register_once(
    store: &kv::Store,
    key: &str,
    registration: &Registration,
) -> Result<Registered, WriteError> {
    let current = PrWatches::read(store, key).await.map_err(unavailable)?;
    let (watch, kind) = plan(current.as_ref(), registration);
    let bytes = encode(&watch).map_err(unavailable)?;
    let revision = PrWatches::write(store, key, bytes, current.map(|c| c.revision)).await?;
    Ok(Registered {
        stored: StoredPrWatch { watch, revision },
        kind,
    })
}

impl PrWatches {
    /// Register a watch, or renew it.
    ///
    /// - No live record: writes a new one with a fresh generation, no pending
    ///   batch and `registration.cursors` as its baseline.
    /// - Same `session_created_at`: refreshes route, `expires_at`,
    ///   `last_activity_at` (= `now`) and `next_poll_at`, keeping generation,
    ///   batch sequence, cursors and pending batch.
    /// - Different `session_created_at`: the session was recreated under the
    ///   same id, so the record is replaced as a new watch (new generation,
    ///   baseline cursors, no pending batch).
    ///
    /// Retries a lost race a few times, then reports [`WriteError::Conflict`].
    pub async fn upsert_registration(
        &self,
        registration: &Registration,
    ) -> Result<Registered, WriteError> {
        check_storage_key(&registration.storage_key).map_err(unavailable)?;
        let store = self.writable_store().await?;
        let key = watch_key(
            &registration.storage_key,
            &registration.owner,
            &registration.repo,
            registration.number,
        );
        let mut outcome = Err(WriteError::Conflict);
        for _ in 0..UPSERT_ATTEMPTS {
            outcome = register_once(store, &key, registration).await;
            if !matches!(outcome, Err(WriteError::Conflict)) {
                break;
            }
        }
        outcome
    }
}
