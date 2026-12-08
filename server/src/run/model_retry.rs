//! Defines retry policy for one logical model call.

use std::time::Duration;

use super::ModelCycleFailure;

pub(super) const DEFAULT_MAX_MODEL_RETRIES: u32 = 8;

const BASE_DELAY: Duration = Duration::from_secs(1);
const MAX_DELAY: Duration = Duration::from_secs(30);
const RATE_LIMIT_BASE_DELAY: Duration = Duration::from_secs(5);
const RATE_LIMIT_MAX_DELAY: Duration = Duration::from_secs(60);
/// Deterministic jitter keeps concurrent runs from retrying in lockstep.
const JITTER_NUMERATOR_RANGE: (u64, u64) = (800, 1_200);
const JITTER_DENOMINATOR: u64 = 1_000;

pub(super) fn max_model_retries() -> u32 {
    max_model_retries_for(std::env::var("CURSOR_MODEL_MAX_RETRIES").ok().as_deref())
}

pub(super) fn max_model_retries_for(env_value: Option<&str>) -> u32 {
    let Some(value) = env_value.and_then(|value| value.trim().parse::<u32>().ok()) else {
        return DEFAULT_MAX_MODEL_RETRIES;
    };
    value.min(32)
}

pub(super) fn should_retry(failure: &ModelCycleFailure, retries: u32) -> bool {
    failure.retryable && retries < max_model_retries()
}

/// Exponential backoff with deterministic jitter; rate limits back off from a
/// higher base because an immediate retry is the response a 429 forbids.
pub(super) fn retry_delay(retries: u32, message: &str) -> Duration {
    if let Some(seconds) = retry_after_hint(message) {
        return Duration::from_secs(seconds.clamp(1, 300));
    }
    let (base, max) = if is_rate_limited(message) {
        (RATE_LIMIT_BASE_DELAY, RATE_LIMIT_MAX_DELAY)
    } else {
        (BASE_DELAY, MAX_DELAY)
    };
    let exponent = retries.min(16);
    let growth = 1u64.checked_shl(exponent).unwrap_or(u64::MAX);
    let seconds = base.as_secs().saturating_mul(growth).min(max.as_secs());
    let delay = Duration::from_secs(seconds);
    let jitter = deterministic_jitter(retries, message);
    Duration::from_millis(
        (delay.as_millis() as u64 * jitter / JITTER_DENOMINATOR)
            .max(1)
            .min(max.as_millis() as u64),
    )
}

/// Reads the provider's own Retry-After hint, when the HTTP attempt carried
/// one (`... [retry-after: 30s]`).
fn retry_after_hint(message: &str) -> Option<u64> {
    let marker = "[retry-after: ";
    let start = message.rfind(marker)? + marker.len();
    let rest = &message[start..];
    let end = rest.find('s')?;
    rest[..end].trim().parse().ok()
}

fn is_rate_limited(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("429")
        || message.contains("rate limit")
        || message.contains("too many requests")
}

fn deterministic_jitter(retries: u32, message: &str) -> u64 {
    let mut seed = retries as u64 ^ 0x9E37_79B9_7F4A_7C15;
    for byte in message.as_bytes().iter().take(64) {
        seed ^= *byte as u64;
        seed = seed.wrapping_mul(0x100_0000_01B3);
        seed ^= seed >> 29;
    }
    let (low, high) = JITTER_NUMERATOR_RANGE;
    low + seed % (high - low + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::{ModelCycleFailure, RunFailure};

    fn failure(retryable: bool) -> ModelCycleFailure {
        ModelCycleFailure {
            failure: RunFailure::Provider("failed".into()),
            partial_text: String::new(),
            partial_reasoning: String::new(),
            usage: None,
            retryable,
        }
    }

    #[test]
    fn permits_eight_retries_after_the_initial_attempt() {
        let retryable = failure(true);
        for retries in 0..DEFAULT_MAX_MODEL_RETRIES {
            assert!(should_retry(&retryable, retries));
        }
        assert!(!should_retry(&retryable, DEFAULT_MAX_MODEL_RETRIES));
    }

    #[test]
    fn terminal_failures_never_retry() {
        assert!(!should_retry(&failure(false), 0));
    }

    #[test]
    fn the_retry_budget_comes_from_the_environment_and_is_capped() {
        assert_eq!(max_model_retries_for(None), DEFAULT_MAX_MODEL_RETRIES);
        assert_eq!(max_model_retries_for(Some(" 3 ")), 3);
        assert_eq!(max_model_retries_for(Some("999")), 32);
        assert_eq!(max_model_retries_for(Some("not-a-number")), 8);
        assert_eq!(max_model_retries_for(Some("0")), 0);
    }

    #[test]
    fn the_delay_grows_exponentially_and_is_capped() {
        for (retries, base_ms) in [(0_u32, 1_000_u64), (1, 2_000), (2, 4_000)] {
            let delay = retry_delay(retries, "provider error");
            let millis = delay.as_millis() as u64;
            assert!(
                millis * 1_000 >= base_ms * 800 && millis * 1_000 <= base_ms * 1_200,
                "retry {retries}: {delay:?}"
            );
        }
        for retries in [8_u32, 20] {
            let delay = retry_delay(retries, "provider error");
            assert!(
                delay >= Duration::from_secs(24) && delay <= Duration::from_secs(30),
                "retry {retries}: {delay:?}"
            );
        }
    }

    #[test]
    fn rate_limits_back_off_from_a_higher_base() {
        assert_eq!(
            retry_delay(0, "test 429 Too Many Requests [retry-after: 7s]: slow down"),
            Duration::from_secs(7)
        );
        assert_eq!(
            retry_delay(0, "test 429 Too Many Requests [retry-after: 0s]: slow down"),
            Duration::from_secs(1)
        );

        let delay = retry_delay(0, "Anthropic 429: too many requests");
        assert!(delay >= Duration::from_millis(4_000), "{delay:?}");
        assert!(delay <= Duration::from_millis(6_000), "{delay:?}");
        assert_eq!(
            retry_delay(10, "Anthropic 429: too many requests"),
            Duration::from_secs(60)
        );
    }

    #[test]
    fn jitter_stays_within_twenty_percent_and_is_stable_for_one_input() {
        let growth = |retries: u32| 1u64 << retries.min(16);
        for retries in 0..8_u32 {
            let message = "provider error";
            let first = retry_delay(retries, message);
            let second = retry_delay(retries, message);
            assert_eq!(first, second);
            let base_ms = growth(retries).min(30) * 1_000;
            let millis = first.as_millis() as u64;
            assert!(
                millis * 1_000 >= base_ms * 800 && millis * 1_000 <= base_ms * 1_200,
                "retry {retries}: {millis}ms (base {base_ms}ms)"
            );
        }
    }
}
