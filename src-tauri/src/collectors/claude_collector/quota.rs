use super::*;
use chrono::Datelike;

fn reset_at(v: &Value) -> Option<i64> {
    if let Some(t) = v.as_f64() {
        return Some((if t < 1e12 { t * 1000. } else { t }) as i64);
    }
    let t = timestamp(v);
    (t != 0).then_some(t)
}
pub(super) fn meta(home: &Path, now: i64) -> Value {
    let mut out = json!({"nextWeeklyResetAt":null,"nextFiveHourResetAt":null,"activePromo":null,"modelWeeklyLimits":[]});
    let raw = read_json(&home.join(".claude.json")).unwrap_or(Value::Null);
    let util = &raw["cachedUsageUtilization"]["utilization"];
    for (src, dst) in [
        ("seven_day", "nextWeeklyResetAt"),
        ("five_hour", "nextFiveHourResetAt"),
    ] {
        if truthy(&util[src]["resets_at"]) {
            out[dst] = json!(reset_at(&util[src]["resets_at"]));
        }
    }
    if let Some(map) = util.as_object() {
        for (k, b) in map {
            if let (Some(model), Some(pct), Some(reset)) = (
                k.strip_prefix("seven_day_"),
                b["utilization"].as_f64(),
                reset_at(&b["resets_at"]),
            ) {
                if reset > now {
                    out["modelWeeklyLimits"].as_array_mut().unwrap().push(json!({"model":model.replace('_'," "),"usedPct":pct.max(0.),"resetsAt":reset}));
                }
            }
        }
    }
    for key in [
        "omelette_promotional",
        "amber_cistern_offer",
        "amber_cistern",
        "wattle_ember",
        "cedar_ember",
    ] {
        if truthy(&util[key]) {
            out["activePromo"] = json!(key);
            break;
        }
    }
    out
}
fn empty(meta: &Value) -> Value {
    json!({"available":false,"fiveHourPct":null,"sevenDayPct":null,"updatedAt":null,"nextWeeklyResetAt":meta["nextWeeklyResetAt"],"lastReset":null,"lastBonusReset":null,"resets":[],"history":[]})
}
fn numeric(v: &Value) -> Value {
    if v.is_number() {
        v.clone()
    } else {
        Value::Null
    }
}
fn desktop(app: &Path, meta: &Value, now: i64) -> Value {
    let path = app.join("plan-usage-history.json");
    let Some(raw) = read_json(&path) else {
        return empty(meta);
    };
    let entries = raw.as_array().or_else(|| {
        raw.as_object().and_then(|map| {
            map.values()
                .filter_map(Value::as_array)
                .find(|a| a.last().is_some_and(|v| truthy(&v["u"])))
        })
    });
    let Some(entries) = entries.filter(|a| !a.is_empty()) else {
        return empty(meta);
    };
    let mut resets = vec![];
    let mut prev_reset = 0;
    for pair in entries.windows(2) {
        let (Some(prev), Some(curr)) = (pair[0]["u"]["sd"].as_f64(), pair[1]["u"]["sd"].as_f64())
        else {
            continue;
        };
        if curr >= prev || !(prev - curr >= 6. || (prev >= 10. && curr <= 5.)) {
            continue;
        }
        let ts = n(&pair[1]["t"]) as i64;
        let friday = Local
            .timestamp_millis_opt(ts)
            .single()
            .is_some_and(|d| d.weekday().num_days_from_sunday() == 5);
        let bonus = (!friday && prev >= 40.)
            || (prev_reset > 0 && (ts - prev_reset) as f64 / (DAY as f64) < 5.8 && prev >= 40.);
        resets.push(json!({"id":format!("reset:{ts}"),"timestamp":ts,"fromPct":prev,"toPct":curr,"savedPct":prev-curr,"estimated":true,"isBonus":bonus,"label":if bonus{"🎁 Reseteo Gratis (Bonus)"}else{"🔄 Reseteo Semanal"}}));
        prev_reset = ts;
    }
    resets.reverse();
    let mut weekly = meta["nextWeeklyResetAt"].as_i64();
    let mut we = false;
    if weekly.is_some_and(|t| t <= now) {
        we = true;
        let t = weekly.unwrap();
        weekly = Some(t + ((now - t) / (7 * DAY) + 1) * 7 * DAY);
    } else if weekly.is_none() && !resets.is_empty() {
        we = true;
        let r = resets
            .iter()
            .find(|r| r["isBonus"] == false)
            .unwrap_or(&resets[0]);
        let mut t = n(&r["timestamp"]) as i64 + 7 * DAY;
        if t <= now {
            t += ((now - t) / (7 * DAY) + 1) * 7 * DAY;
        }
        weekly = Some(t);
    }
    let latest = entries.last().unwrap();
    let fh = numeric(&latest["u"]["fh"]);
    let sd = numeric(&latest["u"]["sd"]);
    let recent: Vec<_> = resets
        .into_iter()
        .filter(|r| {
            now - (n(&r["timestamp"]) as i64) < DAY && !sd.is_null() && n(&sd) < n(&r["fromPct"])
        })
        .collect();
    let bonus = recent
        .iter()
        .find(|r| {
            r["isBonus"] == true
                && now - (n(&r["timestamp"]) as i64) < 12 * 60 * MINUTE
                && !sd.is_null()
                && n(&sd) < 50.
        })
        .cloned();
    let mut five = meta["nextFiveHourResetAt"].as_i64();
    let mut fe = false;
    if five.is_none_or(|t| t <= now) {
        if n(&fh) > 0. {
            fe = true;
            let mut start = n(&pick(&[&latest["t"], &json!(now)])) as i64;
            for i in (0..entries.len()).rev() {
                let item = &entries[i];
                let ts = n(&item["t"]) as i64;
                let val = numeric(&item["u"]["fh"]);
                if ts < now - 5 * 60 * MINUTE || val.as_f64() == Some(0.) {
                    break;
                }
                start = ts;
                if i > 0 {
                    let prev = &entries[i - 1]["u"]["fh"];
                    if n(prev) == 0. || n(&val) < n(prev) {
                        break;
                    }
                }
            }
            let t = start + 5 * 60 * MINUTE;
            five = Some(if t <= now {
                n(&pick(&[&latest["t"], &json!(now)])) as i64 + 5 * 60 * MINUTE
            } else {
                t
            });
        } else {
            five = None;
        }
    }
    let history: Vec<_> = entries
        .iter()
        .skip(entries.len().saturating_sub(48))
        .map(|item| {
            let mut v = json!({"fh":numeric(&item["u"]["fh"]),"sd":numeric(&item["u"]["sd"])});
            if let Some(t) = item.get("t") {
                v["t"] = t.clone();
            }
            v
        })
        .collect();
    let updated = n(&pick(&[
        &latest["t"],
        &json!(fs::metadata(path).map(|s| mtime(&s)).unwrap_or(0)),
    ])) as i64;
    let stale = now - updated > STALE;
    json!({"available":true,"stale":stale,"fiveHourPct":if stale{Value::Null}else{fh.clone()},"sevenDayPct":if stale{Value::Null}else{sd.clone()},"lastKnownFiveHourPct":fh,"lastKnownSevenDayPct":sd,"updatedAt":updated,"nextWeeklyResetAt":weekly,"nextFiveHourResetAt":if stale{None}else{five},"estimated":we||(!stale&&fe),"nextWeeklyResetEstimated":we,"nextFiveHourResetEstimated":!stale&&fe,"activePromo":meta["activePromo"],"lastReset":if stale{None}else{recent.first().cloned()},"lastBonusReset":if stale{None}else{bonus},"resets":if stale{vec![]}else{recent.into_iter().take(6).collect::<Vec<_>>()},"history":history})
}
pub(super) fn read(home: &Path, app: &Path, data: &Path, now: i64) -> Value {
    let mut out = desktop(app, &meta(home, now), now);
    let path = data.join("claude-rate-limits.json");
    let Some(raw) = read_json(&path) else {
        return out;
    };
    let seen = n(&pick(&[
        &json!(n(&raw["lastSeenAt"])),
        &json!(fs::metadata(path).map(|s| mtime(&s)).unwrap_or(0)),
    ])) as i64;
    if now - seen > STALE
        || (truthy(&out["available"])
            && !truthy(&out["stale"])
            && n(&out["updatedAt"]) >= seen as f64)
    {
        return out;
    }
    out["available"] = json!(true);
    out["source"] = json!("claude-code-statusline");
    for k in [
        "estimated",
        "nextFiveHourResetEstimated",
        "nextWeeklyResetEstimated",
        "stale",
    ] {
        out[k] = json!(false);
    }
    for (src, pct, last, reset) in [
        (
            "fiveHour",
            "fiveHourPct",
            "lastKnownFiveHourPct",
            "nextFiveHourResetAt",
        ),
        (
            "sevenDay",
            "sevenDayPct",
            "lastKnownSevenDayPct",
            "nextWeeklyResetAt",
        ),
    ] {
        let w = &raw[src];
        let expired = truthy(&w["resetsAt"]) && n(&w["resetsAt"]) <= now as f64;
        let val = if !w["pct"].is_number() {
            Value::Null
        } else if expired {
            json!(0)
        } else {
            w["pct"].clone()
        };
        out[pct] = val.clone();
        out[last] = val;
        out[reset] = if n(&w["resetsAt"]) > now as f64 {
            w["resetsAt"].clone()
        } else {
            Value::Null
        };
    }
    out["updatedAt"] = json!(seen);
    out
}
