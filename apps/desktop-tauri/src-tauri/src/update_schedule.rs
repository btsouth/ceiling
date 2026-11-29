//! Background update checks.
//!
//! The check used to run once, two seconds after the main webview mounted. A
//! start-at-login launch that beat the network failed that one check and never
//! tried again, and a tray session left running for weeks never looked a second
//! time. This loop owns the schedule instead: check shortly after start, retry
//! with backoff while the check fails, then repeat on a long interval. It also
//! honours "auto-download updates", so that no longer depends on a window
//! having loaded.

use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use codexbar::settings::Settings;
use tauri::Manager;

use crate::commands::CheckCompletion;
use crate::state::AppState;

/// Delay before the first check, so startup is not competing with it.
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(10);
/// How often to look again once a check has succeeded.
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// First retry delay after a failed check; doubles per consecutive failure.
const RETRY_BASE_DELAY: Duration = Duration::from_secs(60);
/// Upper bound for the retry delay.
const RETRY_MAX_DELAY: Duration = Duration::from_secs(60 * 60);
/// How soon to look again when another check or a download held the slot.
const BUSY_RETRY_DELAY: Duration = Duration::from_secs(5 * 60);
/// The loop wakes at least this often and compares wall-clock time, so a
/// machine that slept through a deadline checks soon after it resumes.
const MAX_SLEEP: Duration = Duration::from_secs(60);

/// Delay until the next check, and the failure streak to carry forward.
fn next_check_delay(outcome: CheckCompletion, consecutive_failures: u32) -> (Duration, u32) {
    match outcome {
        CheckCompletion::Succeeded => (CHECK_INTERVAL, 0),
        CheckCompletion::Skipped => (BUSY_RETRY_DELAY, consecutive_failures),
        CheckCompletion::Failed => {
            let failures = consecutive_failures.saturating_add(1);
            (retry_delay(failures), failures)
        }
    }
}

/// 1 minute, 2, 4, ... capped at an hour.
fn retry_delay(consecutive_failures: u32) -> Duration {
    let doublings = consecutive_failures.saturating_sub(1).min(16);
    RETRY_BASE_DELAY
        .saturating_mul(1u32 << doublings)
        .min(RETRY_MAX_DELAY)
}

/// How long to sleep before looking at the clock again.
fn sleep_until_due(now: DateTime<Utc>, due: DateTime<Utc>) -> Duration {
    (due - now)
        .to_std()
        .unwrap_or(Duration::ZERO)
        .clamp(Duration::from_secs(1), MAX_SLEEP)
}

pub fn install(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut consecutive_failures = 0u32;
        let mut due = Utc::now() + FIRST_CHECK_DELAY;
        loop {
            let now = Utc::now();
            if now < due {
                tokio::time::sleep(sleep_until_due(now, due)).await;
                continue;
            }

            let outcome = check_once(&app).await;
            let (delay, failures) = next_check_delay(outcome, consecutive_failures);
            consecutive_failures = failures;
            due = Utc::now() + delay;
        }
    });
}

async fn check_once(app: &tauri::AppHandle) -> CheckCompletion {
    let state = app.state::<Mutex<AppState>>();
    let completion = match crate::commands::run_update_check_reporting(
        app,
        &state,
        crate::commands::CheckOrigin::Scheduled,
    )
    .await
    {
        Ok((_, completion)) => completion,
        Err(error) => {
            tracing::warn!(%error, "scheduled update check could not run");
            return CheckCompletion::Failed;
        }
    };
    if completion == CheckCompletion::Succeeded && Settings::load().auto_download_updates {
        crate::commands::start_download_if_available(app, &state);
    }
    completion
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_completed_check_waits_the_long_interval_and_clears_the_streak() {
        assert_eq!(
            next_check_delay(CheckCompletion::Succeeded, 5),
            (CHECK_INTERVAL, 0)
        );
    }

    /// The start-at-login case: the first check fails because the network is
    /// not up yet. It must be retried soon, not left until the next launch.
    #[test]
    fn a_failed_check_is_retried_with_backoff() {
        let mut failures = 0;
        let mut delays = Vec::new();
        for _ in 0..8 {
            let (delay, next) = next_check_delay(CheckCompletion::Failed, failures);
            failures = next;
            delays.push(delay.as_secs());
        }
        assert_eq!(delays, vec![60, 120, 240, 480, 960, 1920, 3600, 3600]);
        assert_eq!(failures, 8);
    }

    #[test]
    fn retry_delay_never_exceeds_the_cap_or_overflows() {
        assert_eq!(retry_delay(0), RETRY_BASE_DELAY);
        assert_eq!(retry_delay(1), RETRY_BASE_DELAY);
        assert_eq!(retry_delay(u32::MAX), RETRY_MAX_DELAY);
    }

    #[test]
    fn a_busy_slot_is_looked_at_again_soon_without_counting_as_a_failure() {
        assert_eq!(
            next_check_delay(CheckCompletion::Skipped, 3),
            (BUSY_RETRY_DELAY, 3)
        );
    }

    #[test]
    fn the_loop_wakes_at_least_once_a_minute_and_at_most_once_a_second() {
        let now = DateTime::parse_from_rfc3339("2026-07-21T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            sleep_until_due(now, now + chrono::Duration::hours(6)),
            MAX_SLEEP
        );
        assert_eq!(
            sleep_until_due(now, now + chrono::Duration::seconds(10)),
            Duration::from_secs(10)
        );
        assert_eq!(
            sleep_until_due(now, now - chrono::Duration::hours(1)),
            Duration::from_secs(1)
        );
    }
}
