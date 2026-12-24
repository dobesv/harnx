// SPDX-License-Identifier: MIT OR Apache-2.0

mod control;
pub use control::ReviewEvents;
mod session;
mod watch;

use super::{
    api::{target::ReviewRoute, ReviewState},
    model::ViewedVersion,
    unavailable, validation, ReviewStore,
};
use crate::{
    auth::{BrowserGrant, VerifiedBrowser},
    error::{Error, Result},
};
use axum::{
    extract::State,
    http::{header, HeaderMap},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
};
use futures_util::stream;
use std::{convert::Infallible, sync::Arc};
use tokio::sync::{mpsc, OwnedSemaphorePermit};
use watch::InvalidationWatch;

pub(super) struct EventSession {
    api: ReviewState,
    route: ReviewRoute,
    headers: HeaderMap,
    grant: BrowserGrant,
    review_watch: InvalidationWatch,
    viewed_watch: InvalidationWatch,
    sender: mpsc::Sender<Event>,
    overflow: bool,
    reconcile_due: bool,
    permit: Arc<OwnedSemaphorePermit>,
    authorized_at: tokio::time::Instant,
}
pub(super) async fn events(
    State(api): State<ReviewState>,
    route: ReviewRoute,
    browser: VerifiedBrowser,
    headers: HeaderMap,
) -> Result<Response> {
    let permit = Arc::new(api.store.events.acquire()?);
    let grant = crate::reviews::api::browser_gate(&api, &browser, &route).await?;
    let authorized_at = tokio::time::Instant::now();
    let generation = route.generation()?;
    let (review_watch, viewed_watch) = open_watches(
        &api.store,
        &route,
        grant.actor.github_user_id,
        permit.clone(),
    )
    .await?;
    let (review, viewed) = api
        .store
        .read_viewed_with_review(&route.target, generation, grant.actor.github_user_id)
        .await?;
    verify_stream_grant(&grant, authorized_at, api.store.policy.auth_interval)?;
    let (sender, receiver) = mpsc::channel(1);
    let initial = revision_event("initial", &review, &viewed)?;
    sender.try_send(initial).map_err(|_| unavailable())?;
    let saved_headers = stream_headers(&headers);
    let session = EventSession {
        api,
        route,
        headers: saved_headers,
        grant,
        review_watch,
        viewed_watch,
        sender,
        overflow: false,
        reconcile_due: false,
        permit,
        authorized_at,
    };
    let shutdown = session.api.store.events.subscribe();
    tokio::spawn(session.serve(shutdown));
    let body = stream::unfold(receiver, |mut rx| async move {
        rx.recv()
            .await
            .map(|event| (Ok::<_, Infallible>(event), rx))
    });
    let mut response = Sse::new(body)
        .keep_alive(
            KeepAlive::new()
                .interval(super::config::WATCH_TIMEOUT)
                .text("keep-alive"),
        )
        .into_response();
    response.headers_mut().insert(
        "x-accel-buffering",
        "no".parse().map_err(|_| Error::internal())?,
    );
    Ok(response)
}
fn revision_event(
    reason: &'static str,
    review: &super::model::ReviewVersion,
    viewed: &ViewedVersion,
) -> Result<Event> {
    Event::default()
        .event("invalidate")
        .json_data(serde_json::json!({
            "reason": reason,
            "generation": review.review.generation,
            "review_revision": review.revision,
            "viewed_revision": viewed.revision,
        }))
        .map_err(|_| Error::internal())
}
async fn open_watches(
    store: &ReviewStore,
    route: &ReviewRoute,
    user: u64,
    permit: Arc<OwnedSemaphorePermit>,
) -> Result<(InvalidationWatch, InvalidationWatch)> {
    let key = validation::target_key(&route.target)?;
    let viewed = ReviewStore::viewed_key(&route.target, route.generation()?, user)?;
    tokio::time::timeout(super::config::WATCH_TIMEOUT, async {
        let review =
            InvalidationWatch::open(&store.docs, &key, &store.client, permit.clone()).await?;
        let viewed = InvalidationWatch::open(&store.viewed, &viewed, &store.client, permit).await?;
        Ok((review, viewed))
    })
    .await
    .map_err(|_| unavailable())?
}

fn stream_headers(headers: &HeaderMap) -> HeaderMap {
    let mut saved = HeaderMap::new();
    if let Some(cookie) = headers.get(header::COOKIE) {
        saved.insert(header::COOKIE, cookie.clone());
    }
    saved
}

fn verify_stream_grant(
    grant: &BrowserGrant,
    checked_at: tokio::time::Instant,
    interval: std::time::Duration,
) -> Result<()> {
    if grant.expires_at <= chrono::Utc::now() || checked_at.elapsed() >= interval {
        return Err(Error::new(
            axum::http::StatusCode::UNAUTHORIZED,
            "authentication_required",
            "event authorization expired during setup; reconnect",
        ));
    }
    Ok(())
}
