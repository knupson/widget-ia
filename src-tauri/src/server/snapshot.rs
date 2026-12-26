use super::Core;
use crate::{
    collectors::CollectedData,
    config::{number, text, truthy},
};
use chrono::{Duration, Local};
use serde_json::{json, Value};
use std::cmp::Ordering;

pub fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
pub fn zero_bucket() -> Value {
    json!({"input":0,"cacheRead":0,"cacheWrite":0,"output":0,"total":0,"effective":0,"turns":0})
}
fn add(target: &mut Value, src: &Value) {
    for k in [
        "input",
        "cacheRead",
        "cacheWrite",
        "output",
        "total",
        "effective",
        "turns",
    ] {
        target[k] = json!(number(&target[k]).unwrap_or(0.) + number(&src[k]).unwrap_or(0.));
    }
}
pub fn fallback(v: &Value, default: Value) -> Value {
    if truthy(v) {
        v.clone()
    } else {
        default
    }
}
fn rounded(v: &Value) -> Value {
    if v.is_null() {
        Value::Null
    } else {
        number(v)
            .map(|n| json!((n + 0.5).floor()))
            .unwrap_or(Value::Null)
    }
}
fn js_round(n: f64) -> f64 {
    (n + 0.5).floor()
}
fn fixed1(n: f64) -> f64 {
    (n * 10.).round() / 10.
}
pub fn weekly_pace(pct: &Value, reset: &Value, now: i64) -> Value {
    let pct = if pct.is_null() { None } else { number(pct) };
    let reset = number(reset).filter(|r| *r > now as f64);
    let mut v = json!({"pct":pct,"resetAt":reset,"daysLeft":null,"budgetNowPct":null,"perDayPct":null,"overPct":null});
    if let (Some(p), Some(r)) = (pct, reset) {
        let days = (r - now as f64) / 86_400_000.;
        let elapsed = (1. - (r - now as f64) / 604_800_000.).clamp(0., 1.);
        let budget = js_round(elapsed * 100.);
        v["daysLeft"] = json!(fixed1(days));
        v["budgetNowPct"] = json!(budget);
        v["perDayPct"] = json!(fixed1((100. - p).max(0.) / days.max(1. / 24.)));
        v["overPct"] = json!(js_round(p - budget));
    }
    v
}
pub fn claude_guard(q: &Value, now: i64) -> Value {
    let pct = if q["sevenDayPct"].is_null() || truthy(&q["stale"]) {
        None
    } else {
        number(&q["sevenDayPct"])
    };
    let reset = number(&q["nextWeeklyResetAt"]).filter(|r| *r > now as f64);
    let mut v = json!({"level":"unknown","pct":pct,"budgetPct":null,"daysLeft":null});
    if let (Some(p), Some(r)) = (pct, reset) {
        let days = (r - now as f64) / 86_400_000.;
        let elapsed = (1. - (r - now as f64) / 604_800_000.).clamp(0., 1.);
        let budget = if days > 2. {
            js_round((elapsed / (5. / 7.) * 80.).min(80.))
        } else {
            100.
        };
        let level = if days > 2. && p >= 80. {
            "block"
        } else if days > 2. && (p >= 70. || p > budget) {
            "warn"
        } else {
            "ok"
        };
        v["level"] = json!(level);
        v["budgetPct"] = json!(budget);
        v["daysLeft"] = json!(fixed1(days));
    }
    v
}

fn analytics(
    agy: &CollectedData,
    claude: &CollectedData,
    codex: &CollectedData,
    sessions: &[Value],
    now: i64,
) -> Value {
    let date = chrono::DateTime::from_timestamp_millis(now)
        .unwrap()
        .with_timezone(&Local)
        .date_naive();
    let mut timeline = vec![];
    let mut weekly = json!({"codex":zero_bucket(),"agy":zero_bucket(),"claude":zero_bucket(),"combined":zero_bucket()});
    for i in (0..7).rev() {
        let day = (date - Duration::days(i)).format("%Y-%m-%d").to_string();
        let mut entry = json!({"date":day,"label":&day[5..]});
        for (p, data) in [("agy", agy), ("claude", claude), ("codex", codex)] {
            let bucket = data
                .daily_tokens
                .get(&day)
                .cloned()
                .unwrap_or_else(zero_bucket);
            add(&mut weekly[p], &bucket);
            add(&mut weekly["combined"], &bucket);
            entry[p] = bucket;
        }
        entry["totalTokens"] = json!(["agy", "claude", "codex"]
            .iter()
            .map(|p| number(&entry[*p]["total"]).unwrap_or(0.))
            .sum::<f64>());
        entry["effectiveTokens"] = json!(["agy", "claude", "codex"]
            .iter()
            .map(|p| number(&entry[*p]["effective"]).unwrap_or(0.))
            .sum::<f64>());
        timeline.push(entry);
    }
    let last = timeline.last().unwrap();
    let mut today = json!({"codex":last["codex"],"agy":last["agy"],"claude":last["claude"],"combined":zero_bucket()});
    for p in ["agy", "claude", "codex"] {
        add(&mut today["combined"], &last[p]);
    }
    let mut projects: Vec<Value> = vec![];
    for s in sessions {
        let idx=projects.iter().position(|p|p["projectName"]==s["projectName"] && p["provider"]==s["provider"]).unwrap_or_else(|| {
            projects.push(json!({"projectName":s["projectName"],"provider":s["provider"],"totalTokens":0,"effectiveTokens":0,"sessionsCount":0})); projects.len()-1
        });
        let p = &mut projects[idx];
        p["totalTokens"] = json!(
            number(&p["totalTokens"]).unwrap_or(0.) + number(&s["tokens"]["total"]).unwrap_or(0.)
        );
        p["effectiveTokens"] = json!(
            number(&p["effectiveTokens"]).unwrap_or(0.)
                + number(&s["tokens"]["effective"]).unwrap_or(0.)
        );
        p["sessionsCount"] = json!(p["sessionsCount"].as_u64().unwrap() + 1);
    }
    projects.retain(|p| number(&p["totalTokens"]).unwrap_or(0.) > 0.);
    projects.sort_by(|a, b| {
        number(&b["totalTokens"])
            .partial_cmp(&number(&a["totalTokens"]))
            .unwrap_or(Ordering::Equal)
    });
    projects.truncate(8);
    json!({"todayKey":date.format("%Y-%m-%d").to_string(),"timeline":timeline,"today":today,"weekly":weekly,"topProjects":projects,"claudeModels":fallback(&claude.model_tokens,json!({}))})
}

pub fn sanitize(snap: &Value, local: bool) -> Value {
    let mut v = snap.clone();
    if let Some(cfg) = v["config"].as_object_mut() {
        cfg.remove("remoteAuthToken");
    }
    if let Some(hosts) = v["config"]["sshHosts"].as_array_mut() {
        for h in hosts {
            if let Some(obj) = h.as_object_mut() {
                let kp = obj.remove("keyPath").unwrap_or(Value::Null);
                let name = if truthy(&kp) {
                    text(&kp)
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or("")
                        .to_owned()
                } else {
                    String::new()
                };
                obj.insert("hasKeyPath".into(), json!(truthy(&kp)));
                obj.insert("keyName".into(), json!(name));
            }
        }
    }
    if !local {
        if let Some(ma) = v["mobileAccess"].as_object_mut() {
            for val in ma.values_mut() {
                if let Some(s) = val.as_str() {
                    *val = json!(strip_token(s));
                }
            }
        }
    }
    v
}
pub fn strip_token(s: &str) -> String {
    let re = regex::Regex::new(r"\?token=[^&]*&?").unwrap();
    let s = re.replace(s, "?");
    let re = regex::Regex::new(r"&token=[^&]*").unwrap();
    re.replace(&s, "").trim_end_matches('?').to_owned()
}
pub fn signature(s: &Value) -> String {
    let sessions = s["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            let mut v = json!({});
            for k in [
                "id",
                "state",
                "isOpen",
                "hasUnreadAlert",
                "updatedAt",
                "turns",
                "lastMessage",
                "currentAction",
            ] {
                if let Some(x) = s.get(k) {
                    v[k] = x.clone();
                }
            }
            if let Some(x) = s["tokens"].get("total") {
                v["totalTok"] = x.clone();
            }
            v
        })
        .collect::<Vec<_>>();
    // `running.updatedAt` cambia en cada conteo de procesos (10 s) y la UI no lo muestra:
    // si entrara en la firma, el widget se redibujaría entero cada 10 s sin cambios visibles.
    let mut running = s["running"].clone();
    if let Some(r) = running.as_object_mut() {
        r.remove("updatedAt");
    }
    json!({"summary":s["summary"],"running":running,"sessions":sessions,"planFh":s["planQuota"]["fiveHourPct"],"planSd":s["planQuota"]["sevenDayPct"],"planResetId":s["planQuota"]["lastReset"]["id"],"agyFh":s["agyQuota"]["fiveHourPct"],"agySd":s["agyQuota"]["sevenDayPct"],"agyBurn":s["agyQuota"]["burnRatePerHour"],"agyStatus":s["agyQuota"]["providerStatus"],"codexQuota":s["codexQuota"],"hooksStatus":s["hooksStatus"],"ntfyConnected":s["remoteSetup"]["ntfyConnected"],"tunnelStatus":s["mobileAccess"]["tunnel"],"config":s["config"],"recentAlertsLen":s["recentAlerts"].as_array().unwrap().len(),"lastAlertId":s["recentAlerts"][0]["id"]}).to_string()
}

impl Core {
    pub fn mark_unread(&mut self, id: &str, now: i64) {
        self.unread.entry(id.into()).or_insert(now);
    }
    pub fn alert(&mut self, session: &Value, kind: &str, custom: &Value, now: i64) -> Value {
        let id = session["id"].as_str().unwrap_or("");
        self.mark_unread(id, now);
        let message = fallback(
            custom,
            fallback(
                &session["currentAction"],
                fallback(
                    &session["lastMessage"],
                    json!(if kind == "waiting_approval" {
                        "Requiere tu permiso o confirmación para continuar"
                    } else {
                        "Terminó su tarea y está esperando tu respuesta"
                    }),
                ),
            ),
        );
        let message = if session["unverifiedHook"] == true {
            json!(format!("[no verificado] {}", text(&message)))
        } else {
            message
        };
        let mut a = json!({"id":format!("{now}-{}",&uuid::Uuid::new_v4().simple().to_string()[..5]),"isRemote":truthy(&session["isRemote"]),"alertType":kind,"message":message,"timestamp":now});
        for k in [
            "provider",
            "providerLabel",
            "title",
            "projectName",
            "workspace",
        ] {
            if let Some(v) = session.get(k) {
                a[k] = v.clone();
            }
        }
        if session["unverifiedHook"] == true {
            a["unverifiedHook"] = json!(true);
        }
        a["sessionId"] = session["id"].clone();
        self.emit_alert(a.clone());
        a
    }
    pub fn reset_alert(&mut self, reset: &Value, now: i64) -> Value {
        let bonus = truthy(&reset["isBonus"]);
        let from = text(&reset["fromPct"]);
        let to = text(&reset["toPct"]);
        let saved = text(&reset["savedPct"]);
        let a = json!({"id":format!("{now}-reset"),"sessionId":fallback(&reset["id"],json!("claude:quota-reset")),"provider":"claude","providerLabel":if bonus {"🎁 BONUS CLAUDE"} else {"🔄 CUOTA CLAUDE"},"isRemote":false,"title":format!("Bajó de {from}% a {to}% (-{saved}%)"),"projectName":if bonus {"¡Reseteo Gratis de Cuota Semanal!"} else {"Cuota Semanal Renovada"},"workspace":"","alertType":"quota_reset","isBonus":bonus,"message":if bonus {format!("🎁 ¡Claude te dio un reseteo gratis! Tu cuota semanal bajó de {from}% a {to}% (+{saved}% libre).")} else {format!("🔄 Tu cuota semanal de Claude se reinició de {from}% a {to}%.")},"timestamp":now});
        self.mark_unread(a["sessionId"].as_str().unwrap(), now);
        self.emit_alert(a.clone());
        a
    }
    fn emit_alert(&mut self, a: Value) {
        self.alerts.insert(0, a.clone());
        self.alerts.truncate(25);
        let _ = self.events.send(("alert".into(), a.clone()));
        if let Some(cb) = &self.on_alert {
            cb(&a, &self.config.effective_value());
        }
        let url = self.mobile_base_url();
        self.remote.send_alert(&a, &url);
    }
    pub fn mobile_base_url(&self) -> String {
        let tunnel = self.tunnel.status(&self.config.effective_value());
        let public = tunnel["publicUrl"].as_str().unwrap_or("");
        let ips = if public.is_empty() && self.lan_exposed {
            self.remote.addresses()
        } else {
            vec![]
        };
        mobile_base_url(
            public,
            self.lan_exposed,
            &ips,
            self.config.port().unwrap_or(0),
        )
    }
    pub fn refresh(&mut self, force: bool, now: i64) -> Value {
        self.last_poll = now;
        self.remote.configure(&self.config.effective_value());
        self.tunnel.configure(&self.config.effective_value());
        self.service_events(now);
        let agy = self
            .agy
            .collect(&self.config.effective_value(), &self.hook_overrides, now);
        let claude = self
            .claude
            .collect(&self.config.effective_value(), &self.hook_overrides, now);
        let codex = self
            .codex
            .collect(&self.config.effective_value(), &self.hook_overrides, now);
        let mut threshold_alerts = self.thresholds.notify("claude", &claude.quota, now);
        threshold_alerts.extend(self.thresholds.notify("codex", &codex.quota, now));
        if let Some(cb) = &self.on_alert {
            for alert in threshold_alerts {
                cb(&alert, &self.config.effective_value());
            }
        }
        let reset = &claude.quota["lastReset"];
        if truthy(&reset["id"]) {
            if truthy(&self.config.effective_value()["lastNotifiedResetId"])
                && self.config.value["lastNotifiedResetId"] != reset["id"]
            {
                self.reset_alert(reset, now);
            }
            if self.config.value["lastNotifiedResetId"] != reset["id"] {
                self.config
                    .update_config(&json!({"lastNotifiedResetId":reset["id"]}));
            }
        }
        let mut sessions: Vec<Value> = claude
            .sessions
            .iter()
            .chain(&agy.sessions)
            .chain(&codex.sessions)
            .cloned()
            .collect();
        sessions.extend(self.remote.sessions());
        for s in &mut sessions {
            let id = s["id"].as_str().unwrap_or("").to_owned();
            let prev = self.prev_states.get(&id).cloned();
            let state = s["state"].as_str().unwrap_or("");
            if truthy(&s["isHeadless"]) || truthy(&s["isSubagent"]) || state == "running" {
                self.unread.remove(&id);
            } else if truthy(&s["isOpen"])
                && ((prev.as_deref() == Some("running")
                    && ["waiting_input", "waiting_approval"].contains(&state))
                    || (prev.is_some()
                        && prev.as_deref() != Some("waiting_approval")
                        && state == "waiting_approval"))
            {
                self.alert(s, state, &Value::Null, now);
            }
            self.prev_states.insert(id.clone(), state.into());
            s["hasUnreadAlert"] = json!(self.unread.contains_key(&id));
        }
        self.unread.retain(|id, at| {
            if id.to_lowercase().contains("reset") {
                now - *at <= 600000
            } else {
                sessions
                    .iter()
                    .any(|s| s["id"].as_str() == Some(id.as_str()))
            }
        });
        fn priority(v: &Value) -> Option<i32> {
            match v.as_str() {
                Some("waiting_approval") => Some(0),
                Some("waiting_input") => Some(1),
                Some("running") => Some(2),
                Some("closed") => Some(3),
                _ => None,
            }
        }
        sessions.sort_by(|a, b| {
            let order = truthy(&b["isOpen"])
                .cmp(&truthy(&a["isOpen"]))
                .then_with(|| {
                    (truthy(&a["isHeadless"]) || truthy(&a["isSubagent"]))
                        .cmp(&(truthy(&b["isHeadless"]) || truthy(&b["isSubagent"])))
                })
                .then_with(|| truthy(&b["hasUnreadAlert"]).cmp(&truthy(&a["hasUnreadAlert"])));
            if order != Ordering::Equal {
                return order;
            }
            let (pa, pb) = (priority(&a["state"]), priority(&b["state"]));
            if pa != pb {
                // undefined - prioridad da NaN en JS: el comparador devuelve igualdad.
                pa.zip(pb)
                    .map(|(a, b)| a.cmp(&b))
                    .unwrap_or(Ordering::Equal)
            } else {
                number(&b["updatedAt"])
                    .partial_cmp(&number(&a["updatedAt"]))
                    .unwrap_or(Ordering::Equal)
            }
        });
        let open: Vec<&Value> = sessions.iter().filter(|s| truthy(&s["isOpen"])).collect();
        let main: Vec<&&Value> = open
            .iter()
            .filter(|s| !truthy(&s["isHeadless"]) && !truthy(&s["isSubagent"]))
            .collect();
        let agents: Vec<&&Value> = open
            .iter()
            .filter(|s| truthy(&s["isHeadless"]) || truthy(&s["isSubagent"]))
            .collect();
        let summary = json!({"totalOpen":open.len(),"agentsOpen":agents.len(),"agentsRunning":agents.iter().filter(|s|s["state"]=="running").count(),"mainOpen":main.len(),"waitingInput":main.iter().filter(|s|s["state"]=="waiting_input").count(),"waitingApproval":main.iter().filter(|s|s["state"]=="waiting_approval").count(),"running":main.iter().filter(|s|s["state"]=="running").count(),"remoteOpen":open.iter().filter(|s|truthy(&s["isRemote"])).count(),"unreadAlertsCount":self.unread.len(),"activeSessionTokens":open.iter().map(|s|number(&s["tokens"]["total"]).unwrap_or(0.)).sum::<f64>()});
        let analytics = analytics(&agy, &claude, &codex, &sessions, now);
        let mut snippets = self.remote.snippets(&self.config.effective_value());
        let lan_ip = if self.lan_exposed {
            snippets["localIps"][0]["address"].as_str().unwrap_or("")
        } else {
            ""
        }
        .to_owned();
        snippets["ntfyConnected"] = json!(self.remote.ntfy_connected());
        let tunnel = self.tunnel.status(&self.config.effective_value());
        let lan_base = if lan_ip.is_empty() {
            String::new()
        } else {
            format!("http://{}:{}", lan_ip, self.config.port().unwrap_or(0))
        };
        let tunnel_base = tunnel["publicUrl"].as_str().unwrap_or("");
        let token =
            urlencoding::encode(self.config.value["remoteAuthToken"].as_str().unwrap_or(""));
        let url = |base: &str, mode: &str| {
            if base.is_empty() {
                String::new()
            } else {
                format!("{base}/?mode={mode}&token={token}")
            }
        };
        let lan_app = url(&lan_base, "web");
        let lan_widget = url(&lan_base, "widget");
        let tunnel_app = url(tunnel_base, "web");
        let tunnel_widget = url(tunnel_base, "widget");
        let active_app = if tunnel_app.is_empty() {
            &lan_app
        } else {
            &tunnel_app
        };
        let active_widget = if tunnel_widget.is_empty() {
            &lan_widget
        } else {
            &tunnel_widget
        };
        let apk_base = if tunnel_base.is_empty() {
            &lan_base
        } else {
            tunnel_base
        };
        let mobile = json!({"lanIp":lan_ip,"lanUrl":lan_app,"lanAppUrl":lan_app,"lanWidgetUrl":lan_widget,"tunnel":tunnel,"tunnelUrl":tunnel_app,"tunnelAppUrl":tunnel_app,"tunnelWidgetUrl":tunnel_widget,"activeUrl":active_app,"activeAppUrl":active_app,"activeWidgetUrl":active_widget,"activeApkUrl":if apk_base.is_empty() {String::new()} else {format!("{apk_base}/api/apk?token={token}")}});
        if self.hooks_cached_at == 0 || now - self.hooks_cached_at >= 15000 {
            self.hooks_status = self.hooks.status(&self.config.home);
            self.hooks_cached_at = now;
        }
        self.snapshot = json!({"timestamp":now,"summary":summary,"running":self.processes.counts(),"sessions":sessions,"planQuota":claude.quota,"agyQuota":agy.quota,"codexQuota":codex.quota,"analytics":analytics,"hooksStatus":self.hooks_status,"remoteSetup":snippets,"mobileAccess":mobile,"config":self.config.effective_value(),"recentAlerts":self.alerts});
        crate::js::normalize(&mut self.snapshot);
        self.history.record(&claude.quota, &codex.quota, now);
        if self.events.receiver_count() > 0
            && (self.renderer_visible() || self.events.receiver_count() > 1 || force)
        {
            let sig = signature(&self.snapshot);
            if force || sig != self.last_signature || now - self.last_broadcast >= 30000 {
                self.last_signature = sig;
                self.last_broadcast = now;
                let _ = self.events.send(("state".into(), self.snapshot.clone()));
            }
        }
        self.snapshot.clone()
    }
}

pub(super) fn mobile_base_url(public: &str, lan_exposed: bool, ips: &[Value], port: u16) -> String {
    if !public.is_empty() {
        return public.to_owned();
    }
    if !lan_exposed {
        return String::new();
    }
    ips.first()
        .and_then(|ip| ip["address"].as_str())
        .map(|ip| format!("http://{ip}:{port}"))
        .unwrap_or_default()
}

pub fn compact(s: &Value, config: &Value, running: Value, now: i64) -> Value {
    let pq = &s["planQuota"];
    let aq = &s["agyQuota"];
    let cq = &s["codexQuota"];
    let ma = &s["mobileAccess"];
    let sum = &s["summary"];
    let mut quotas = json!({"claude5hPct":rounded(&pq["fiveHourPct"]),"claude7dPct":rounded(&pq["sevenDayPct"]),"claudeStale":truthy(&pq["stale"]),"agy5hPct":rounded(&aq["fiveHourPct"]),"agy7dPct":rounded(&aq["sevenDayPct"]),"agy7dPctExact":if aq["sevenDayPctExact"].is_null() {None} else {number(&aq["sevenDayPctExact"])},"agy5hTokens":aq["fiveHour"]["total"],"agy7dTokens":aq["sevenDay"]["total"],"agy1hTokens":aq["oneHour"]["total"],"agyBurnPerHour":aq["burnRatePerHour"],"agyEstimated":truthy(&aq["estimated"]),"agyStatus":fallback(&aq["providerStatus"],Value::Null),"agyPoolTokens":aq["pool"]["tokens"],"agyPoolLimit":aq["pool"]["limit"],"agyResetAt":fallback(&aq["nextWeeklyResetAt"],Value::Null),"claude7dResetAt":fallback(&pq["nextWeeklyResetAt"],Value::Null),"claude5hResetAt":fallback(&pq["nextFiveHourResetAt"],Value::Null),"codex5hResetAt":fallback(&cq["nextFiveHourResetAt"],Value::Null),"claudeGuard":claude_guard(pq,now),"codex5hPct":cq["fiveHourPct"],"codex7dPct":cq["sevenDayPct"],"codexUpdatedAt":fallback(&cq["updatedAt"],Value::Null),"codexStale":fallback(&cq["stale"],json!(false)),"codex7dResetAt":fallback(&cq["nextWeeklyResetAt"],Value::Null),"pace":{"claude":weekly_pace(if truthy(&pq["stale"]) {&Value::Null} else {&pq["sevenDayPct"]},&pq["nextWeeklyResetAt"],now),"codex":weekly_pace(if truthy(&cq["stale"]) {&Value::Null} else {&cq["sevenDayPct"]},&cq["nextWeeklyResetAt"],now),"agy":weekly_pace(&aq["sevenDayPct"],&aq["nextWeeklyResetAt"],now)},"claudeResetId":fallback(&pq["lastReset"]["id"],json!(""))});
    let r = &pq["lastReset"];
    quotas["claudeResetMsg"] = json!(if truthy(r) {
        let f = text(&r["fromPct"]);
        let t = text(&r["toPct"]);
        let saved = text(&r["savedPct"]);
        if truthy(&r["isBonus"]) {
            format!("🎁 ¡Bonus Claude! Cuota semanal bajó de {f}% a {t}% (-{saved}%)")
        } else {
            format!("🔄 Cuota semanal de Claude renovada ({f}% → {t}%)")
        }
    } else {
        String::new()
    });
    let sessions=s["sessions"].as_array().into_iter().flatten().filter(|s|truthy(&s["isOpen"])).take(5).map(|s| {
        let mut v=json!({"providerLabel":fallback(&s["providerLabel"],json!(s["provider"].as_str().unwrap_or("").to_uppercase())),"projectName":fallback(&s["projectName"],fallback(&s["title"],json!("Consola"))),"title":fallback(&s["title"],fallback(&s["projectName"],json!(""))),"state":fallback(&s["state"],json!("idle")),"statusText":match s["state"].as_str().unwrap_or("") {"waiting_approval"=>"⚠️ Pide permiso","waiting_input"=>"💬 Lista p/ responder","running"|"working"=>"⚡ Trabajando",_=>"● En espera"},"lastMessage":text(&fallback(&s["currentAction"],fallback(&s["lastMessage"],json!("")))).chars().take(90).collect::<String>()});
        for k in ["id","provider"] {if let Some(x)=s.get(k) {v[k]=x.clone();}} v
    }).collect::<Vec<_>>();
    json!({"ok":true,"timestamp":fallback(&s["timestamp"],json!(now)),"running":running,"lanBase":if truthy(&ma["lanIp"]) {format!("http://{}:{}",ma["lanIp"].as_str().unwrap_or(""),text(&config["port"]))} else {String::new()},"tunnelBase":fallback(&ma["tunnel"]["publicUrl"],json!("")),"summary":{"openCount":fallback(&sum["totalOpen"],json!(0)),"workingCount":fallback(&sum["running"],json!(0)),"waitingCount":fallback(&sum["waitingInput"],json!(0)),"approvalCount":fallback(&sum["waitingApproval"],json!(0))},"quotas":quotas,"sessions":sessions})
}
