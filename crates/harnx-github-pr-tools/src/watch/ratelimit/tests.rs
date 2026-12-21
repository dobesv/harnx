// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::watch::clock::ManualClock;
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue},
    StatusCode,
};

const START: i64 = 1_800_000_000;

fn setup() -> (Arc<ManualClock>, RateLimitPolicy) {
    let clock = Arc::new(ManualClock::starting_at(at(0)));
    let policy = RateLimitPolicy::new(clock.clone(), DEFAULT_MIN_REMAINING);
    (clock, policy)
}

fn at(offset: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(START + offset, 0)
        .single()
        .expect("valid time")
}

fn response(status: u16, headers: &[(&str, String)]) -> ResponseRate {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        map.insert(
            HeaderName::from_bytes(name.as_bytes()).expect("name"),
            HeaderValue::from_str(value).expect("value"),
        );
    }
    let status = StatusCode::from_u16(status).expect("status");
    let rate = RateLimit::from_headers(&map);
    let throttle = rate.classify(status, b"");
    ResponseRate {
        status,
        rate,
        throttle,
    }
}

fn throttled() -> ResponseRate {
    response(429, &[])
}

fn ok_with(remaining: u64, reset_offset: i64) -> ResponseRate {
    response(
        200,
        &[
            ("x-ratelimit-remaining", remaining.to_string()),
            ("x-ratelimit-reset", (START + reset_offset).to_string()),
        ],
    )
}

const TOKEN: Bucket = Bucket::Token;

#[test]
fn retry_after_beats_reset() {
    let (_, policy) = setup();
    policy.after_response(
        &TOKEN,
        &response(
            429,
            &[
                ("retry-after", "30".into()),
                ("x-ratelimit-remaining", "0".into()),
                ("x-ratelimit-reset", (START + 900).to_string()),
            ],
        ),
    );
    assert_eq!(policy.paused_until(TOKEN), Some(at(30)));
}

#[test]
fn reset_is_used_when_remaining_is_zero() {
    let (_, policy) = setup();
    policy.after_response(
        &TOKEN,
        &response(
            403,
            &[
                ("x-ratelimit-remaining", "0".into()),
                ("x-ratelimit-reset", (START + 900).to_string()),
            ],
        ),
    );
    assert_eq!(policy.paused_until(TOKEN), Some(at(900)));
    assert_eq!(
        policy.before_send(&TOKEN),
        Err(Paused { resume_at: at(900) })
    );
}

#[test]
fn back_off_doubles_to_the_cap_and_resets_only_after_a_complete_fetch() {
    let (clock, policy) = setup();
    let mut expected = 60;
    for _ in 0..8 {
        policy.after_response(&TOKEN, &throttled());
        let until = policy.paused_until(TOKEN).expect("paused");
        assert_eq!((until - clock.now()).num_seconds(), expected);
        clock.advance(Duration::seconds(expected));
        expected = (expected * 2).min(3600);
    }
    // An incomplete fetch doesn't reset the count.
    let run1 = policy.begin_fetch();
    policy.after_response(&TOKEN, &ok_with(4000, 3600));
    run1.finish(false);
    policy.after_response(&TOKEN, &throttled());
    assert_eq!(
        (policy.paused_until(TOKEN).expect("paused") - clock.now()).num_seconds(),
        3600
    );
    clock.advance(Duration::seconds(3600));
    // A complete fetch without a rate-limit response does.
    let run2 = policy.begin_fetch();
    policy.after_response(&TOKEN, &ok_with(4000, 3600));
    run2.finish(true);
    policy.after_response(&TOKEN, &throttled());
    assert_eq!(
        (policy.paused_until(TOKEN).expect("paused") - clock.now()).num_seconds(),
        60
    );
}

#[test]
fn page_one_success_then_page_two_rate_limit_does_not_reset() {
    let (clock, policy) = setup();
    policy.after_response(&TOKEN, &throttled());
    clock.advance(Duration::seconds(60));
    let run3 = policy.begin_fetch();
    policy.after_response(&TOKEN, &ok_with(4000, 3600));
    policy.after_response(&TOKEN, &throttled());
    run3.finish(false);
    assert_eq!(
        policy.paused_until(TOKEN),
        Some(clock.now() + Duration::seconds(120))
    );
}

#[test]
fn hints_never_shorten_a_pause() {
    let (_, policy) = setup();
    policy.after_response(&TOKEN, &response(429, &[("retry-after", "600".into())]));
    policy.after_response(&TOKEN, &response(429, &[("retry-after", "5".into())]));
    assert_eq!(policy.paused_until(TOKEN), Some(at(600)));
}

#[test]
fn installation_buckets_are_independent_but_app_pauses_both() {
    let (_, policy) = setup();
    let (a, b) = (Bucket::Installation(1), Bucket::Installation(2));
    policy.after_response(&a, &throttled());
    assert!(policy.before_send(&a).is_err());
    assert_eq!(policy.before_send(&b), Ok(()));
    policy.after_response(
        &Bucket::App,
        &response(429, &[("retry-after", "120".into())]),
    );
    assert_eq!(policy.before_send(&b), Err(Paused { resume_at: at(120) }));
    assert_eq!(
        policy.before_send(&Bucket::App),
        Err(Paused { resume_at: at(120) })
    );
    // A token bucket isn't an App request.
    assert_eq!(policy.before_send(&TOKEN), Ok(()));
}

#[test]
fn low_remaining_pauses_after_the_current_fetch() {
    let (_, policy) = setup();
    let run4 = policy.begin_fetch();
    policy.after_response(&TOKEN, &ok_with(10, 1800));
    assert_eq!(
        policy.before_send(&TOKEN),
        Ok(()),
        "current fetch continues"
    );
    run4.finish(true);
    assert_eq!(
        policy.before_send(&TOKEN),
        Err(Paused {
            resume_at: at(1800)
        })
    );
    assert_eq!(policy.hard_paused_until(TOKEN), None);
}

#[test]
fn overlapping_fetches_defer_pauses_until_the_last_one_finishes() {
    let (_, policy) = setup();
    // The poller's fetch is running when a registration fetch starts and finishes.
    let run5 = policy.begin_fetch();
    let run6 = policy.begin_fetch();
    policy.after_response(&TOKEN, &ok_with(10, 1800));
    run6.finish(true);
    assert_eq!(
        policy.before_send(&TOKEN),
        Ok(()),
        "the poller's fetch still runs"
    );
    run5.finish(true);
    assert_eq!(policy.paused_until(TOKEN), Some(at(1800)));
}

#[test]
fn overlapping_fetches_reset_back_off_only_when_all_complete() {
    let (clock, policy) = setup();
    policy.after_response(&TOKEN, &throttled());
    clock.advance(Duration::seconds(60));
    let run7 = policy.begin_fetch();
    let run8 = policy.begin_fetch();
    policy.after_response(&TOKEN, &ok_with(4000, 3600));
    run8.finish(false);
    run7.finish(true);
    // One of the overlapping fetches was incomplete: the next hit doubles.
    policy.after_response(&TOKEN, &throttled());
    assert_eq!(policy.paused_until(TOKEN), Some(at(60 + 120)));

    clock.advance(Duration::seconds(120));
    let run9 = policy.begin_fetch();
    let run10 = policy.begin_fetch();
    policy.after_response(&TOKEN, &ok_with(4000, 3600));
    run10.finish(true);
    run9.finish(true);
    policy.after_response(&TOKEN, &throttled());
    assert_eq!(policy.paused_until(TOKEN), Some(at(180 + 60)));
}

#[test]
fn low_remaining_outside_a_fetch_pauses_at_once() {
    let (_, policy) = setup();
    policy.after_response(&TOKEN, &ok_with(10, 1800));
    assert_eq!(policy.paused_until(TOKEN), Some(at(1800)));
    policy.after_response(&TOKEN, &ok_with(4000, 3600));
    assert_eq!(policy.paused_until(TOKEN), Some(at(1800)));
}

#[tokio::test]
async fn registration_ignores_low_remaining_but_not_rate_limits() {
    let (_, policy) = setup();
    policy.after_response(&TOKEN, &ok_with(10, 1800));
    let soft = ignoring_low_remaining_pauses(async { policy.before_send(&TOKEN) }).await;
    assert_eq!(soft, Ok(()));
    policy.after_response(&TOKEN, &throttled());
    let hard = ignoring_low_remaining_pauses(async { policy.before_send(&TOKEN) }).await;
    assert_eq!(hard, Err(Paused { resume_at: at(60) }));
}

#[test]
fn pauses_expire() {
    let (clock, policy) = setup();
    policy.after_response(&TOKEN, &throttled());
    clock.advance(Duration::seconds(60));
    assert_eq!(policy.before_send(&TOKEN), Ok(()));
    assert_eq!(policy.resume_at(TOKEN), clock.now());
}

#[test]
fn a_dropped_fetch_ends_as_incomplete() {
    let (clock, policy) = setup();
    policy.after_response(&TOKEN, &throttled());
    clock.advance(Duration::seconds(60));
    {
        // A cancelled fetch drops its guard without finishing.
        let _cancelled = policy.begin_fetch();
        policy.after_response(&TOKEN, &ok_with(10, 1800));
    }
    // The deferred low-remaining pause took effect, and the back-off wasn't reset.
    assert_eq!(policy.paused_until(TOKEN), Some(at(1800)));
    policy.after_response(&TOKEN, &throttled());
    assert_eq!(policy.hard_paused_until(TOKEN), Some(at(60 + 120)));
    // Later fetches aren't deferred behind it.
    let run = policy.begin_fetch();
    run.finish(true);
    clock.advance(Duration::seconds(1800));
    policy.after_response(&TOKEN, &ok_with(10, 3600));
    assert_eq!(policy.paused_until(TOKEN), Some(at(3600)));
}

#[test]
fn oversized_hints_saturate_instead_of_panicking() {
    let (clock, policy) = setup();
    let max = clock.now() + MAX_DELAY;
    policy.after_response(
        &TOKEN,
        &response(429, &[("retry-after", u64::MAX.to_string())]),
    );
    assert_eq!(policy.paused_until(TOKEN), Some(max));
    let bucket = Bucket::Installation(9);
    policy.after_response(
        &bucket,
        &response(
            403,
            &[
                ("x-ratelimit-remaining", "0".into()),
                ("x-ratelimit-reset", u64::MAX.to_string()),
            ],
        ),
    );
    assert_eq!(policy.paused_until(bucket), Some(max));
    assert_eq!(policy.paused_bucket_count(), 2);
}
