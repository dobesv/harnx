// SPDX-License-Identifier: MIT OR Apache-2.0

//! `POST /github/webhook`. Every check that can reject a delivery (size, signature,
//! event header, payload shape) runs before the watch bucket is read.

use super::{mark_due, targets, verify_signature, MarkOutcome};
use crate::watch::Clock;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{post, MethodRouter},
    Json, Router,
};
use chrono::Duration;
use harnx_blob_store::pr_watches::PrWatches;
use std::sync::Arc;
use tokio::sync::Semaphore;

/// The one route the receiver serves.
pub const WEBHOOK_PATH: &str = "/github/webhook";
/// GitHub caps payloads at 25 MiB but sends pull request events well under this;
/// larger bodies get `413`.
pub const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
/// Deliveries handled at once; more get `503` straight away, before their body is
/// read, so at most this many request bodies are buffered. It doesn't limit open
/// connections or slow header reads; those are left to the ingress in front of the
/// receiver and to a NetworkPolicy that only lets the ingress reach the port.
pub const MAX_IN_FLIGHT: usize = 32;
/// How long one delivery may take, body read included. GitHub gives up after 10
/// seconds, so a stalled delivery answers `503` sooner and frees its slot.
pub const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

const SIGNATURE_HEADER: &str = "x-hub-signature-256";
const EVENT_HEADER: &str = "x-github-event";
const DELIVERY_HEADER: &str = "x-github-delivery";

/// What the handler needs: the watch bucket, the clock schedules are computed with,
/// the shared secret and the settle delay.
pub struct WebhookState {
    pub watches: PrWatches,
    pub clock: Arc<dyn Clock>,
    pub secret: Vec<u8>,
    pub settle: Duration,
}

/// The receiver's router. Other paths get `404`, other methods `405`.
pub fn router(state: WebhookState) -> Router {
    bound(post(receive).with_state(Arc::new(state)), REQUEST_TIMEOUT)
}

/// Serve `handler` on [`WEBHOOK_PATH`] behind the receiver's limits: body size,
/// in-flight slots and a `timeout` per request ([`REQUEST_TIMEOUT`] outside tests).
/// Tests wrap a stalled handler with it.
fn bound(handler: MethodRouter, timeout: std::time::Duration) -> Router {
    let limits = Limits {
        slots: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
        timeout,
    };
    Router::new()
        .route(WEBHOOK_PATH, handler)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(limits, bounded))
}

#[derive(Clone)]
struct Limits {
    slots: Arc<Semaphore>,
    timeout: std::time::Duration,
}

/// Run a request in one of the in-flight slots, within the request timeout.
async fn bounded(State(limits): State<Limits>, request: Request, next: Next) -> Response {
    let Limits { slots, timeout } = limits;
    let Ok(_slot) = slots.try_acquire_owned() else {
        // Debug only: a flood would otherwise turn into a flood of log lines.
        log::debug!("github webhook: {MAX_IN_FLIGHT} deliveries already in flight; refusing one");
        return Rejected(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many deliveries in flight",
        )
        .into_response();
    };
    let delivery = delivery_id(request.headers());
    match tokio::time::timeout(timeout, next.run(request)).await {
        Ok(response) => response,
        Err(_) => {
            // Usually storage stalling rather than the client, so the answer is a
            // server-side 503 (safe to redeliver by hand; GitHub doesn't retry on its
            // own) rather than 408.
            log::warn!(
                "github webhook delivery {delivery}: not handled within {}s",
                timeout.as_secs()
            );
            Rejected(StatusCode::SERVICE_UNAVAILABLE, "delivery timed out").into_response()
        }
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The `X-GitHub-Delivery` id for logs. GitHub sends a UUID; anything else (the header
/// arrives before the signature is checked) is logged as `-`.
fn delivery_id(headers: &HeaderMap) -> String {
    header(headers, DELIVERY_HEADER)
        .and_then(|value| uuid::Uuid::parse_str(value).ok())
        .map_or_else(|| "-".to_owned(), |id| id.hyphenated().to_string())
}

/// A rejected delivery: its status and a short reason for the body.
struct Rejected(StatusCode, &'static str);

impl IntoResponse for Rejected {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

async fn receive(
    State(state): State<Arc<WebhookState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let delivery = delivery_id(&headers);
    match handle(&state, &headers, &body, &delivery).await {
        Ok(outcome) => Json(serde_json::json!({
            "matched": outcome.matched,
            "marked": outcome.marked,
        }))
        .into_response(),
        Err(rejected) => rejected.into_response(),
    }
}

async fn handle(
    state: &WebhookState,
    headers: &HeaderMap,
    body: &[u8],
    delivery: &str,
) -> Result<MarkOutcome, Rejected> {
    if !verify_signature(&state.secret, header(headers, SIGNATURE_HEADER), body) {
        log::warn!("github webhook delivery {delivery}: missing or invalid signature");
        return Err(Rejected(StatusCode::UNAUTHORIZED, "invalid signature"));
    }
    let event = header(headers, EVENT_HEADER)
        .ok_or(Rejected(StatusCode::BAD_REQUEST, "missing X-GitHub-Event"))?;
    let targets = targets(event, body).map_err(|error| {
        log::debug!("github webhook delivery {delivery}: {error:#}");
        Rejected(StatusCode::BAD_REQUEST, "malformed payload")
    })?;
    let outcome = mark_due(&state.watches, &targets, state.clock.now(), state.settle)
        .await
        .map_err(|error| {
            log::warn!("github webhook delivery {delivery}: PR watches unavailable: {error:#}");
            unavailable()
        })?;
    log::debug!(
        "github webhook {event} delivery {delivery}: matched {}, marked {}",
        outcome.matched,
        outcome.marked
    );
    answer(outcome)
}

/// A delivery that matched a watch it couldn't mark gets a server-side `503`; it's
/// safe to redeliver, though GitHub doesn't retry on its own.
fn answer(outcome: MarkOutcome) -> Result<MarkOutcome, Rejected> {
    if outcome.unavailable {
        return Err(unavailable());
    }
    Ok(outcome)
}

fn unavailable() -> Rejected {
    Rejected(StatusCode::SERVICE_UNAVAILABLE, "PR watches unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watch_left_unmarked_by_a_storage_failure_is_service_unavailable() {
        let outcome = MarkOutcome {
            matched: 2,
            marked: 1,
            unavailable: true,
        };
        let rejected = answer(outcome).expect_err("rejected");
        assert_eq!(rejected.0, StatusCode::SERVICE_UNAVAILABLE);
        let fine = MarkOutcome {
            unavailable: false,
            ..outcome
        };
        assert_eq!(answer(fine).ok(), Some(fine));
    }

    #[test]
    fn only_a_uuid_delivery_id_is_logged() {
        let id = "72d3162e-cc78-11e3-81ab-4c9367dc0958";
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(DELIVERY_HEADER, value.parse().unwrap());
            delivery_id(&headers)
        };
        assert_eq!(with(id), id);
        assert_eq!(with("not a uuid; anything at all"), "-");
        assert_eq!(delivery_id(&HeaderMap::new()), "-");
    }

    const STALL: &str = "x-test-stall";
    /// Long enough that a stalled test runner can't time a request out.
    const NEVER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

    /// A receiver whose handler reads the body, then answers at once unless the
    /// request carries [`STALL`]: those report on `entered` and wait for `release`.
    fn stalling(
        entered: Arc<tokio::sync::Notify>,
        release: Arc<Semaphore>,
        timeout: std::time::Duration,
    ) -> Router {
        let handler = post(move |headers: HeaderMap, _body: Bytes| async move {
            if headers.contains_key(STALL) {
                entered.notify_one();
                release.acquire().await.unwrap().forget();
            }
            "done"
        });
        bound(handler, timeout)
    }

    fn delivery(stall: bool, body: Vec<u8>) -> Request {
        let mut request = Request::post(WEBHOOK_PATH);
        if stall {
            request = request.header(STALL, "1");
        }
        request.body(axum::body::Body::from(body)).unwrap()
    }

    async fn send(app: &Router, stall: bool, body: Vec<u8>) -> StatusCode {
        use tower::ServiceExt;
        app.clone()
            .oneshot(delivery(stall, body))
            .await
            .unwrap()
            .status()
    }

    /// Fill every in-flight slot with a stalled delivery, returning once each has
    /// reached the handler. Panics if one is answered first instead, as a refusal
    /// is when a slot was never given back.
    async fn saturate(
        app: &Router,
        entered: &tokio::sync::Notify,
    ) -> Vec<tokio::task::JoinHandle<StatusCode>> {
        let mut held = Vec::new();
        for slot in 0..MAX_IN_FLIGHT {
            let app = app.clone();
            let mut stalled = tokio::spawn(async move { send(&app, true, b"{}".to_vec()).await });
            tokio::select! {
                () = entered.notified() => held.push(stalled),
                answered = &mut stalled => {
                    panic!("delivery {slot} got {answered:?} before reaching the handler")
                }
            }
        }
        held
    }

    #[tokio::test]
    async fn deliveries_past_the_in_flight_limit_are_refused_until_a_slot_frees() {
        let (entered, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(Semaphore::new(0)),
        );
        let app = stalling(entered.clone(), release.clone(), NEVER);
        let mut held = saturate(&app, &entered).await;
        assert_eq!(
            send(&app, false, b"{}".to_vec()).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            send(&app, false, vec![b' '; MAX_BODY_BYTES + 1]).await,
            StatusCode::SERVICE_UNAVAILABLE,
            "a full receiver refuses before reading the body"
        );

        release.add_permits(1);
        let mut finished = None;
        while finished.is_none() {
            tokio::task::yield_now().await;
            finished = held.iter().position(|task| task.is_finished());
        }
        let done = held.swap_remove(finished.unwrap());
        assert_eq!(done.await.unwrap(), StatusCode::OK);
        assert_eq!(send(&app, false, b"{}".to_vec()).await, StatusCode::OK);
        assert_eq!(
            send(&app, false, vec![b' '; MAX_BODY_BYTES + 1]).await,
            StatusCode::PAYLOAD_TOO_LARGE,
            "the body limit applies inside the slot"
        );
        for task in held {
            task.abort();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_deliveries_time_out_as_service_unavailable_and_free_their_slots() {
        let (entered, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(Semaphore::new(0)),
        );
        let app = stalling(entered.clone(), release, REQUEST_TIMEOUT);
        // Twice: the second round only fills every slot if each timed-out delivery
        // of the first gave its slot back.
        for round in 0..2 {
            let held = saturate(&app, &entered).await;
            let started = tokio::time::Instant::now();
            assert_eq!(
                send(&app, false, b"{}".to_vec()).await,
                StatusCode::SERVICE_UNAVAILABLE,
                "round {round}: a full receiver refuses"
            );
            assert_eq!(
                started.elapsed(),
                std::time::Duration::ZERO,
                "round {round}: a refusal is immediate"
            );
            for stalled in held {
                let answered = tokio::time::timeout(REQUEST_TIMEOUT * 2, stalled)
                    .await
                    .expect("the receiver answers a stalled delivery itself");
                assert_eq!(answered.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(
                    started.elapsed(),
                    REQUEST_TIMEOUT,
                    "round {round}: answered by the timeout, not refused"
                );
            }
        }
        assert_eq!(send(&app, false, b"{}".to_vec()).await, StatusCode::OK);
    }
}
