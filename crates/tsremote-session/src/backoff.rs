//! Reconnect back-off.

use std::time::Duration;

/// Delay before reconnect attempt number `attempt` (1-based): exponential
/// growth from `initial`, capped at `max`, with the given jitter applied.
///
/// `jitter` is a value in `0.0..=1.0` taken from a random source; it spreads
/// the delay over 80%..=120% so that many devices do not retry in lock-step.
pub fn delay(attempt: u32, initial: Duration, max: Duration, jitter: f64) -> Duration {
    let exponent = attempt.saturating_sub(1).min(20);
    let base = initial.saturating_mul(1u32 << exponent).min(max);
    let factor = 0.8 + 0.4 * jitter.clamp(0.0, 1.0);
    base.mul_f64(factor).min(max)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INITIAL: Duration = Duration::from_millis(500);
    const MAX: Duration = Duration::from_secs(30);

    #[test]
    fn grows_exponentially_until_the_cap() {
        let mid = |attempt| delay(attempt, INITIAL, MAX, 0.5);
        assert_eq!(mid(1), Duration::from_millis(500));
        assert_eq!(mid(2), Duration::from_millis(1000));
        assert_eq!(mid(3), Duration::from_millis(2000));
        assert_eq!(mid(7), MAX);
        assert_eq!(mid(1000), MAX);
        assert_eq!(mid(0), Duration::from_millis(500));
    }

    #[test]
    fn jitter_stays_within_twenty_percent_and_below_the_cap() {
        assert_eq!(delay(1, INITIAL, MAX, 0.0), Duration::from_millis(400));
        assert_eq!(delay(1, INITIAL, MAX, 1.0), Duration::from_millis(600));
        assert_eq!(delay(50, INITIAL, MAX, 1.0), MAX);
        assert_eq!(delay(1, INITIAL, MAX, 7.0), Duration::from_millis(600));
    }
}
