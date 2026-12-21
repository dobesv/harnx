// SPDX-License-Identifier: MIT OR Apache-2.0

//! Idempotency keys for comment and reply creation.
//!
//! A client can lose the response to a create/reply (aborted fetch, dropped connection) after the
//! server committed it, then retry the same draft. Records live inside the review document, so
//! the check and the write share one CAS update and every replica sees the same records.

use super::{
    digest,
    model::{IdempotencyRecord, ReviewAuthor, ReviewDoc},
};
use crate::error::{Error, Result};
use axum::http::{HeaderMap, StatusCode};
use serde::Serialize;

pub(super) const HEADER: &str = "idempotency-key";
/// Most recent keyed writes kept per review. A retry only needs to outlive the writes that land
/// between a lost response and the user retrying, so a small bound keeps the 512 KiB document
/// budget for feedback.
pub(super) const RECORDS: usize = 128;
const KEY_BYTES: usize = 128;
/// Room `fit` leaves under the record limit: NATS counts the CAS update's headers against the
/// message size too, so a document packed to the exact byte limit can still be refused.
const FIT_HEADROOM: usize = 4 * 1024;

/// Client key bound to its actor, operation and request content.
pub struct Idempotency {
    key: String,
    request: String,
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Scope<'a> {
    Create {
        actor: ActorKey<'a>,
        key: &'a str,
    },
    Reply {
        actor: ActorKey<'a>,
        comment: &'a str,
        key: &'a str,
    },
}

/// Identity without display names: a GitHub login can change while the user id can't.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ActorKey<'a> {
    Github { id: u64 },
    Machine { principal: &'a str },
}
impl<'a> From<&'a ReviewAuthor> for ActorKey<'a> {
    fn from(author: &'a ReviewAuthor) -> Self {
        match author {
            ReviewAuthor::Github { github_user_id, .. } => Self::Github {
                id: *github_user_id,
            },
            ReviewAuthor::Machine { principal } => Self::Machine { principal },
        }
    }
}

/// Reads the optional `Idempotency-Key` header. Absent means the request is not deduplicated.
pub fn header(headers: &HeaderMap) -> Result<Option<&str>> {
    let mut values = headers.get_all(HEADER).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .ok()
        .filter(|value| values.next().is_none() && valid_key(value))
        .ok_or_else(|| {
            Error::invalid("Idempotency-Key must be one header of 1-128 [A-Za-z0-9._:-] characters")
        })?;
    Ok(Some(value))
}

fn valid_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= KEY_BYTES
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

impl Idempotency {
    pub fn create(actor: &ReviewAuthor, key: &str, request: &impl Serialize) -> Result<Self> {
        Self::new(
            &Scope::Create {
                actor: actor.into(),
                key,
            },
            request,
        )
    }
    pub fn reply(
        actor: &ReviewAuthor,
        comment: &str,
        key: &str,
        request: &impl Serialize,
    ) -> Result<Self> {
        Self::new(
            &Scope::Reply {
                actor: actor.into(),
                comment,
                key,
            },
            request,
        )
    }
    fn new(scope: &Scope<'_>, request: &impl Serialize) -> Result<Self> {
        Ok(Self {
            // Stored digests keep raw client keys and actor ids out of the shared document.
            key: digest(scope)?,
            request: digest(request)?,
        })
    }

    /// Whether `doc` already holds the write for this key. A key seen with other request
    /// content is an error, so an edited draft can't be silently answered with its old text.
    pub(super) fn seen(&self, doc: &ReviewDoc) -> Result<bool> {
        let Some(record) = doc.idempotency.iter().find(|r| r.key == self.key) else {
            return Ok(false);
        };
        if record.request != self.request {
            return Err(reused());
        }
        Ok(true)
    }

    /// The id of what the write for this key created, when `doc` still records it.
    pub(super) fn created(&self, doc: &ReviewDoc) -> Option<String> {
        doc.idempotency
            .iter()
            .find(|r| r.key == self.key && r.request == self.request)
            .and_then(|r| r.created.clone())
    }

    /// Records the key and the id of what the write `created`. Call it in the same CAS update
    /// as the write it dedupes.
    pub(super) fn record(&self, doc: &mut ReviewDoc, created: &str) {
        push_bounded(
            &mut doc.idempotency,
            IdempotencyRecord {
                key: self.key.clone(),
                request: self.request.clone(),
                created: Some(created.to_owned()),
            },
        );
    }
}

fn push_bounded(records: &mut Vec<IdempotencyRecord>, record: IdempotencyRecord) {
    records.push(record);
    if records.len() > RECORDS {
        let excess = records.len() - RECORDS;
        records.drain(..excess);
    }
}

/// Drops the oldest records, never the newest, while the serialized document is over
/// `max_bytes` less `FIT_HEADROOM`. Records only dedupe retries, so they give way before a
/// write that would fit without them is refused.
pub(super) fn fit(doc: &mut ReviewDoc, max_bytes: usize) -> Result<()> {
    if doc.idempotency.len() < 2 {
        return Ok(());
    }
    let size = serde_json::to_vec(&*doc)
        .map_err(|_| Error::internal())?
        .len();
    let mut excess = size.saturating_sub(max_bytes.saturating_sub(FIT_HEADROOM));
    let mut evict = 0;
    while excess > 0 && evict + 1 < doc.idempotency.len() {
        let record = serde_json::to_vec(&doc.idempotency[evict]).map_err(|_| Error::internal())?;
        // The record's bytes plus its separating comma.
        excess = excess.saturating_sub(record.len() + 1);
        evict += 1;
    }
    doc.idempotency.drain(..evict);
    Ok(())
}

fn reused() -> Error {
    Error::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "idempotency_key_reused",
        "this draft was already saved with different content; refetch to see it before posting again",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn record(n: usize) -> IdempotencyRecord {
        IdempotencyRecord {
            key: format!("k{n}"),
            request: "r".into(),
            created: None,
        }
    }

    #[test]
    fn fit_evicts_the_oldest_records_only_as_far_as_needed() {
        let mut doc = crate::reviews::model::test_support::doc();
        doc.idempotency = (0..10).map(record).collect();
        let full = serde_json::to_vec(&doc).unwrap().len();

        fit(&mut doc, full + FIT_HEADROOM).unwrap();
        assert_eq!(doc.idempotency.len(), 10);

        // Two bytes into the headroom: the oldest record goes, the rest stay.
        fit(&mut doc, full + FIT_HEADROOM - 2).unwrap();
        assert_eq!(doc.idempotency.len(), 9);
        assert_eq!(doc.idempotency[0].key, "k1");
        assert!(serde_json::to_vec(&doc).unwrap().len() <= full - 2);

        // Far over: everything but the newest goes, and the write is left to fail.
        fit(&mut doc, 0).unwrap();
        assert_eq!(doc.idempotency, vec![record(9)]);
    }

    #[test]
    fn a_record_stored_before_created_ids_replays_without_one() {
        let legacy: IdempotencyRecord =
            serde_json::from_value(serde_json::json!({"key": "k", "request": "r"})).unwrap();
        assert_eq!(legacy.created, None);
        let json = serde_json::to_value(&legacy).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"key": "k", "request": "r"}),
            "stays absent"
        );

        let alice = ReviewAuthor::Machine {
            principal: "alice".into(),
        };
        let write = Idempotency::create(&alice, "draft-1", &"body").unwrap();
        let mut doc = crate::reviews::model::test_support::doc();
        doc.idempotency.push(IdempotencyRecord {
            key: write.key.clone(),
            request: write.request.clone(),
            created: None,
        });
        assert!(write.seen(&doc).unwrap());
        assert_eq!(write.created(&doc), None);
        doc.idempotency.clear();
        write.record(&mut doc, "c1");
        assert_eq!(write.created(&doc).as_deref(), Some("c1"));
    }

    #[test]
    fn records_keep_only_the_most_recent_bound() {
        let mut records = Vec::new();
        for n in 0..RECORDS + 5 {
            push_bounded(&mut records, record(n));
        }
        assert_eq!(records.len(), RECORDS);
        assert_eq!(records[0].key, "k5");
        assert_eq!(records[RECORDS - 1].key, format!("k{}", RECORDS + 4));
    }

    #[test]
    fn header_accepts_one_token_and_rejects_malformed_values() {
        let mut headers = HeaderMap::new();
        assert!(header(&headers).unwrap().is_none());
        headers.insert(HEADER, "draft:1_a.b-C".parse().unwrap());
        assert_eq!(header(&headers).unwrap(), Some("draft:1_a.b-C"));
        let max = "k".repeat(KEY_BYTES);
        let mut exact = HeaderMap::new();
        exact.insert(HEADER, max.parse().unwrap());
        assert_eq!(header(&exact).unwrap(), Some(max.as_str()));
        let long = "k".repeat(KEY_BYTES + 1);
        for bad in [&b""[..], b"a b", b"\xe9", long.as_bytes()] {
            let mut headers = HeaderMap::new();
            headers.insert(HEADER, HeaderValue::from_bytes(bad).unwrap());
            assert!(header(&headers).is_err(), "{bad:?}");
        }
        headers.append(HEADER, "other".parse().unwrap());
        assert!(header(&headers).is_err());
    }

    #[test]
    fn scope_separates_actors_operations_and_threads() {
        let alice = ReviewAuthor::Github {
            github_user_id: 7,
            login: "alice".into(),
        };
        let renamed = ReviewAuthor::Github {
            github_user_id: 7,
            login: "alice-renamed".into(),
        };
        let bot = ReviewAuthor::Machine {
            principal: "7".into(),
        };
        let other_bot = ReviewAuthor::Machine {
            principal: "8".into(),
        };
        let key = |i: Idempotency| i.key;
        assert_ne!(
            key(Idempotency::reply(&bot, "c", "k", &"body").unwrap()),
            key(Idempotency::reply(&other_bot, "c", "k", &"body").unwrap())
        );
        let create = key(Idempotency::create(&alice, "k", &"body").unwrap());
        assert_eq!(
            create,
            key(Idempotency::create(&renamed, "k", &"body").unwrap())
        );
        assert_ne!(
            create,
            key(Idempotency::create(&bot, "k", &"body").unwrap())
        );
        assert_ne!(
            create,
            key(Idempotency::reply(&alice, "c", "k", &"body").unwrap())
        );
        assert_ne!(
            key(Idempotency::reply(&alice, "c1", "k", &"body").unwrap()),
            key(Idempotency::reply(&alice, "c2", "k", &"body").unwrap())
        );
    }
}
