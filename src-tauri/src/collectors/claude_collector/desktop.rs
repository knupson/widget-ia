use super::*;
use regex::Regex;

#[derive(Default)]
pub(super) struct DesktopCache {
    checked_at: Option<i64>,
    open: bool,
    signature: String,
    convs: Vec<Value>,
    projects: serde_json::Map<String, Value>,
    decoded: HashMap<PathBuf, (String, Vec<Value>)>,
    result_key: String,
    result: Vec<Value>,
}
fn maximize(v: &mut Value, key: &str, value: f64) {
    v[key] = json!(n(&v[key]).max(value));
}
fn conv<'a>(map: &'a mut serde_json::Map<String, Value>, id: &str) -> &'a mut Value {
    map.entry(id).or_insert_with(|| json!({"uuid":id}))
}
fn app_open(app: &Path) -> bool {
    let path = app.join("lockfile");
    if !path.exists() {
        return false;
    }
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .err()
        .is_some_and(|e| {
            e.kind() == std::io::ErrorKind::PermissionDenied
                || matches!(e.raw_os_error(), Some(16 | 32 | 33))
        })
}
fn decode_text(bytes: &[u8], wide: bool) -> String {
    if wide {
        String::from_utf16_lossy(
            &bytes
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect::<Vec<_>>(),
        )
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}
fn windows(bytes: &[u8], pat: &str, wide: bool, before: usize, after: usize) -> Vec<String> {
    let pattern = if wide {
        pat.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>()
    } else {
        pat.as_bytes().to_vec()
    };
    let mut out = vec![];
    let mut p = 0;
    while p + pattern.len() <= bytes.len() {
        let Some(i) = bytes[p..].windows(pattern.len()).position(|b| b == pattern) else {
            break;
        };
        let i = p + i;
        p = i + pattern.len();
        let scale = if wide { 2 } else { 1 };
        out.push(decode_text(
            &bytes[i.saturating_sub(before * scale)..bytes.len().min(i + after * scale)],
            wide,
        ));
    }
    out
}
fn navigation(bytes: &[u8], map: &mut serde_json::Map<String, Value>) {
    let uuid = r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";
    let chat = Regex::new(&format!(
        r#"(?i)"key":"chat:({uuid})"[^}}]*?"title":"([^"]+)""#
    ))
    .unwrap();
    let snap = Regex::new(&format!(
        r#"(?i)"({uuid})":\{{"selectedItem":[^}}]*,"at":(\d+)\}}"#
    ))
    .unwrap();
    let evt =
        Regex::new(r"claudeai\.message\.(sent|perceived_ttft|first_text|perceived_ttlt)").unwrap();
    let id_re = Regex::new(&format!(r#"(?i)"conversation_uuid"\s*:\s*"({uuid})""#)).unwrap();
    let ts_re = Regex::new(r#""eventTimestamp"\s*:\s*"([^"]+)""#).unwrap();
    for wide in [false, true] {
        for (rank, win) in windows(bytes, "\"key\":\"chat:", wide, 0, 350)
            .iter()
            .enumerate()
        {
            if let Some(m) = chat.captures(win) {
                let c = conv(map, &m[1]);
                c["title"] = json!(&m[2]);
                c["navRank"] = json!(rank);
            }
        }
        for win in windows(bytes, "\"snapshots\":{", wide, 0, 1500) {
            for m in snap.captures_iter(&win) {
                maximize(conv(map, &m[1]), "lastOpenedAt", m[2].parse().unwrap_or(0.));
            }
        }
        for win in windows(bytes, "claudeai.message.", wide, 400, 700) {
            if let (Some(e), Some(id), Some(ts)) = (
                evt.captures(&win),
                id_re.captures(&win),
                ts_re.captures(&win),
            ) {
                let ts = timestamp(&json!(&ts[1]));
                if ts <= 0 {
                    continue;
                }
                let c = conv(map, &id[1]);
                maximize(
                    c,
                    if &e[1] == "perceived_ttlt" {
                        "lastEndTs"
                    } else {
                        "lastStartTs"
                    },
                    ts as f64,
                );
                maximize(c, "updatedAt", ts as f64);
            }
        }
    }
}
fn list(q: &Value) -> Vec<Value> {
    let data = &q["state"]["data"];
    if let Some(a) = data.as_array() {
        return a.clone();
    }
    data["pages"]
        .as_array()
        .map(|pages| {
            pages
                .iter()
                .flat_map(|p| p["data"].as_array().cloned().unwrap_or_default())
                .collect()
        })
        .unwrap_or_default()
}
fn queries(
    obj: &Value,
    map: &mut serde_json::Map<String, Value>,
    projects: &mut serde_json::Map<String, Value>,
) {
    let Some(qs) = obj["clientState"]["queries"].as_array() else {
        return;
    };
    for q in qs.iter().filter(|q| q["queryKey"][0] == "project_list") {
        for p in list(q) {
            if truthy(&p["uuid"]) && truthy(&p["name"]) {
                projects.insert(s(&p["uuid"]).into(), p["name"].clone());
            }
        }
    }
    for q in qs
        .iter()
        .filter(|q| q["queryKey"][0] == "chat_conversation_list")
    {
        for c in list(q) {
            if !truthy(&c["uuid"]) {
                continue;
            }
            let prev = conv(map, s(&c["uuid"]));
            prev["title"] = pick(&[
                &c["name"],
                &prev["title"],
                &json!(format!("Chat {}", cut(s(&c["uuid"]), 8))),
            ]);
            prev["model"] = pick(&[&c["model"], &prev["model"], &json!("claude")]);
            maximize(
                prev,
                "updatedAt",
                timestamp(&c["updated_at"]).max(timestamp(&c["created_at"])) as f64,
            );
            prev["projectUuid"] = pick(&[&c["project_uuid"], &prev["projectUuid"], &Value::Null]);
            prev["projectName"] = pick(&[
                &c["project"]["name"],
                projects.get(s(&c["project_uuid"])).unwrap_or(&Value::Null),
                &prev["projectName"],
                &json!(""),
            ]);
        }
    }
}
fn messages(
    val: &Value,
    map: &mut serde_json::Map<String, Value>,
    projects: &serde_json::Map<String, Value>,
) {
    if !truthy(&val["conversationUuid"]) {
        return;
    }
    let c = conv(map, s(&val["conversationUuid"]));
    let tree = if val["tree"].is_object() {
        &val["tree"]
    } else {
        val
    };
    c["inMemoryCache"] = json!(true);
    for (dst, a, b) in [
        ("title", &tree["name"], &val["conversationTitle"]),
        ("model", &tree["model"], &val["model"]),
    ] {
        let v = pick(&[a, b]);
        if truthy(&v) {
            c[dst] = v;
        }
    }
    let proj = pick(&[
        &tree["project"]["name"],
        projects
            .get(s(&tree["project_uuid"]))
            .unwrap_or(&Value::Null),
    ]);
    if truthy(&proj) {
        c["projectName"] = proj;
    }
    let upd = [
        timestamp(&tree["updated_at"]) as f64,
        n(&val["conversationUpdatedAt"]),
        n(&val["lastOpenedAt"]),
        n(&val["writtenAt"]),
        n(&val["fetchedAt"]),
    ]
    .into_iter()
    .fold(0., f64::max);
    maximize(c, "updatedAt", upd);
    maximize(
        c,
        "lastOpenedAt",
        n(&val["lastOpenedAt"]).max(n(&val["writtenAt"])),
    );
    for key in ["messageCount", "approxBytes"] {
        maximize(c, key, n(&val[key]));
    }
    let msgs = tree["chat_messages"]
        .as_array()
        .or_else(|| val["messages"].as_array());
    if let Some(msgs) = msgs.filter(|a| !a.is_empty()) {
        let mut input = 0;
        let mut output = 0;
        for m in msgs {
            let txt = if !s(&m["text"]).trim().is_empty() {
                s(&m["text"]).trim().to_string()
            } else {
                message_text(&m["content"])
            };
            let human = m["sender"] == "human";
            let len = txt.encode_utf16().count();
            if human {
                input += len;
            } else {
                output += len;
            }
            if !txt.is_empty() {
                c[if human {
                    "lastUserText"
                } else {
                    "lastAssistantText"
                }] = json!(cut(&txt, if human { 220 } else { 260 }));
            }
        }
        let last = msgs.last().unwrap();
        c["lastSender"] = pick(&[&last["sender"], &json!("assistant")]);
        c["lastStopReason"] = pick(&[&last["stop_reason"], &Value::Null]);
        c["lastMsgUpdatedAt"] = json!(timestamp(&last["updated_at"]));
        c["inChars"] = json!(input);
        c["outChars"] = json!(output);
        maximize(c, "messageCount", msgs.len() as f64);
    }
}
pub(super) fn collect(app: &Path, now: i64, cache: &mut DesktopCache) -> Vec<Value> {
    if cache
        .checked_at
        .is_none_or(|t| now - t >= if cache.open { 10_000 } else { 30_000 })
    {
        cache.checked_at = Some(now);
        cache.open = app_open(app);
        let idb = app.join("IndexedDB/https_claude.ai_0.indexeddb.leveldb");
        let ls = app.join("Local Storage/leveldb");
        let ss = app.join("Session Storage");
        if !idb.exists() && !ls.exists() && !ss.exists() {
            cache.convs.clear();
            return vec![];
        }
        let storage: Vec<_> = [&ls, &ss]
            .into_iter()
            .flat_map(|p| files(p))
            .filter(|p| p.extension().is_some_and(|v| v == "log" || v == "ldb"))
            .collect();
        let logs: Vec<_> = files(&idb)
            .into_iter()
            .filter(|p| p.extension().is_some_and(|v| v == "log"))
            .collect();
        let mut blobs: Vec<_> = files(&app.join("IndexedDB/https_claude.ai_0.indexeddb.blob"))
            .iter()
            .filter(|p| p.is_dir())
            .flat_map(|p| files(p))
            .filter(|p| p.is_dir())
            .flat_map(|p| files(&p))
            .filter(|p| {
                fs::metadata(p).is_ok_and(|s| s.len() >= 400 && s.len() <= 10 * 1024 * 1024)
            })
            .collect();
        let signature = storage
            .iter()
            .chain(&logs)
            .chain(&blobs)
            .filter_map(|p| {
                fs::metadata(p)
                    .ok()
                    .map(|st| format!("{}:{:?}:{}", p.display(), st.modified(), st.len()))
            })
            .collect::<Vec<_>>()
            .join("|");
        if signature != cache.signature {
            cache.signature = signature;
            let mut map = serde_json::Map::new();
            let mut projects = serde_json::Map::new();
            for path in storage {
                if let Ok(b) = fs::read(path) {
                    navigation(&b, &mut map);
                }
            }
            blobs.sort_by_key(|p| {
                std::cmp::Reverse(fs::metadata(p).map(|s| mtime(&s)).unwrap_or(0))
            });
            for (kind, paths) in [(0, blobs), (1, logs)] {
                for path in paths {
                    let Ok(st) = fs::metadata(&path) else {
                        continue;
                    };
                    let key = format!("{:?}:{}", st.modified(), st.len());
                    if cache.decoded.get(&path).is_none_or(|(k, _)| k != &key) {
                        let mut values = vec![];
                        if let Ok(raw) = fs::read(&path) {
                            if kind == 0 && raw.len() >= 10 {
                                if let Ok(b) = v8::snappy(&raw[3..]) {
                                    if let Some(i) = b.windows(2).position(|w| w == b"o\"") {
                                        if let Some(v) = v8::decode(&b[i..]) {
                                            values.push(v);
                                        }
                                    }
                                }
                            } else if kind == 1 {
                                for rec in v8::wal(&raw) {
                                    let pat = b"o\"\x10conversationUuid";
                                    let mut p = 0;
                                    while p + pat.len() <= rec.len() {
                                        let Some(i) =
                                            rec[p..].windows(pat.len()).position(|w| w == pat)
                                        else {
                                            break;
                                        };
                                        let i = p + i;
                                        p = i + pat.len();
                                        if let Some(v) = v8::decode(&rec[i..]) {
                                            values.push(v);
                                        }
                                    }
                                }
                            }
                        }
                        cache.decoded.insert(path.clone(), (key, values));
                    }
                    if let Some((_, values)) = cache.decoded.get(&path) {
                        for v in values {
                            if kind == 0 {
                                queries(v, &mut map, &mut projects);
                            } else {
                                messages(v, &mut map, &projects);
                            }
                        }
                    }
                }
            }
            cache.convs = map.into_values().collect();
            cache.convs.sort_by(|a, b| {
                n(&b["lastOpenedAt"])
                    .max(n(&b["updatedAt"]))
                    .total_cmp(&n(&a["lastOpenedAt"]).max(n(&a["updatedAt"])))
            });
            cache.projects = projects;
        }
    }
    let live = cache.convs.iter().any(|c| {
        let ts = n(&c["lastStartTs"])
            .max(n(&c["lastEndTs"]))
            .max(n(&c["lastMsgUpdatedAt"]));
        ts > 0. && now - (ts as i64) < 6 * MINUTE
    });
    let key = format!(
        "{}:{}:{}",
        cache.signature,
        cache.open,
        now / if live { 15_000 } else { 60_000 }
    );
    if cache.result_key == key {
        return cache.result.clone();
    }
    cache.result_key = key;
    cache.result = cache
        .convs
        .iter()
        .filter_map(|c| session(c, &cache.projects, cache.open, now))
        .collect();
    cache.result.clone()
}
fn session(
    c: &Value,
    projects: &serde_json::Map<String, Value>,
    open: bool,
    now: i64,
) -> Option<Value> {
    let last = [
        "updatedAt",
        "lastOpenedAt",
        "lastMsgUpdatedAt",
        "lastStartTs",
        "lastEndTs",
    ]
    .into_iter()
    .map(|k| n(&c[k]) as i64)
    .max()
    .unwrap_or(0);
    let start = n(&c["lastStartTs"]) as i64;
    let end = n(&c["lastEndTs"]) as i64;
    let msg = n(&c["lastMsgUpdatedAt"]) as i64;
    let thinking = open
        && ((start > end && now - start < 180_000)
            || (msg > end
                && ((c["lastSender"] == "human" && now - msg < 180_000)
                    || (c["lastSender"] == "assistant"
                        && !truthy(&c["lastStopReason"])
                        && now - msg < 120_000))));
    let finish = end.max(msg);
    let is_open = thinking || (!thinking && open && finish > 0 && now - finish < 5 * MINUTE);
    if !is_open && now - last >= 36 * 60 * MINUTE {
        return None;
    }
    let state = if thinking {
        "running"
    } else if is_open {
        "waiting_input"
    } else {
        "closed"
    };
    let turns = (n(&pick(&[&c["messageCount"], &json!(2)])) / 2.)
        .ceil()
        .max(1.);
    let (mut input, mut output, mut read) = (0., 0., 0.);
    if n(&c["inChars"]) + n(&c["outChars"]) > 0. {
        input = (n(&c["inChars"]) / 4. + 0.5).floor();
        output = (n(&c["outChars"]) / 4. + 0.5).floor();
        if turns > 1. {
            read = ((input + output) * 3.5f64.min((turns - 1.) * 0.45) + 0.5).floor();
        }
    } else if n(&c["approxBytes"]) > 0. {
        let base = (n(&c["approxBytes"]) / 14. + 0.5).floor();
        input = (base * 0.25 + 0.5).floor();
        output = input;
        read = (base * 0.5 + 0.5).floor();
    }
    let id = s(&c["uuid"]);
    Some(
        json!({"id":format!("claude-app:{id}"),"sessionId":id,"pid":null,"provider":"claude","providerLabel":"Claude App","surface":"app","model":pick(&[&c["model"],&json!("claude")]),"gitBranch":"","isOpen":is_open,"isSubagent":false,"state":state,"stateLabel":state_label(state),"title":pick(&[&c["title"],&json!(cut(s(&c["lastUserText"]),60)),&json!(format!("Chat {}",cut(id,8)))]),"projectName":pick(&[&c["projectName"],projects.get(s(&c["projectUuid"])).unwrap_or(&Value::Null),&json!("Claude Desktop")]),"workspace":format!("https://claude.ai/chat/{id}"),"updatedAt":if last!=0{last}else{now},"turns":turns,"estimated":true,"lastMessage":pick(&[&c["lastAssistantText"],&c["lastUserText"],&json!("")]),"currentAction":if state=="running"{"Generando respuesta en Claude App..."}else{""},"tokens":{"estimated":true,"input":input,"cacheRead":read,"cacheWrite":0,"output":output,"total":input+read+output,"effective":effective(input,read,0.,output),"turns":turns}}),
    )
}
