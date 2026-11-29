use std::sync::Mutex;
#[cfg(windows)]
use std::time::Duration;

use chrono::Utc;
use serde::Serialize;
use tauri::Manager;

use crate::commands::{
    ProviderLocalUsageSummary, ProviderUsageSnapshot, RateWindowSnapshot,
    cached_provider_local_usage_summary,
};
use crate::state::AppState;

pub const STATUS_PIPE_NAME: &str = r"\\.\pipe\Ceiling.Status";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PowerToysSnapshot {
    version: u32,
    updated_at: String,
    providers: Vec<PowerToysProviderSnapshot>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PowerToysProviderSnapshot {
    id: String,
    name: String,
    /// Which account this entry reports. A provider can appear more than once,
    /// so `id` alone no longer identifies an entry; consumers keying on it
    /// would collapse two accounts into one.
    account_id: Option<String>,
    /// Human name for that account, so two entries for one provider are not
    /// two indistinguishable rows.
    account_label: Option<String>,
    status_text: String,
    subtitle: Option<String>,
    primary_label: Option<String>,
    primary: RateWindowSnapshot,
    secondary_label: Option<String>,
    secondary: Option<RateWindowSnapshot>,
    today_cost: Option<f64>,
    thirty_day_cost: Option<f64>,
    latest_tokens: Option<u64>,
    thirty_day_tokens: Option<u64>,
    top_model: Option<String>,
    updated_at: String,
    error: Option<String>,
    /// The latest refresh failed and these numbers are the last reading that
    /// succeeded (`updated_at` is when that was). `stale_error` says why.
    stale: bool,
    stale_error: Option<String>,
}

#[cfg(not(windows))]
pub fn install(_app: tauri::AppHandle) {}

#[cfg(windows)]
pub fn install(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        run_status_pipe(app).await;
    });
}

pub fn snapshot(app: &tauri::AppHandle) -> PowerToysSnapshot {
    let providers = app
        .state::<Mutex<AppState>>()
        .lock()
        .map(|guard| guard.provider_cache.clone())
        .unwrap_or_default()
        .into_iter()
        .map(provider_snapshot)
        .collect();

    PowerToysSnapshot {
        version: 1,
        updated_at: Utc::now().to_rfc3339(),
        providers,
    }
}

fn provider_snapshot(provider: ProviderUsageSnapshot) -> PowerToysProviderSnapshot {
    let local_usage = cached_local_usage(&provider.provider_id);
    let status_text = status_text(&provider);
    let stale = provider.is_retained_after_failure();
    let subtitle = stale_subtitle(stale, provider_subtitle(&provider, local_usage.as_ref()));

    PowerToysProviderSnapshot {
        id: provider.provider_id,
        name: provider.display_name,
        account_id: provider.account_id,
        account_label: provider.account_label,
        status_text,
        subtitle,
        primary_label: provider.primary_label,
        primary: provider.primary,
        secondary_label: provider.secondary_label,
        secondary: provider.secondary,
        today_cost: local_usage.as_ref().and_then(|summary| summary.today_cost),
        thirty_day_cost: local_usage
            .as_ref()
            .and_then(|summary| summary.thirty_day_cost),
        latest_tokens: local_usage
            .as_ref()
            .and_then(|summary| summary.latest_tokens),
        thirty_day_tokens: local_usage
            .as_ref()
            .and_then(|summary| summary.thirty_day_tokens),
        top_model: local_usage.and_then(|summary| summary.top_model),
        updated_at: provider.updated_at,
        error: provider.error,
        stale,
        stale_error: provider.stale_error,
    }
}

/// Lead the subtitle with "Stale" for a kept reading, so a launcher that only
/// shows the text still tells old numbers from live ones.
fn stale_subtitle(stale: bool, subtitle: Option<String>) -> Option<String> {
    if !stale {
        return subtitle;
    }
    Some(match subtitle {
        Some(text) => format!("Stale · {text}"),
        None => "Stale".to_string(),
    })
}

/// Headline for the primary window.
///
/// A provider that could not report its primary window still has to send one,
/// so it sends 0% plus a marker row. Printing that as "0%" claimed an unused
/// session for a window nobody measured; the other surfaces already check the
/// marker.
fn status_text(provider: &ProviderUsageSnapshot) -> String {
    if provider.error.is_some() {
        return "error".to_string();
    }
    match crate::taskbar_widget::primary_named_state(provider) {
        Some("unavailable") => "unavailable".to_string(),
        Some(_) => "not enforced".to_string(),
        None => format!("{}%", provider.primary.used_percent.round()),
    }
}

/// The primary window's reset for the subtitle, in the user's local time.
///
/// `reset_description` is formatted by the backend as UTC wall time with no
/// zone (`Mar 5 at 3:00PM`), so showing it as-is was off by the UTC offset.
/// It stays the fallback for windows with no timestamp, where it can carry
/// text that is not a time at all.
fn reset_subtitle<Tz>(window: &RateWindowSnapshot, zone: &Tz) -> Option<String>
where
    Tz: chrono::TimeZone,
    Tz::Offset: std::fmt::Display,
{
    window
        .resets_at
        .as_deref()
        .and_then(|resets_at| chrono::DateTime::parse_from_rfc3339(resets_at).ok())
        .map(|resets_at| {
            resets_at
                .with_timezone(zone)
                .format("%b %-d at %-I:%M%p")
                .to_string()
        })
        .or_else(|| window.reset_description.clone())
}

fn provider_subtitle(
    provider: &ProviderUsageSnapshot,
    local_usage: Option<&ProviderLocalUsageSummary>,
) -> Option<String> {
    let mut parts = Vec::new();
    if let (Some(label), Some(secondary)) = (&provider.secondary_label, &provider.secondary) {
        parts.push(format!("{} {}%", label, secondary.used_percent.round()));
    }
    if let Some(cost) = local_usage.and_then(|summary| summary.today_cost) {
        parts.push(format!("Today ${cost:.2}"));
    }
    if parts.is_empty() {
        reset_subtitle(&provider.primary, &chrono::Local)
    } else {
        Some(parts.join(" · "))
    }
}

fn cached_local_usage(provider_id: &str) -> Option<ProviderLocalUsageSummary> {
    cached_provider_local_usage_summary(provider_id)
}

#[cfg(windows)]
async fn run_status_pipe(app: tauri::AppHandle) {
    use tokio::io::AsyncWriteExt;
    use tokio::net::windows::named_pipe::ServerOptions;

    loop {
        let server = match codexbar::windows_security::CurrentUserOnlySecurityDescriptor::new()
            .and_then(|mut security| {
                let mut attributes = security.security_attributes();
                unsafe {
                    ServerOptions::new().create_with_security_attributes_raw(
                        STATUS_PIPE_NAME,
                        attributes.as_mut_ptr(),
                    )
                }
            }) {
            Ok(server) => server,
            Err(err) => {
                tracing::warn!("failed to create PowerToys status pipe: {err}");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };

        if let Err(err) = server.connect().await {
            tracing::warn!("PowerToys status pipe connection failed: {err}");
            continue;
        }

        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let mut server = server;
            let payload = serde_json::to_vec(&snapshot(&app)).unwrap_or_else(|err| {
                tracing::warn!("failed to serialize PowerToys snapshot: {err}");
                b"{\"version\":1,\"providers\":[]}".to_vec()
            });
            let _ = server.write_all(&payload).await;
            let _ = server.write_all(b"\n").await;
            let _ = server.flush().await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate_window(used_percent: f64) -> RateWindowSnapshot {
        RateWindowSnapshot {
            used_percent,
            remaining_percent: 100.0 - used_percent,
            window_minutes: None,
            resets_at: None,
            reset_description: None,
            is_exhausted: false,
            reserve_percent: None,
            reserve_description: None,
            reserve_eta_seconds: None,
            reserve_will_last_to_reset: false,
        }
    }

    fn snapshot_with_primary(primary: RateWindowSnapshot) -> ProviderUsageSnapshot {
        ProviderUsageSnapshot {
            provider_id: "claude".to_string(),
            display_name: "Claude".to_string(),
            primary,
            primary_label: Some("Session".to_string()),
            secondary: None,
            secondary_label: None,
            model_specific: None,
            tertiary: None,
            tertiary_label: None,
            extra_rate_windows: Vec::new(),
            inactive_rate_windows: Vec::new(),
            promo_signals: Vec::new(),
            reset_credits_available: None,
            cost: None,
            plan_name: None,
            account_email: None,
            source_label: "oauth".to_string(),
            updated_at: "2026-07-09T00:00:00Z".to_string(),
            error: None,
            pace: None,
            account_organization: None,
            tray_status_label: None,
            account_id: None,
            account_label: None,
            account_tint: None,
            fetch_duration_ms: None,
            wayfinder_usage: None,
            stale_error: None,
        }
    }

    fn inactive_row(id: &str, state: &str) -> crate::commands::InactiveRateWindowSnapshot {
        crate::commands::InactiveRateWindowSnapshot {
            id: id.to_string(),
            title: "Session".to_string(),
            description: String::new(),
            state: state.to_string(),
        }
    }

    #[test]
    fn status_text_is_the_primary_percent_for_a_real_reading() {
        assert_eq!(
            status_text(&snapshot_with_primary(rate_window(42.4))),
            "42%"
        );
    }

    /// Claude with no five-hour data sends 0% plus a `claude-session` marker.
    #[test]
    fn status_text_does_not_print_a_placeholder_as_zero_percent() {
        let mut unavailable = snapshot_with_primary(rate_window(0.0));
        unavailable
            .inactive_rate_windows
            .push(inactive_row("claude-session", "unavailable"));
        assert_eq!(status_text(&unavailable), "unavailable");

        let mut not_enforced = snapshot_with_primary(rate_window(0.0));
        not_enforced.provider_id = "cursor".to_string();
        not_enforced
            .inactive_rate_windows
            .push(inactive_row("cursor-monthly", "notEnforced"));
        assert_eq!(status_text(&not_enforced), "not enforced");
    }

    #[test]
    fn a_kept_reading_is_marked_stale() {
        let mut kept = snapshot_with_primary(rate_window(42.0));
        kept.stale_error = Some("Timeout".to_string());
        let entry = provider_snapshot(kept);
        assert!(entry.stale);
        assert_eq!(entry.stale_error.as_deref(), Some("Timeout"));
        assert_eq!(entry.status_text, "42%");
        assert!(
            entry
                .subtitle
                .as_deref()
                .is_some_and(|s| s.starts_with("Stale")),
            "{:?}",
            entry.subtitle
        );

        let live = provider_snapshot(snapshot_with_primary(rate_window(42.0)));
        assert!(!live.stale);
        assert!(live.stale_error.is_none());
        assert!(!live.subtitle.as_deref().unwrap_or("").starts_with("Stale"));
    }

    #[test]
    fn stale_subtitle_prefixes_or_stands_alone() {
        assert_eq!(
            stale_subtitle(true, Some("Weekly 40%".to_string())).as_deref(),
            Some("Stale · Weekly 40%")
        );
        assert_eq!(stale_subtitle(true, None).as_deref(), Some("Stale"));
        assert_eq!(
            stale_subtitle(false, Some("Weekly 40%".to_string())).as_deref(),
            Some("Weekly 40%")
        );
        assert_eq!(stale_subtitle(false, None), None);
    }

    #[test]
    fn status_text_reports_a_failed_fetch_as_error() {
        let mut failed = snapshot_with_primary(rate_window(0.0));
        failed.error = Some("Timeout".to_string());
        assert_eq!(status_text(&failed), "error");
    }

    /// The backend's `reset_description` is UTC wall time with no zone.
    #[test]
    fn reset_subtitle_is_converted_to_the_local_zone() {
        let mut window = rate_window(10.0);
        window.resets_at = Some("2026-03-05T15:00:00Z".to_string());
        window.reset_description = Some("Mar 5 at 3:00PM".to_string());

        let new_york = chrono::FixedOffset::west_opt(5 * 3600).expect("offset");
        assert_eq!(
            reset_subtitle(&window, &new_york).as_deref(),
            Some("Mar 5 at 10:00AM")
        );
        let tokyo = chrono::FixedOffset::east_opt(9 * 3600).expect("offset");
        assert_eq!(
            reset_subtitle(&window, &tokyo).as_deref(),
            Some("Mar 6 at 12:00AM")
        );
    }

    #[test]
    fn reset_subtitle_falls_back_to_the_description_without_a_timestamp() {
        let mut window = rate_window(10.0);
        window.reset_description = Some("Billed monthly".to_string());
        assert_eq!(
            reset_subtitle(&window, &chrono::Utc).as_deref(),
            Some("Billed monthly")
        );

        window.resets_at = Some("not a timestamp".to_string());
        assert_eq!(
            reset_subtitle(&window, &chrono::Utc).as_deref(),
            Some("Billed monthly")
        );
        assert_eq!(reset_subtitle(&rate_window(10.0), &chrono::Utc), None);
    }

    #[test]
    fn provider_snapshot_omits_account_identity_fields() {
        let snapshot = provider_snapshot(ProviderUsageSnapshot {
            provider_id: "test-provider".to_string(),
            display_name: "Test Provider".to_string(),
            primary: rate_window(42.0),
            primary_label: Some("Session".to_string()),
            secondary: None,
            secondary_label: None,
            model_specific: None,
            tertiary: None,
            tertiary_label: None,
            extra_rate_windows: Vec::new(),
            inactive_rate_windows: Vec::new(),
            promo_signals: Vec::new(),
            reset_credits_available: None,
            cost: None,
            plan_name: Some("Team".to_string()),
            account_email: Some("dev@example.com".to_string()),
            source_label: "web".to_string(),
            updated_at: "2026-07-09T00:00:00Z".to_string(),
            error: None,
            pace: None,
            account_organization: Some("Example Org".to_string()),
            tray_status_label: None,
            account_id: None,
            account_label: None,
            account_tint: None,
            fetch_duration_ms: None,
            wayfinder_usage: None,
            stale_error: None,
        });
        let value = serde_json::to_value(snapshot).unwrap();

        assert!(value.get("planName").is_none());
        assert!(value.get("accountEmail").is_none());
    }

    #[test]
    fn provider_snapshot_includes_cached_local_usage_fields() {
        crate::commands::cache_provider_local_usage_summary_for_test(
            "test-provider",
            Some(ProviderLocalUsageSummary {
                today_cost: Some(1.25),
                last_session_cost: Some(0.5),
                last_session_tokens: Some(1_200),
                last_session_token_breakdown: None,
                seven_day_cost: Some(4.0),
                seven_day_tokens: Some(12_000),
                seven_day_token_breakdown: None,
                seven_day_priced_tokens: 12_000,
                seven_day_total_model_tokens: 12_000,
                thirty_day_cost: Some(12.5),
                thirty_day_tokens: Some(42_000),
                thirty_day_token_breakdown: None,
                thirty_day_priced_tokens: 42_000,
                thirty_day_total_model_tokens: 42_000,
                current_windows: Vec::new(),
                comparison_periods: Vec::new(),
                latest_tokens: Some(1_200),
                top_model: Some("gpt-5".to_string()),
                model_breakdown: Vec::new(),
                effort_breakdown: Vec::new(),
                plan_breakdown: Vec::new(),
                project_breakdown: Vec::new(),
                estimate_note: "cached".to_string(),
                token_cost_updated_at_ms: 1234,
            }),
        );

        let snapshot = provider_snapshot(ProviderUsageSnapshot {
            provider_id: "test-provider".to_string(),
            display_name: "Test Provider".to_string(),
            primary: rate_window(42.0),
            primary_label: Some("Session".to_string()),
            secondary: None,
            secondary_label: None,
            model_specific: None,
            tertiary: None,
            tertiary_label: None,
            extra_rate_windows: Vec::new(),
            inactive_rate_windows: Vec::new(),
            promo_signals: Vec::new(),
            reset_credits_available: None,
            cost: None,
            plan_name: None,
            account_email: None,
            source_label: "web".to_string(),
            updated_at: "2026-07-09T00:00:00Z".to_string(),
            error: None,
            pace: None,
            account_organization: None,
            tray_status_label: None,
            account_id: None,
            account_label: None,
            account_tint: None,
            fetch_duration_ms: None,
            wayfinder_usage: None,
            stale_error: None,
        });
        let value = serde_json::to_value(snapshot).unwrap();

        assert_eq!(value.get("todayCost").and_then(|v| v.as_f64()), Some(1.25));
        assert_eq!(
            value.get("thirtyDayCost").and_then(|v| v.as_f64()),
            Some(12.5)
        );
        assert_eq!(
            value.get("latestTokens").and_then(|v| v.as_u64()),
            Some(1_200)
        );
        assert_eq!(
            value.get("thirtyDayTokens").and_then(|v| v.as_u64()),
            Some(42_000)
        );
        assert_eq!(
            value.get("topModel").and_then(|v| v.as_str()),
            Some("gpt-5")
        );
    }
}
