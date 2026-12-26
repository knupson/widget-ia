use serde_json::{json, Value};
use std::collections::HashMap;
#[derive(Default)]
pub struct QuotaThresholds {
    windows: HashMap<String, (f64, Vec<i32>)>,
}
impl QuotaThresholds {
    pub fn notify(&mut self, provider: &str, quota: &Value, now: i64) -> Vec<Value> {
        let mut alerts = vec![];
        if quota.is_null() || crate::config::truthy(&quota["stale"]) || quota["available"] == false
        {
            return alerts;
        }
        if provider == "codex"
            && !["codex-app-server", "local-session"]
                .contains(&quota["source"].as_str().unwrap_or(""))
        {
            return alerts;
        }
        for (key, label, pct_key, reset_key, estimate_key) in [
            (
                "5h",
                "de 5h",
                "fiveHourPct",
                "nextFiveHourResetAt",
                "nextFiveHourResetEstimated",
            ),
            (
                "7d",
                "semanal",
                "sevenDayPct",
                "nextWeeklyResetAt",
                "nextWeeklyResetEstimated",
            ),
        ] {
            let estimate = &quota[estimate_key];
            if crate::config::truthy(estimate)
                || (crate::config::truthy(&quota["estimated"]) && estimate.is_null())
            {
                continue;
            }
            let (Some(pct), Some(reset)) = (quota[pct_key].as_f64(), quota[reset_key].as_f64())
            else {
                continue;
            };
            if reset <= now as f64 {
                continue;
            }
            let window = self
                .windows
                .entry(format!("{provider}:{key}"))
                .or_insert((reset, vec![]));
            if (window.0 - reset).abs() > 600000. {
                *window = (reset, vec![]);
            }
            let mut threshold = None;
            for t in [80, 95] {
                if pct >= t as f64 && !window.1.contains(&t) {
                    window.1.push(t);
                    threshold = Some(t);
                }
            }
            let Some(threshold) = threshold else {
                continue;
            };
            let minutes = ((reset - now as f64) / 60000.).ceil() as i64;
            let (days, hours) = (minutes / 1440, (minutes % 1440) / 60);
            let countdown = if days > 0 {
                format!("{days}d {hours}h")
            } else if hours > 0 {
                format!("{hours}h {}m", minutes % 60)
            } else {
                format!("{minutes}m")
            };
            let name = if provider == "claude" {
                "Claude"
            } else {
                "Codex"
            };
            alerts.push(json!({"alertType":"quota_threshold","provider":provider,"providerLabel":name,
                "title":format!("{name} {label} al {threshold}% · resetea en {countdown}"),
                "message":format!("Consumo actual: {}%.",super::runtime::js_string(&quota[pct_key])),"timestamp":now}));
        }
        alerts
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deduplication_and_reset_tolerance() {
        let mut n = QuotaThresholds::default();
        let mut q = json!({"fiveHourPct":96,"nextFiveHourResetAt":7200000});
        assert_eq!(
            n.notify("claude", &q, 0)[0]["title"],
            "Claude de 5h al 95% · resetea en 2h 0m"
        );
        assert!(n.notify("claude", &q, 0).is_empty());
        q["nextFiveHourResetAt"] = json!(7800000);
        assert!(n.notify("claude", &q, 0).is_empty());
        q["nextFiveHourResetAt"] = json!(7800001);
        assert_eq!(n.notify("claude", &q, 0).len(), 1);
    }
    #[test]
    fn rejects_stale_unknown_estimated_and_untrusted_codex() {
        for extra in [
            json!({"stale":true}),
            json!({"available":false}),
            json!({"estimated":true}),
            json!({"nextFiveHourResetEstimated":true}),
        ] {
            let mut q = json!({"fiveHourPct":95,"nextFiveHourResetAt":60000});
            q.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(QuotaThresholds::default()
                .notify("claude", &q, 0)
                .is_empty());
        }
        let mut q = json!({"fiveHourPct":80,"nextFiveHourResetAt":60000});
        assert!(QuotaThresholds::default().notify("codex", &q, 0).is_empty());
        q["source"] = json!("local-session");
        assert_eq!(
            QuotaThresholds::default().notify("codex", &q, 0)[0]["message"],
            "Consumo actual: 80%."
        );
    }
    #[test]
    fn successive_thresholds_weekly_countdown_and_expired_windows() {
        let mut n = QuotaThresholds::default();
        let mut quota = json!({"fiveHourPct":79.9,"nextFiveHourResetAt":61000,"sevenDayPct":80,"nextWeeklyResetAt":176460000,"estimated":true,"nextWeeklyResetEstimated":false});
        let first = n.notify("claude", &quota, 0);
        assert_eq!(first.len(), 1);
        assert_eq!(
            first[0]["title"],
            "Claude semanal al 80% · resetea en 2d 1h"
        );
        quota["sevenDayPct"] = json!(95.2);
        assert_eq!(
            n.notify("claude", &quota, 0)[0]["message"],
            "Consumo actual: 95.2%."
        );
        quota["sevenDayPct"] = json!(90);
        assert!(n.notify("claude", &quota, 0).is_empty());
        quota["estimated"] = json!(false);
        quota["fiveHourPct"] = json!(80.0);
        assert_eq!(
            n.notify("claude", &quota, 0)[0]["title"],
            "Claude de 5h al 80% · resetea en 2m"
        );
        quota["fiveHourPct"] = json!(95);
        assert!(n.notify("claude", &quota, 176460000).is_empty());
    }
}
