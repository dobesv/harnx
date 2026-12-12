// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

fn classify(status: StatusCode, headers: &[(&str, &str)], body: &[u8]) -> Option<Error> {
    let headers = headers
        .iter()
        .map(|(k, v)| (k.parse().unwrap(), v.parse().unwrap()))
        .collect();
    RateLimit::from_headers(&headers).classify(status, body)
}

#[test]
fn primary_and_secondary_evidence_is_independent_of_error_body_secrets() {
    for (headers, body, expected) in [
        (
            vec![("x-ratelimit-remaining", "0"), ("retry-after", "137")],
            b"not JSON".as_slice(),
            137,
        ),
        (vec![("retry-after", "93")], b"".as_slice(), 93),
        (
            vec![],
            br#"{"message":"You have exceeded a secondary rate limit. Private details"}"#
                .as_slice(),
            60,
        ),
        (
            vec![],
            br#"{"message":"API rate limit exceeded for private-user"}"#.as_slice(),
            60,
        ),
    ] {
        let error = classify(StatusCode::FORBIDDEN, &headers, body).unwrap();
        assert_eq!(error.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(error.code, "github_rate_limited");
        assert_eq!(error.retry_after_seconds, Some(expected));
        assert!(!error.to_string().contains("Private"));
    }
}

#[test]
fn only_rate_limit_statuses_and_top_level_messages_are_evidence() {
    let limited = br#"{"message":"You have exceeded a secondary rate limit."}"#;
    for status in [
        StatusCode::OK,
        StatusCode::UNAUTHORIZED,
        StatusCode::NOT_FOUND,
        StatusCode::BAD_GATEWAY,
    ] {
        assert!(classify(
            status,
            &[("x-ratelimit-remaining", "0"), ("retry-after", "2")],
            limited
        )
        .is_none());
    }
    for body in [
        b"".as_slice(),
        b"not JSON",
        br#"{"message":"Resource not accessible by integration"}"#,
        br#"{"details":{"message":"secondary rate limit"}}"#,
        br#"{"message":false}"#,
    ] {
        assert!(classify(StatusCode::FORBIDDEN, &[], body).is_none());
    }
    assert_eq!(
        classify(StatusCode::TOO_MANY_REQUESTS, &[], b"secret")
            .unwrap()
            .retry_after_seconds,
        Some(60)
    );
}

#[test]
fn retry_after_precedes_primary_reset_and_valid_large_hints_are_not_shortened() {
    let reset = (chrono::Utc::now().timestamp() + 3600).to_string();
    let error = classify(
        StatusCode::FORBIDDEN,
        &[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", &reset),
            ("retry-after", "123"),
        ],
        b"",
    )
    .unwrap();
    assert_eq!(error.retry_after_seconds, Some(123));
    let error = classify(
        StatusCode::FORBIDDEN,
        &[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", &reset),
        ],
        b"",
    )
    .unwrap();
    assert!((3598..=3600).contains(&error.retry_after_seconds.unwrap()));
    let error = classify(
        StatusCode::TOO_MANY_REQUESTS,
        &[("retry-after", "18446744073709551615")],
        b"",
    )
    .unwrap();
    assert_eq!(error.retry_after_seconds, Some(u64::MAX));
}

#[test]
fn malformed_hints_and_oversized_messages_are_bounded_not_reflected() {
    for value in [
        "",
        "-1",
        "+60",
        "1.5",
        "secret-marker",
        "18446744073709551616",
        "9999999999999999999999999999999999999",
    ] {
        let error = classify(
            StatusCode::FORBIDDEN,
            &[("retry-after", value)],
            b"secret-marker",
        )
        .unwrap();
        assert_eq!(error.retry_after_seconds, Some(60), "{value}");
        assert!(!error.to_string().contains("secret-marker"));
    }
    let oversized = format!(
        r#"{{"message":"secondary rate limit{}"}}"#,
        "x".repeat(ERROR_BODY_BYTES)
    );
    assert!(classify(StatusCode::FORBIDDEN, &[], oversized.as_bytes()).is_none());
    assert_eq!(
        classify(
            StatusCode::FORBIDDEN,
            &[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "1")],
            b""
        )
        .unwrap()
        .retry_after_seconds,
        Some(1)
    );
}
