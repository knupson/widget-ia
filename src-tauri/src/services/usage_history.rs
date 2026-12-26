use crate::config::truthy;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub const MINUTE_MS: i64 = 60 * 1000;
pub const HOUR_MS: i64 = 60 * MINUTE_MS;
pub const DAY_MS: i64 = 24 * HOUR_MS;

pub const MIN_SAMPLE_INTERVAL_MS: i64 = 5 * MINUTE_MS;
pub const RETENTION_MS: i64 = 30 * DAY_MS;

#[derive(Clone, Copy)]
pub struct SeriesMeta {
    pub key: &'static str,
    pub label: &'static str,
    pub short_label: &'static str,
    pub provider: &'static str,
    pub window: &'static str,
}

pub const SERIES_META: [SeriesMeta; 4] = [
    SeriesMeta {
        key: "claude_5h",
        label: "Claude · 5h",
        short_label: "CL 5h",
        provider: "claude",
        window: "5h",
    },
    SeriesMeta {
        key: "claude_7d",
        label: "Claude · 7d",
        short_label: "CL 7d",
        provider: "claude",
        window: "7d",
    },
    SeriesMeta {
        key: "codex_5h",
        label: "Codex · 5h",
        short_label: "CX 5h",
        provider: "codex",
        window: "5h",
    },
    SeriesMeta {
        key: "codex_7d",
        label: "Codex · 7d",
        short_label: "CX 7d",
        provider: "codex",
        window: "7d",
    },
];

fn js_round(val: f64) -> f64 {
    (val + 0.5).floor()
}

fn js_num(val: f64) -> Value {
    if val.is_finite() && val.fract() == 0.0 && val >= i64::MIN as f64 && val <= i64::MAX as f64 {
        json!(val as i64)
    } else {
        json!(val)
    }
}

pub fn clamp_pct(val: f64) -> f64 {
    let clamped = val.clamp(0.0, 100.0);
    js_round(clamped * 10.0) / 10.0
}

fn valid_reset_ts(val: &Value) -> Option<i64> {
    let num = super::runtime::js_number(val)?;
    if num.is_finite() && num > 0.0 {
        Some(js_round(num) as i64)
    } else {
        None
    }
}

fn finite_number_prop(obj: &Value, key: &str) -> Option<f64> {
    obj.get(key)?.as_f64().filter(|n| n.is_finite())
}

/// Extrae únicamente valores oficiales y vigentes (no vencidos/stale) de Claude y Codex.
/// Nunca convierte valores desconocidos (null/undefined/NaN/stale) en 0.
pub fn extract_official_quota_values(claude_quota: &Value, codex_quota: &Value) -> Vec<Value> {
    let mut values = Vec::new();

    if claude_quota.is_object()
        && truthy(&claude_quota["available"])
        && !truthy(&claude_quota["stale"])
    {
        if let Some(fh) = finite_number_prop(claude_quota, "fiveHourPct") {
            let mut entry = json!({
                "k": "claude_5h",
                "p": js_num(clamp_pct(fh)),
            });
            if let Some(r) = valid_reset_ts(&claude_quota["nextFiveHourResetAt"]) {
                entry["r"] = json!(r);
            }
            values.push(entry);
        }
        if let Some(sd) = finite_number_prop(claude_quota, "sevenDayPct") {
            let mut entry = json!({
                "k": "claude_7d",
                "p": js_num(clamp_pct(sd)),
            });
            if let Some(r) = valid_reset_ts(&claude_quota["nextWeeklyResetAt"]) {
                entry["r"] = json!(r);
            }
            values.push(entry);
        }
    }

    if codex_quota.is_object()
        && truthy(&codex_quota["available"])
        && !truthy(&codex_quota["stale"])
    {
        if let Some(fh) = finite_number_prop(codex_quota, "fiveHourPct") {
            let mut entry = json!({
                "k": "codex_5h",
                "p": js_num(clamp_pct(fh)),
            });
            if let Some(r) = valid_reset_ts(&codex_quota["nextFiveHourResetAt"]) {
                entry["r"] = json!(r);
            }
            values.push(entry);
        }
        if let Some(sd) = finite_number_prop(codex_quota, "sevenDayPct") {
            let mut entry = json!({
                "k": "codex_7d",
                "p": js_num(clamp_pct(sd)),
            });
            if let Some(r) = valid_reset_ts(&codex_quota["nextWeeklyResetAt"]) {
                entry["r"] = json!(r);
            }
            values.push(entry);
        }
    }

    values
}

/// Detecta si una ventana de cuota se reseteó entre la muestra previa y la actual.
pub fn window_reset_between(prev_item: &Value, next_item: &Value, sample_ts: i64) -> bool {
    window_reset_between_number(prev_item, next_item, sample_ts as f64)
}
fn window_reset_between_number(prev_item: &Value, next_item: &Value, sample_ts: f64) -> bool {
    if !prev_item.is_object() || !next_item.is_object() {
        return false;
    }
    if let (Some(prev_r), Some(next_r)) = (
        finite_number_prop(prev_item, "r"),
        finite_number_prop(next_item, "r"),
    ) {
        if next_r > prev_r + (MINUTE_MS as f64) && prev_r <= sample_ts {
            return true;
        }
    }
    if let (Some(prev_p), Some(next_p)) = (
        finite_number_prop(prev_item, "p"),
        finite_number_prop(next_item, "p"),
    ) {
        if prev_p - next_p >= 15.0 {
            return true;
        }
    }
    false
}

fn has_any_window_reset(last_sample: &Value, next_values: &[Value], sample_ts: i64) -> bool {
    let Some(last_v) = last_sample.get("v").and_then(Value::as_array) else {
        return false;
    };
    for after in next_values {
        let Some(after_k) = after.get("k").and_then(Value::as_str) else {
            continue;
        };
        if let Some(before) = last_v
            .iter()
            .find(|item| item.get("k").and_then(Value::as_str) == Some(after_k))
        {
            if window_reset_between(before, after, sample_ts) {
                return true;
            }
        }
    }
    false
}

/// Filtra y limpia muestras fuera de la ventana de retención (30 días por defecto).
pub fn prune_samples(samples: &[Value], now: i64, retention_ms: i64) -> Vec<Value> {
    let cutoff = now - retention_ms;
    let mut valid = Vec::new();
    for s in samples {
        let Some(t_f64) = finite_number_prop(s, "t") else {
            continue;
        };
        let t_rounded = js_round(t_f64) as i64;
        if t_f64 < cutoff as f64 {
            continue;
        }
        let Some(v_arr) = s.get("v").and_then(Value::as_array) else {
            continue;
        };
        let mut clean_v = Vec::new();
        for item in v_arr {
            let Some(k) = item.get("k").and_then(Value::as_str) else {
                continue;
            };
            let Some(p) = finite_number_prop(item, "p") else {
                continue;
            };
            let mut entry = json!({
                "k": k,
                "p": js_num(clamp_pct(p)),
            });
            if let Some(r) = finite_number_prop(item, "r").filter(|&r| r > 0.0) {
                entry["r"] = json!(js_round(r) as i64);
            }
            clean_v.push(entry);
        }
        if !clean_v.is_empty() {
            valid.push(json!({
                "t": t_rounded,
                "v": clean_v,
            }));
        }
    }
    valid.sort_by_key(|a| a["t"].as_i64().unwrap_or(0));
    valid
}

/// Agrega una muestra al arreglo existente respetando el intervalo mínimo (~5 min)
/// salvo que haya ocurrido un reseteo de ventana o aparezcan métricas nuevas en la muestra reciente.
pub fn append_sample(
    samples: &[Value],
    claude_quota: &Value,
    codex_quota: &Value,
    now: i64,
    min_interval_ms: i64,
    retention_ms: i64,
) -> (Vec<Value>, bool) {
    let mut list = prune_samples(samples, now, retention_ms);
    let values = extract_official_quota_values(claude_quota, codex_quota);
    if values.is_empty() {
        let changed = list.len() != samples.len();
        return (list, changed);
    }

    if let Some(last) = list.last_mut() {
        let last_t = last["t"].as_i64().unwrap_or(0);
        let reset_occurred = has_any_window_reset(last, &values, now);
        if !reset_occurred && now - last_t < min_interval_ms {
            let mut merged_new_key = false;
            if let Some(last_v) = last.get_mut("v").and_then(Value::as_array_mut) {
                for item in values {
                    let item_k = item["k"].as_str().unwrap_or("");
                    if !last_v
                        .iter()
                        .any(|existing| existing["k"].as_str() == Some(item_k))
                    {
                        last_v.push(item);
                        merged_new_key = true;
                    }
                }
            }
            let changed = merged_new_key || list.len() != samples.len();
            return (list, changed);
        }
    }

    list.push(json!({
        "t": now,
        "v": values,
    }));
    (list, true)
}

/// Calcula el límite de corte por hueco sin datos: 3 veces la mediana del paso, mínimo 20 minutos.
pub fn gap_limit_ms(samples: &[Value]) -> f64 {
    if samples.len() < 2 {
        return (20 * MINUTE_MS) as f64;
    }
    let mut steps = Vec::new();
    for pair in samples.windows(2) {
        let t0 = pair[0]["t"].as_f64().unwrap_or(f64::NAN);
        let t1 = pair[1]["t"].as_f64().unwrap_or(f64::NAN);
        let d = t1 - t0;
        if d > 0.0 {
            steps.push(d);
        }
    }
    if steps.is_empty() {
        return (20 * MINUTE_MS) as f64;
    }
    steps.sort_by(f64::total_cmp);
    let median = steps[steps.len() / 2];
    ((20 * MINUTE_MS) as f64).max(median * 3.0)
}

/// Corta una serie de puntos en tramos continuos (runs) cuando hay un hueco temporal o un reseteo de cuota.
pub fn split_into_runs(points: &[Value], max_gap_ms: f64) -> Vec<Vec<Value>> {
    if points.is_empty() {
        return Vec::new();
    }
    let mut out = vec![vec![points[0].clone()]];
    for i in 1..points.len() {
        let prev = &points[i - 1];
        let curr = &points[i];
        let prev_t = prev["t"].as_f64().unwrap_or(f64::NAN);
        let curr_t = curr["t"].as_f64().unwrap_or(f64::NAN);
        let gap = curr_t - prev_t > max_gap_ms;
        let reset = window_reset_between_number(prev, curr, curr_t);
        if gap || reset {
            out.push(vec![curr.clone()]);
        } else if let Some(last_run) = out.last_mut() {
            last_run.push(curr.clone());
        }
    }
    out
}

/// Construye las series listas para graficar a partir de las muestras en un rango.
pub fn build_chart_series(samples: &[Value]) -> Vec<Value> {
    let max_gap = gap_limit_ms(samples);
    let mut series = Vec::new();

    for meta in SERIES_META {
        let mut points = Vec::new();
        for (i, s) in samples.iter().enumerate() {
            let Some(v_arr) = s.get("v").and_then(Value::as_array) else {
                continue;
            };
            if let Some(found) = v_arr
                .iter()
                .find(|item| item.get("k").and_then(Value::as_str) == Some(meta.key))
            {
                if let Some(p) = finite_number_prop(found, "p") {
                    let mut pt = json!({
                        "i": i,
                        "t": s["t"],
                        "p": js_num(p),
                    });
                    if let Some(r) = finite_number_prop(found, "r") {
                        pt["r"] = js_num(r);
                    }
                    points.push(pt);
                }
            }
        }
        if !points.is_empty() {
            let runs = split_into_runs(&points, max_gap);
            series.push(json!({
                "key": meta.key,
                "label": meta.label,
                "shortLabel": meta.short_label,
                "provider": meta.provider,
                "window": meta.window,
                "points": points,
                "runs": runs,
            }));
        }
    }

    series
}

/// Filtra las muestras según el rango solicitado ('1h' | '24h' | '7d' | '30d').
pub fn query_range(samples: &[Value], range: &str, now: i64) -> Value {
    let (valid_range, span_ms) = match range {
        "1h" => ("1h", HOUR_MS),
        "7d" => ("7d", 7 * DAY_MS),
        "30d" => ("30d", 30 * DAY_MS),
        _ => ("24h", 24 * HOUR_MS),
    };
    let from = now - span_ms;
    let filtered: Vec<Value> = samples
        .iter()
        .filter(|s| {
            finite_number_prop(s, "t")
                .map(|t| t >= from as f64 && t <= (now + MINUTE_MS) as f64)
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    let series = build_chart_series(&filtered);
    json!({
        "range": valid_range,
        "from": from,
        "to": now,
        "sampleIntervalMin": MIN_SAMPLE_INTERVAL_MS / MINUTE_MS,
        "samples": filtered,
        "series": series,
    })
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub struct UsageHistory {
    file_path: PathBuf,
    min_interval_ms: i64,
    retention_ms: i64,
    samples: Mutex<Option<Vec<Value>>>,
}

impl Default for UsageHistory {
    fn default() -> Self {
        Self::at(crate::paths::data_dir().join("usage-history.json"))
    }
}

impl UsageHistory {
    pub fn at(file_path: PathBuf) -> Self {
        Self::with_options(file_path, MIN_SAMPLE_INTERVAL_MS, RETENTION_MS)
    }

    pub fn with_options(file_path: PathBuf, min_interval_ms: i64, retention_ms: i64) -> Self {
        Self {
            file_path,
            min_interval_ms,
            retention_ms,
            samples: Mutex::new(None),
        }
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    fn ensure_loaded_locked<'a>(
        &self,
        guard: &'a mut Option<Vec<Value>>,
        now: i64,
    ) -> &'a mut Vec<Value> {
        if guard.is_none() {
            let loaded = if self.file_path.exists() {
                fs::read_to_string(&self.file_path)
                    .ok()
                    .and_then(|raw| crate::js::from_str::<Value>(&raw).ok())
                    .map(|val| {
                        if let Some(arr) = val.as_array() {
                            prune_samples(arr, now, self.retention_ms)
                        } else if let Some(arr) = val.get("samples").and_then(Value::as_array) {
                            prune_samples(arr, now, self.retention_ms)
                        } else {
                            Vec::new()
                        }
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            *guard = Some(loaded);
        }
        guard.as_mut().unwrap()
    }

    fn save_to_disk(&self, samples: &[Value]) {
        if let Some(dir) = self.file_path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .file_path
            .with_extension(format!("json.{}.{}.tmp", std::process::id(), seq));
        let payload = json!({
            "version": 1,
            "samples": samples,
        });
        if let Ok(serialized) = serde_json::to_string_pretty(&payload) {
            if fs::write(&tmp, serialized).is_ok() {
                if fs::rename(&tmp, &self.file_path).is_err() {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }
    }

    pub fn record(&self, claude_quota: &Value, codex_quota: &Value, now: i64) -> Vec<Value> {
        let mut guard = self.samples.lock();
        let current = self.ensure_loaded_locked(&mut guard, now);
        let (next_samples, changed) = append_sample(
            current,
            claude_quota,
            codex_quota,
            now,
            self.min_interval_ms,
            self.retention_ms,
        );
        *current = next_samples.clone();
        if changed {
            self.save_to_disk(&next_samples);
        }
        next_samples
    }

    pub fn history(&self, range: &str, now: i64) -> Value {
        let mut guard = self.samples.lock();
        let current = self.ensure_loaded_locked(&mut guard, now);
        query_range(current, range, now)
    }

    pub fn get_samples(&self, now: i64) -> Vec<Value> {
        let mut guard = self.samples.lock();
        self.ensure_loaded_locked(&mut guard, now).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task8_history_reference_from_original_js() {
        let f: Value = serde_json::from_str(include_str!("parity_reference.json")).unwrap();
        for case in f["histories"].as_array().unwrap() {
            assert_eq!(
                json!(extract_official_quota_values(&case["quota"], &Value::Null)),
                case["values"]
            );
        }
        for case in f["ranges"].as_array().unwrap() {
            let mut actual = query_range(
                case["samples"].as_array().unwrap(),
                case["range"].as_str().unwrap(),
                case["now"].as_i64().unwrap(),
            );
            let mut expected = case["result"].clone();
            crate::js::normalize(&mut actual);
            crate::js::normalize(&mut expected);
            assert_eq!(actual, expected);
        }
        let samples = vec![json!({"t":-0.5,"v":[{"k":"claude_5h","p":20}]})];
        assert!(prune_samples(&samples, 0, 0).is_empty());
        let points = vec![json!({"t":1000000.0,"p":20}), json!({"t":2400000.5,"p":21})];
        assert_eq!(gap_limit_ms(&points), 4200001.5);
        assert_eq!(split_into_runs(&points, 1200000.0).len(), 2);
    }

    #[test]
    fn extract_official_quota_values_only_takes_valid_non_stale_values() {
        assert_eq!(
            extract_official_quota_values(&json!({}), &json!({})),
            Vec::<Value>::new()
        );
        assert_eq!(
            extract_official_quota_values(
                &json!({ "available": true, "stale": true, "fiveHourPct": 45, "sevenDayPct": 80 }),
                &json!({ "available": false, "fiveHourPct": 10, "sevenDayPct": 20 })
            ),
            Vec::<Value>::new()
        );

        let vals = extract_official_quota_values(
            &json!({
                "available": true,
                "stale": false,
                "fiveHourPct": 34.56,
                "sevenDayPct": null,
                "nextFiveHourResetAt": 1760000000000i64
            }),
            &json!({
                "available": true,
                "stale": false,
                "fiveHourPct": null,
                "sevenDayPct": 12.3,
                "nextWeeklyResetAt": 1760500000000i64
            }),
        );

        assert_eq!(
            vals,
            vec![
                json!({ "k": "claude_5h", "p": 34.6, "r": 1760000000000i64 }),
                json!({ "k": "codex_7d", "p": 12.3, "r": 1760500000000i64 }),
            ]
        );
    }

    #[test]
    fn append_sample_respects_5_min_interval_unless_reset_or_new_key() {
        let t0 = 1_760_000_000_000i64;
        let claude_quota = json!({
            "available": true,
            "stale": false,
            "fiveHourPct": 20,
            "sevenDayPct": 40,
            "nextFiveHourResetAt": t0 + 2 * HOUR_MS
        });

        let (samples, changed) = append_sample(
            &[],
            &claude_quota,
            &Value::Null,
            t0,
            MIN_SAMPLE_INTERVAL_MS,
            RETENTION_MS,
        );
        assert_eq!(samples.len(), 1);
        assert!(changed);

        // 2 minutos después sin reseteo ni claves nuevas -> no agrega muestra
        let mut q2 = claude_quota.clone();
        q2["fiveHourPct"] = json!(22);
        let (samples, changed) = append_sample(
            &samples,
            &q2,
            &Value::Null,
            t0 + 2 * MINUTE_MS,
            MIN_SAMPLE_INTERVAL_MS,
            RETENTION_MS,
        );
        assert_eq!(samples.len(), 1);
        assert!(!changed);

        // 3 minutos después aparece Codex por primera vez -> fusiona la clave en la muestra vigente
        let (samples, changed) = append_sample(
            &samples,
            &claude_quota,
            &json!({ "available": true, "stale": false, "fiveHourPct": 15, "sevenDayPct": 5 }),
            t0 + 3 * MINUTE_MS,
            MIN_SAMPLE_INTERVAL_MS,
            RETENTION_MS,
        );
        assert_eq!(samples.len(), 1);
        assert!(changed);
        assert_eq!(samples[0]["v"].as_array().unwrap().len(), 4);

        // 5 minutos después -> agrega segunda muestra
        let mut q3 = claude_quota.clone();
        q3["fiveHourPct"] = json!(28);
        let (samples, changed) = append_sample(
            &samples,
            &q3,
            &Value::Null,
            t0 + 5 * MINUTE_MS,
            MIN_SAMPLE_INTERVAL_MS,
            RETENTION_MS,
        );
        assert_eq!(samples.len(), 2);
        assert!(changed);

        // 1 minuto después ocurre un reseteo de ventana
        let reset_time = t0 + 2 * HOUR_MS + MINUTE_MS;
        let (samples, changed) = append_sample(
            &samples,
            &json!({
                "available": true,
                "stale": false,
                "fiveHourPct": 2,
                "sevenDayPct": 42,
                "nextFiveHourResetAt": reset_time + 5 * HOUR_MS
            }),
            &Value::Null,
            t0 + 5 * MINUTE_MS + 60 * 1000,
            MIN_SAMPLE_INTERVAL_MS,
            RETENTION_MS,
        );
        assert_eq!(samples.len(), 3);
        assert!(changed);
    }

    #[test]
    fn prune_samples_discards_samples_older_than_30_days() {
        let now = 1_760_000_000_000i64;
        let old_sample = json!({ "t": now - 31 * DAY_MS, "v": [{ "k": "claude_5h", "p": 50 }] });
        let recent_sample = json!({ "t": now - 5 * DAY_MS, "v": [{ "k": "claude_5h", "p": 65 }] });

        let pruned = prune_samples(&[old_sample, recent_sample.clone()], now, RETENTION_MS);
        assert_eq!(pruned.len(), 1);
        assert_eq!(pruned[0]["t"], recent_sample["t"]);
    }

    #[test]
    fn gap_limit_ms_and_split_into_runs_cut_lines_on_gaps_or_resets() {
        let step = 5 * MINUTE_MS;
        let samples: Vec<Value> = (0..6).map(|i| json!({ "t": i * step })).collect();
        assert_eq!(gap_limit_ms(&samples), (20 * MINUTE_MS) as f64);

        let pts = vec![
            json!({ "t": 0, "p": 10 }),
            json!({ "t": 5 * MINUTE_MS, "p": 20 }),
            json!({ "t": 60 * MINUTE_MS, "p": 30 }),
            json!({ "t": 65 * MINUTE_MS, "p": 5 }), // caída de 25 pts -> reseteo
        ];
        let runs = split_into_runs(&pts, (20 * MINUTE_MS) as f64);
        let mapped: Vec<Vec<i64>> = runs
            .into_iter()
            .map(|r| r.into_iter().map(|x| x["p"].as_i64().unwrap()).collect())
            .collect();
        assert_eq!(mapped, vec![vec![10, 20], vec![30], vec![5]]);
    }

    #[test]
    fn store_persists_to_disk_and_filters_by_range() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let file_path = tmp_dir.path().join("usage-history.json");
        let store = UsageHistory::at(file_path.clone());
        let now = 1_760_000_000_000i64;

        store.record(
            &json!({ "available": true, "stale": false, "fiveHourPct": 12, "sevenDayPct": 34 }),
            &Value::Null,
            now - 2 * HOUR_MS,
        );
        store.record(
            &json!({ "available": true, "stale": false, "fiveHourPct": 25, "sevenDayPct": 36 }),
            &Value::Null,
            now - 30 * MINUTE_MS,
        );

        assert!(file_path.exists());

        // Recargar desde otra instancia para verificar persistencia
        let store2 = UsageHistory::at(file_path);
        let hist_1h = store2.history("1h", now);
        assert_eq!(hist_1h["samples"].as_array().unwrap().len(), 1);
        assert_eq!(hist_1h["series"][0]["points"][0]["p"], 25);

        let hist_24h = store2.history("24h", now);
        assert_eq!(hist_24h["samples"].as_array().unwrap().len(), 2);
        assert_eq!(hist_24h["series"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn store_handles_corrupt_or_raw_array_files_and_reset_by_timestamp() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let file_path = tmp_dir.path().join("usage-history.json");
        let now = 1_760_000_000_000i64;

        // Formato legacy: arreglo directo en disco
        fs::write(
            &file_path,
            serde_json::to_string(&json!([
                { "t": now - 10 * MINUTE_MS, "v": [{ "k": "claude_5h", "p": 8, "r": now - 9 * MINUTE_MS }] }
            ]))
            .unwrap(),
        )
        .unwrap();

        let store = UsageHistory::at(file_path.clone());
        assert_eq!(store.get_samples(now).len(), 1);

        // Reseteo detectado por avance de `r` tras vencer aunque el % haya caído menos de 15 puntos (8 -> 1)
        store.record(
            &json!({
                "available": true,
                "stale": false,
                "fiveHourPct": 1,
                "nextFiveHourResetAt": now + 5 * HOUR_MS
            }),
            &Value::Null,
            now - 9 * MINUTE_MS,
        );
        assert_eq!(store.get_samples(now).len(), 2);

        // Archivo corrupto no rompe la carga
        let bad_path = tmp_dir.path().join("bad-history.json");
        fs::write(&bad_path, "{broken json").unwrap();
        let bad_store = UsageHistory::at(bad_path);
        assert!(bad_store.get_samples(now).is_empty());
    }
}
