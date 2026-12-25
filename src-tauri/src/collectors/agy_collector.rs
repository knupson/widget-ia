use super::*;
use crate::config::number;
use crate::server::snapshot::zero_bucket;
use serde_json::json;
pub struct AgyCollector;
impl Collector for AgyCollector {
    fn collect(&self, config: &Value, _: &Value, now: i64) -> CollectedData {
        // TODO(port): agyCollector.js
        let week = 604_800_000i64;
        let anchor = chrono::DateTime::parse_from_rfc3339("2026-11-05T22:29:06-03:00")
            .unwrap()
            .timestamp_millis();
        let start = anchor + (now - anchor).div_euclid(week) * week;
        let end = start + week;
        let history:Vec<Value>=(0..24).rev().map(|h| json!({"t":if h==0 {now} else {(now/900000-h*4)*900000},"fh":null,"sd":if h==0 {json!(0)} else {Value::Null}})).collect();
        let fh = number(&config["agyFiveHourLimitM"])
            .filter(|n| *n != 0.)
            .unwrap_or(25.);
        let sd = number(&config["agySevenDayLimitM"])
            .filter(|n| *n != 0.)
            .unwrap_or(100.);
        let mut bucket = zero_bucket();
        bucket.as_object_mut().unwrap().remove("cacheWrite");
        CollectedData {
            sessions: vec![],
            daily_tokens: json!({}),
            model_tokens: json!({}),
            quota: json!({
            "available":true,"source":"provider-logs","estimated":true,"model":"Gemini 4 Argon (Low)","gcpProject":"GCP Workspace","gcpLocation":"global","userTier":"",
            "fiveHourPct":null,"sevenDayPct":0,"sevenDayPctExact":0.0,"officialWeekly":null,"officialFiveHour":null,"estimatedFiveHourPct":0,"estimatedSevenDayPct":0,
            "fiveHour":bucket,"rollingFiveHour":bucket,"sevenDay":bucket,"oneHour":bucket,"burnRatePerHour":0,"cacheHitPct":0,
            "pool":{"tokens":0,"limit":number(&config["agyPoolLimitM"]).filter(|n| *n!=0.).unwrap_or(330.)*1_000_000.,"startAt":start,"resetAt":end},
            "limit5hM":fh,"configuredLimit5hM":fh.round(),"limit7dM":sd.round(),"nextFiveHourResetAt":null,"nextWeeklyResetAt":end,
            "providerStatus":{"state":"unknown","source":"no-provider-data","exhausted":false,"lastSuccessAt":null,"officialApi":null},"updatedAt":now,"officialStale":false,"history":history}),
        }
    }
}
