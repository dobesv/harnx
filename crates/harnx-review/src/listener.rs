// SPDX-License-Identifier: MIT OR Apache-2.0

//! Building blocks every HTTP listener shares: the outer request bounds with the response
//! security headers, and the exact `Host` check that blocks DNS rebinding on loopback.

use crate::{error::Error, policy};
use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    Router,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;

/// Concurrency, URL length and deadline limits for one listener. [`Bounds::wrap`] applies them
/// outside every route and early response, then sets the review security headers on whatever
/// answers, rejections included.
#[derive(Clone)]
pub struct Bounds {
    requests: Arc<Semaphore>,
    url_bytes: usize,
    deadline: Duration,
}

impl Default for Bounds {
    fn default() -> Self {
        Self::new(
            policy::HTTP_REQUESTS,
            policy::HTTP_URL_BYTES,
            Duration::from_secs(policy::HTTP_DEADLINE_SECONDS),
        )
    }
}

impl Bounds {
    /// Limits other than the defaults, for tests that need to reach them quickly.
    pub fn new(requests: usize, url_bytes: usize, deadline: Duration) -> Self {
        Self {
            requests: Arc::new(Semaphore::new(requests)),
            url_bytes,
            deadline,
        }
    }

    /// Wraps `app` so these bounds and the review headers cover every response it produces.
    pub fn wrap(&self, app: Router) -> Router {
        self.wrap_with(app, review_headers)
    }

    /// [`Self::wrap`] with other response headers, for the attachment listener.
    pub fn wrap_with(&self, app: Router, headers: SetHeaders) -> Router {
        app.layer(middleware::from_fn_with_state(
            (self.clone(), headers),
            bounded,
        ))
    }
}

/// Adds a listener's fixed response headers.
pub type SetHeaders = fn(&mut Response);

async fn bounded(
    State((bounds, headers)): State<(Bounds, SetHeaders)>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = admit(&bounds, request, next).await;
    headers(&mut response);
    response
}

async fn admit(bounds: &Bounds, request: Request, next: Next) -> Response {
    let Ok(_permit) = bounds.requests.clone().try_acquire_owned() else {
        return Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "busy",
            "request concurrency limit exceeded",
        )
        .into_response();
    };
    if request.uri().to_string().len() > bounds.url_bytes {
        return Error::limit("request URL exceeds the length limit").into_response();
    }
    match tokio::time::timeout(bounds.deadline, next.run(request)).await {
        Ok(response) => response,
        Err(_) => Error::new(
            StatusCode::GATEWAY_TIMEOUT,
            "request_timeout",
            "request deadline exceeded",
        )
        .into_response(),
    }
}

/// Headers on every review-listener response. Nothing the review listener serves may be framed.
fn review_headers(response: &mut Response) {
    security_headers(response, "no-store");
}

/// Headers on every attachment-listener response: like [`review_headers`], and the bytes are
/// private to the browser that fetched them.
pub fn attachment_headers(response: &mut Response) {
    security_headers(response, "private, no-store");
}

fn security_headers(response: &mut Response, cache: &'static str) {
    for (key, value) in [
        (header::CACHE_CONTROL, cache),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
    ] {
        response
            .headers_mut()
            .insert(key, HeaderValue::from_static(value));
    }
}

/// The one `Host` value a loopback listener answers to. Browsers leave the default port 80 out
/// of `Host` and `Origin`, so the expected values follow the serialized origin.
#[derive(Clone, Debug)]
pub struct HostCheck {
    host: String,
    origin: String,
}

impl HostCheck {
    pub fn new(addr: std::net::SocketAddr) -> Self {
        let origin = match url::Url::parse(&format!("http://{addr}")) {
            Ok(url) => url.origin().ascii_serialization(),
            Err(_) => format!("http://{addr}"),
        };
        let host = origin.trim_start_matches("http://").to_owned();
        Self { host, origin }
    }

    /// The serialized origin browsers send in `Origin` for pages on this listener.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Exactly one `Host` header naming this listener.
    pub fn check(&self, headers: &HeaderMap) -> crate::error::Result<()> {
        if single_header_is(headers, header::HOST, &self.host) {
            Ok(())
        } else {
            Err(Error::new(
                StatusCode::FORBIDDEN,
                "host_rejected",
                "request host does not match this local review instance",
            ))
        }
    }
}

/// True when `headers` holds exactly one `name` header equal to `expected`.
pub fn single_header_is(headers: &HeaderMap, name: header::HeaderName, expected: &str) -> bool {
    let mut values = headers.get_all(name).iter();
    matches!(
        (values.next(), values.next()),
        (Some(value), None) if value.as_bytes() == expected.as_bytes()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, routing::get};
    use tower::ServiceExt;

    async fn status(app: &Router, uri: &str) -> (StatusCode, HeaderMap) {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        (response.status(), response.headers().clone())
    }

    /// A route that reports entry on `entered` and never answers.
    fn held(entered: Arc<tokio::sync::Notify>) -> Router {
        Router::new().route("/ok", get(|| async { "ok" })).route(
            "/hold",
            get(move || {
                let entered = entered.clone();
                async move {
                    entered.notify_one();
                    std::future::pending::<()>().await
                }
            }),
        )
    }

    #[tokio::test]
    async fn bounds_cover_early_rejections_with_headers() {
        let app = Bounds::new(1, 32, Duration::from_millis(50))
            .wrap(held(Arc::new(tokio::sync::Notify::new())));
        let (code, headers) = status(&app, "/ok").await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        let (code, headers) = status(&app, &format!("/ok?{}", "a".repeat(40))).await;
        assert_eq!(code, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        let (code, headers) = status(&app, "/hold").await;
        assert_eq!(code, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");

        let entered = Arc::new(tokio::sync::Notify::new());
        let app = Bounds::new(1, 1024, Duration::from_secs(60)).wrap(held(entered.clone()));
        let first = tokio::spawn({
            let app = app.clone();
            async move { status(&app, "/hold").await }
        });
        entered.notified().await;
        let (code, headers) = status(&app, "/ok").await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        first.abort();
    }

    #[tokio::test]
    async fn attachment_responses_are_private_and_never_framed() {
        let app = Bounds::default().wrap_with(
            Router::new().route("/image", get(|| async { "png" })),
            attachment_headers,
        );
        let (code, headers) = status(&app, "/image").await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[test]
    fn host_check_wants_exactly_this_listener() {
        let check = HostCheck::new("127.0.0.1:8123".parse().unwrap());
        assert_eq!(check.origin(), "http://127.0.0.1:8123");
        let mut headers = HeaderMap::new();
        assert!(check.check(&headers).is_err());
        headers.insert(header::HOST, "127.0.0.1:8123".parse().unwrap());
        assert!(check.check(&headers).is_ok());
        headers.append(header::HOST, "127.0.0.1:8123".parse().unwrap());
        assert_eq!(check.check(&headers).unwrap_err().code, "host_rejected");
        let default_port = HostCheck::new("127.0.0.1:80".parse().unwrap());
        assert_eq!(default_port.origin(), "http://127.0.0.1");
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "127.0.0.1".parse().unwrap());
        assert!(default_port.check(&headers).is_ok());
    }
}
