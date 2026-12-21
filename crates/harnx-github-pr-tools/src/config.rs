// SPDX-License-Identifier: MIT OR Apache-2.0

//! Watch timing read from `HARNX_GITHUB_PR_WATCH_*` at startup, and the webhook
//! receiver's settings (`HARNX_GITHUB_PR_WEBHOOK_*`).

use chrono::Duration;

pub const ENV_TTL_SECONDS: &str = "HARNX_GITHUB_PR_WATCH_TTL_SECONDS";
pub const ENV_POLL_SECONDS: &str = "HARNX_GITHUB_PR_WATCH_POLL_SECONDS";
pub const ENV_IDLE_AFTER_SECONDS: &str = "HARNX_GITHUB_PR_WATCH_IDLE_AFTER_SECONDS";
pub const ENV_IDLE_POLL_SECONDS: &str = "HARNX_GITHUB_PR_WATCH_IDLE_POLL_SECONDS";
pub const ENV_MIN_RATE_REMAINING: &str = "HARNX_GITHUB_PR_WATCH_MIN_RATE_REMAINING";
/// `HOST:PORT` the webhook receiver listens on; unset means no receiver.
pub const ENV_WEBHOOK_ADDR: &str = "HARNX_GITHUB_PR_WEBHOOK_ADDR";
/// Secret GitHub signs deliveries with. Read only from the environment.
pub const ENV_WEBHOOK_SECRET: &str = "HARNX_GITHUB_PR_WEBHOOK_SECRET";
/// How far after a delivery a watch is scheduled, so bursts coalesce.
pub const ENV_WEBHOOK_SETTLE_SECONDS: &str = "HARNX_GITHUB_PR_WEBHOOK_SETTLE_SECONDS";

/// A watch lasts three days from its last registration.
const DEFAULT_TTL_SECONDS: u64 = 3 * 24 * 60 * 60;
const DEFAULT_POLL_SECONDS: u64 = 15 * 60;
const DEFAULT_IDLE_AFTER_SECONDS: u64 = 60 * 60;
const DEFAULT_IDLE_POLL_SECONDS: u64 = 60 * 60;
const DEFAULT_WEBHOOK_SETTLE_SECONDS: u64 = 15;
/// The poller wakes once a minute, so polling more often than that can't happen.
const MIN_POLL_SECONDS: u64 = 60;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("{name} must be a whole number of seconds, got {value:?}")]
    NotANumber { name: &'static str, value: String },
    #[error("{name} must be at least {min}, got {value}")]
    TooSmall {
        name: &'static str,
        min: u64,
        value: u64,
    },
}

/// When watches expire and how often they're polled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchSettings {
    /// How long a watch lives after its last registration.
    pub ttl: Duration,
    /// Poll interval while the pull request is active.
    pub active: Duration,
    /// Quiet time after which a watch counts as idle.
    pub idle_after: Duration,
    /// Poll interval once idle; never shorter than `active`.
    pub idle: Duration,
    /// Below this many remaining requests the poller pauses a bucket.
    pub min_remaining: u64,
}

impl Default for WatchSettings {
    fn default() -> Self {
        Self {
            ttl: secs(DEFAULT_TTL_SECONDS),
            active: secs(DEFAULT_POLL_SECONDS),
            idle_after: secs(DEFAULT_IDLE_AFTER_SECONDS),
            idle: secs(DEFAULT_IDLE_POLL_SECONDS),
            min_remaining: crate::watch::DEFAULT_MIN_REMAINING,
        }
    }
}

impl WatchSettings {
    /// Read settings with `env` (variable lookup; empty values count as unset).
    pub fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let seconds = |name, default, min| read_seconds(env, name, default, min);
        let active = seconds(ENV_POLL_SECONDS, DEFAULT_POLL_SECONDS, MIN_POLL_SECONDS)?;
        let idle = seconds(ENV_IDLE_POLL_SECONDS, DEFAULT_IDLE_POLL_SECONDS, 1)?.max(active);
        Ok(Self {
            ttl: secs(seconds(ENV_TTL_SECONDS, DEFAULT_TTL_SECONDS, 1)?),
            active: secs(active),
            idle_after: secs(seconds(
                ENV_IDLE_AFTER_SECONDS,
                DEFAULT_IDLE_AFTER_SECONDS,
                0,
            )?),
            idle: secs(idle),
            min_remaining: seconds(
                ENV_MIN_RATE_REMAINING,
                crate::watch::DEFAULT_MIN_REMAINING,
                0,
            )?,
        })
    }

    /// The interval after a poll, given how long the pull request has been quiet.
    pub fn interval(&self, quiet_for: Duration) -> Duration {
        if quiet_for >= self.idle_after {
            self.idle
        } else {
            self.active
        }
    }
}

/// The webhook settle delay from `ENV_WEBHOOK_SETTLE_SECONDS`: 15 seconds unless set,
/// and zero is allowed.
pub fn webhook_settle(env: &dyn Fn(&str) -> Option<String>) -> Result<Duration, ConfigError> {
    read_seconds(
        env,
        ENV_WEBHOOK_SETTLE_SECONDS,
        DEFAULT_WEBHOOK_SETTLE_SECONDS,
        0,
    )
    .map(secs)
}

/// Settings longer than `MAX_DELAY` are clamped to it.
fn secs(value: u64) -> Duration {
    crate::watch::clock::seconds_delay(value)
}

fn read_seconds(
    env: &dyn Fn(&str) -> Option<String>,
    name: &'static str,
    default: u64,
    min: u64,
) -> Result<u64, ConfigError> {
    let Some(raw) = env(name).filter(|value| !value.trim().is_empty()) else {
        return Ok(default);
    };
    let value: u64 = raw.trim().parse().map_err(|_| ConfigError::NotANumber {
        name,
        value: raw.clone(),
    })?;
    if value < min {
        return Err(ConfigError::TooSmall { name, min, value });
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }
    }

    fn with(pairs: &[(&str, &str)]) -> Result<WatchSettings, ConfigError> {
        WatchSettings::from_env(&lookup(pairs))
    }

    #[test]
    fn webhook_settle_defaults_to_fifteen_seconds_and_allows_zero() {
        assert_eq!(webhook_settle(&lookup(&[])), Ok(Duration::seconds(15)));
        assert_eq!(
            webhook_settle(&lookup(&[(ENV_WEBHOOK_SETTLE_SECONDS, "0")])),
            Ok(Duration::zero())
        );
        assert_eq!(
            webhook_settle(&lookup(&[(ENV_WEBHOOK_SETTLE_SECONDS, " 40 ")])),
            Ok(Duration::seconds(40))
        );
        let error = webhook_settle(&lookup(&[(ENV_WEBHOOK_SETTLE_SECONDS, "-1")])).unwrap_err();
        assert!(error.to_string().contains(ENV_WEBHOOK_SETTLE_SECONDS));
    }

    #[test]
    fn defaults_follow_the_design() {
        let settings = WatchSettings::default();
        assert_eq!(settings.ttl, Duration::days(3));
        assert_eq!(settings.active, Duration::minutes(15));
        assert_eq!(settings.idle_after, Duration::hours(1));
        assert_eq!(settings.idle, Duration::hours(1));
        assert_eq!(settings.min_remaining, 500);
    }

    #[test]
    fn ttl_is_configurable() {
        let settings = with(&[(ENV_TTL_SECONDS, "600")]).unwrap();
        assert_eq!(settings.ttl, Duration::minutes(10));
    }

    #[test]
    fn idle_never_polls_faster_than_active() {
        let settings = with(&[(ENV_POLL_SECONDS, "7200"), (ENV_IDLE_POLL_SECONDS, "60")]).unwrap();
        assert_eq!(settings.idle, Duration::hours(2));
    }

    #[test]
    fn bad_values_name_the_variable() {
        assert_eq!(
            with(&[(ENV_POLL_SECONDS, "30")]),
            Err(ConfigError::TooSmall {
                name: ENV_POLL_SECONDS,
                min: 60,
                value: 30
            })
        );
        let error = with(&[(ENV_TTL_SECONDS, "soon")]).unwrap_err();
        assert!(error.to_string().contains(ENV_TTL_SECONDS));
    }

    #[test]
    fn interval_switches_to_idle_after_a_quiet_hour() {
        let settings = with(&[(ENV_IDLE_POLL_SECONDS, "7200")]).unwrap();
        assert_eq!(settings.interval(Duration::minutes(59)), settings.active);
        assert_eq!(settings.interval(Duration::hours(1)), Duration::hours(2));
    }
}
