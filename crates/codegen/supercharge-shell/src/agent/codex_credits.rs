//! Read-only plan-usage text for ChatGPT (Codex) subscription logins.
//!
//! The Codex backend reports quota in response headers on every request, so this
//! module formats what the session already captured; it never makes its own call.
//! When no response has arrived yet there is nothing to show, and that is stated
//! rather than rendered as zero usage.

use supercharge_sampling_types::PlanQuota;

/// `/credits` body for a Codex plan. `quota` is the value the session last saw.
pub fn codex_credits_report(quota: Option<&PlanQuota>) -> String {
    let Some(quota) = quota else {
        return "ChatGPT (Codex)\nPlan usage appears after the first completed request. \
                The Codex backend reports quota in response headers, so run a turn, then open /credits again."
            .to_owned();
    };

    let mut lines = vec!["ChatGPT (Codex)".to_owned()];
    if let Some(plan) = quota.plan_type.as_deref() {
        lines.push(format!("Plan: {plan}"));
    }

    if let Some(used) = quota.primary_used_percent {
        lines.push(format!(
            "{}: {} used, {} left",
            window_label(quota.primary_window_minutes, "Short window"),
            pct(used),
            pct((100.0 - used).max(0.0)),
        ));
        if let Some(reset) = quota
            .primary_reset_at
            .and_then(|at| reset_display(at, quota.primary_window_minutes))
        {
            lines.push(format!("Resets: {reset}"));
        }
    }

    if let Some(used) = quota.secondary_used_percent {
        lines.push(format!(
            "{}: {} used, {} left",
            window_label(quota.secondary_window_minutes, "Long window"),
            pct(used),
            pct((100.0 - used).max(0.0)),
        ));
        if let Some(reset) = quota
            .secondary_reset_at
            .and_then(|at| reset_display(at, quota.secondary_window_minutes))
        {
            lines.push(format!("Resets: {reset}"));
        }
    }

    // Only meaningful once the plan allowance is exhausted; Codex draws credits
    // after that point, so a zero balance alongside unused allowance is normal.
    if let Some(balance) = quota.credits_balance {
        lines.push(format!("Credits balance: {balance}"));
    }

    lines.join("\n")
}

/// Human window name from the provider's minute count.
fn window_label(minutes: Option<u64>, fallback: &str) -> String {
    match minutes {
        Some(300) => "5-hour window".to_owned(),
        Some(10_080) => "Weekly window".to_owned(),
        Some(m) if m % 1_440 == 0 => format!("{} day window", m / 1_440),
        Some(m) if m % 60 == 0 => format!("{} hour window", m / 60),
        Some(m) => format!("{m} min window"),
        None => fallback.to_owned(),
    }
}

/// Percent with no trailing `.0` on whole numbers.
fn pct(value: f64) -> String {
    if (value - value.round()).abs() < f64::EPSILON {
        format!("{}%", value.round() as i64)
    } else {
        format!("{value:.1}%")
    }
}

/// Reset time as a relative duration; the earliest a window can free up.
fn reset_display(reset_at_secs: u64, _window: Option<u64>) -> Option<String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let left = reset_at_secs.saturating_sub(now);
    if left == 0 {
        return Some("now".to_owned());
    }
    let hours = left / 3_600;
    let minutes = (left % 3_600) / 60;
    Some(if hours > 0 {
        format!("in {hours}h {minutes}m")
    } else {
        format!("in {minutes}m")
    })
}

/// One-line status for the footer bar: the window a user will hit first.
pub fn codex_usage_status(quota: &PlanQuota) -> Option<String> {
    let used = quota.binding_used_percent()?;
    let plan = quota.plan_type.as_deref().unwrap_or("chatgpt");
    let label = match (
        quota.primary_used_percent,
        quota.secondary_used_percent,
    ) {
        (Some(primary), Some(secondary)) if secondary > primary => "wk",
        _ => "5h",
    };
    Some(format!("{plan} · {label} {} used", pct(used)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quota() -> PlanQuota {
        PlanQuota {
            plan_type: Some("plus".into()),
            primary_used_percent: Some(43.0),
            secondary_used_percent: Some(30.0),
            primary_window_minutes: Some(300),
            secondary_window_minutes: Some(10_080),
            credits_balance: Some(0),
            ..Default::default()
        }
    }

    #[test]
    fn report_names_both_windows_and_plan() {
        let text = codex_credits_report(Some(&quota()));
        assert!(text.contains("Plan: plus"));
        assert!(text.contains("5-hour window: 43% used, 57% left"));
        assert!(text.contains("Weekly window: 30% used, 70% left"));
    }

    #[test]
    fn report_without_quota_explains_why() {
        let text = codex_credits_report(None);
        assert!(text.contains("after the first completed request"));
    }

    #[test]
    fn status_reports_the_binding_window() {
        let status = codex_usage_status(&quota()).unwrap();
        assert_eq!(status, "plus · 5h 43% used");

        let mut weekly_heavy = quota();
        weekly_heavy.secondary_used_percent = Some(80.0);
        assert_eq!(
            codex_usage_status(&weekly_heavy).unwrap(),
            "plus · wk 80% used"
        );
    }

    #[test]
    fn status_is_none_without_usage() {
        assert!(codex_usage_status(&PlanQuota::default()).is_none());
    }

    #[test]
    fn window_labels_cover_known_and_generic_minutes() {
        assert_eq!(window_label(Some(300), "x"), "5-hour window");
        assert_eq!(window_label(Some(10_080), "x"), "Weekly window");
        assert_eq!(window_label(Some(120), "x"), "2 hour window");
        assert_eq!(window_label(Some(45), "x"), "45 min window");
        assert_eq!(window_label(None, "fallback"), "fallback");
    }
}
