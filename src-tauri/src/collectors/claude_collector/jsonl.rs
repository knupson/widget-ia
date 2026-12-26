use super::*;

#[derive(Clone)]
pub(super) struct JsonlCache {
    modified: std::time::SystemTime,
    created: Option<std::time::SystemTime>,
    size: u64,
    rest: Vec<u8>,
    probe: Vec<u8>,
    seen: HashSet<String>,
    lines: usize,
    data: Value,
}
pub(super) fn parse(path: &Path, cache: &mut HashMap<PathBuf, JsonlCache>) -> Option<Value> {
    let st = fs::metadata(path).ok()?;
    let modified = st.modified().ok()?;
    let old = cache.get(path);
    if let Some(c) = old {
        if c.modified == modified && c.size == st.len() {
            return Some(c.data.clone());
        }
    }
    let read = || -> std::io::Result<(Vec<u8>, bool)> {
        let mut file = fs::File::open(path)?;
        let mut resume = old.is_some_and(|c| {
            c.created == st.created().ok()
                && st.len() >= c.size
                && !(st.len() == c.size && modified != c.modified)
        });
        if resume {
            let c = old.unwrap();
            file.seek(SeekFrom::Start(c.size - c.probe.len() as u64))?;
            let mut probe = vec![0; c.probe.len()];
            resume = file.read_exact(&mut probe).is_ok() && probe == c.probe;
        }
        file.seek(SeekFrom::Start(if resume { old.unwrap().size } else { 0 }))?;
        let mut bytes = if resume {
            old.unwrap().rest.clone()
        } else {
            vec![]
        };
        file.take(st.len() - if resume { old.unwrap().size } else { 0 })
            .read_to_end(&mut bytes)?;
        Ok((bytes, resume))
    };
    let (bytes, resume) = match read() {
        Ok(v) => v,
        Err(_) => return old.map(|c| c.data.clone()),
    };
    let mut c = if resume {
        old.unwrap().clone()
    } else {
        JsonlCache {
            modified,
            created: st.created().ok(),
            size: 0,
            rest: vec![],
            probe: vec![],
            seen: HashSet::new(),
            lines: 0,
            data: json!({"sessionId":path.file_stem().unwrap_or_default().to_string_lossy(),"cwd":"","gitBranch":"","customTitle":"","lastModel":"","context":null,"inputTokens":0,"cacheWriteTokens":0,"cacheReadTokens":0,"outputTokens":0,"totalTokens":0,"effectiveTokens":0,"turns":0,"dailyTokens":{},"modelTokens":{},"lastUserText":"","lastAssistantText":"","lastToolUse":null,"lastStopReason":null,"lastEventType":"","lastUserIsToolResult":false,"activeBgCommand":null,"lastTimestampMs":mtime(&st)}),
        }
    };
    let end = bytes.iter().rposition(|b| *b == b'\n');
    if let Some(end) = end {
        for (i, line) in String::from_utf8_lossy(&bytes[..end])
            .split('\n')
            .enumerate()
        {
            let Ok(e) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            let d = &mut c.data;
            if truthy(&e["cwd"]) && !truthy(&d["cwd"]) {
                d["cwd"] = e["cwd"].clone();
            }
            for k in ["gitBranch", "customTitle"] {
                if truthy(&e[k]) {
                    d[k] = e[k].clone();
                }
            }
            let ts = timestamp(&e["timestamp"]);
            if ts > 0 {
                d["lastTimestampMs"] = json!(ts);
            }
            if truthy(&e["type"]) {
                d["lastEventType"] = e["type"].clone();
            }
            let msg = &e["message"];
            if e["type"] == "user" && truthy(msg) {
                let blocks = msg["content"].as_array().cloned().unwrap_or_default();
                let tool = blocks.iter().any(|b| b["type"] == "tool_result");
                d["lastUserIsToolResult"] = json!(tool);
                if tool {
                    let r = &e["toolUseResult"];
                    if truthy(&r["backgroundTaskId"])
                        || truthy(&r["background_task_id"])
                        || r["isAsync"] == true
                        || r["isBackground"] == true
                        || blocks.iter().any(|b| {
                            b["type"] == "tool_result"
                                && (truthy(&b["backgroundTaskId"])
                                    || truthy(&b["background_task_id"])
                                    || b["isBackground"] == true)
                        })
                    {
                        d["activeBgCommand"] = pick(&[
                            &d["lastToolUse"]["detail"],
                            &json!("Comando o subagente en segundo plano"),
                        ]);
                    }
                } else {
                    let txt = message_text(&msg["content"]);
                    if !txt.is_empty()
                        && !txt.starts_with("<command-name>")
                        && !txt.starts_with("[Request interrupted")
                    {
                        d["lastUserText"] = json!(clean(&txt, 220));
                    }
                    d["activeBgCommand"] = Value::Null;
                }
                d["lastToolUse"] = Value::Null;
            }
            if e["type"] != "assistant" || !truthy(msg) {
                continue;
            }
            if truthy(&msg["model"]) {
                d["lastModel"] = msg["model"].clone();
            }
            d["context"] = Value::Null;
            let u = &msg["usage"];
            let counts = [
                u["input_tokens"].as_f64(),
                if u["cache_creation_input_tokens"].is_null() {
                    Some(0.)
                } else {
                    u["cache_creation_input_tokens"].as_f64()
                },
                if u["cache_read_input_tokens"].is_null() {
                    Some(0.)
                } else {
                    u["cache_read_input_tokens"].as_f64()
                },
            ];
            if counts
                .iter()
                .all(|v| v.is_some_and(|n| n >= 0. && n.is_finite()))
            {
                let used: f64 = counts.iter().map(|v| v.unwrap()).sum();
                let limit = if s(&d["lastModel"]).contains("[1m]") || used > 200000. {
                    1000000.
                } else {
                    200000.
                };
                d["context"] =
                    json!({"used":used,"limit":limit,"usedPct":(used/limit*100.+0.5).floor()});
            }
            if truthy(&msg["stop_reason"]) {
                d["lastStopReason"] = msg["stop_reason"].clone();
            }
            let txt = message_text(&msg["content"]);
            if !txt.is_empty() {
                d["lastAssistantText"] = json!(clean(&txt, 260));
            }
            if let Some(blocks) = msg["content"].as_array() {
                if let Some(tb) = blocks.iter().rev().find(|b| b["type"] == "tool_use") {
                    let input = &tb["input"];
                    let detail = pick(&[
                        &input["description"],
                        &input["command"],
                        &input["file_path"],
                        &input["pattern"],
                        &input["prompt"],
                        &json!(""),
                    ]);
                    let detail = text(&detail);
                    let bg = truthy(input)
                        && (truthy(&input["run_in_background"])
                            || ["task", "agent", "dispatch_agent", "subagent"]
                                .contains(&s(&tb["name"]).to_lowercase().as_str()));
                    if ["KillShell", "TaskStop"].contains(&s(&tb["name"])) {
                        d["activeBgCommand"] = Value::Null;
                    } else if truthy(&input["run_in_background"]) {
                        d["activeBgCommand"] = json!(cut(
                            &text(&pick(&[&json!(detail), &tb["name"], &json!("Background")])),
                            120
                        ));
                    }
                    d["lastToolUse"] = json!({"name":pick(&[&tb["name"],&json!("tool")]),"detail":cut(&detail,120),"isBackground":bg});
                } else if msg["stop_reason"] == "end_turn" {
                    d["lastToolUse"] = Value::Null;
                }
            }
            let req = text(&pick(&[
                &e["requestId"],
                &msg["id"],
                &json!(format!("line-{}", c.lines + i)),
            ]));
            if !truthy(u) || !c.seen.insert(req) {
                continue;
            }
            let (input, write, read, output) = (
                n(&u["input_tokens"]),
                n(&u["cache_creation_input_tokens"]),
                n(&u["cache_read_input_tokens"]),
                n(&u["output_tokens"]),
            );
            for (key, v) in [
                ("inputTokens", input),
                ("cacheWriteTokens", write),
                ("cacheReadTokens", read),
                ("outputTokens", output),
                ("turns", 1.),
            ] {
                d[key] = json!(n(&d[key]) + v);
            }
            let bucket = json!({"input":input,"cacheRead":read,"cacheWrite":write,"output":output,"total":input+write+read+output,"effective":effective(input,read,write,output),"turns":1});
            let day = local_day_key(n(&d["lastTimestampMs"]) as i64);
            let model = text(&pick(&[&msg["model"], &json!("claude")]));
            for (key, k, turns) in [("dailyTokens", day, true), ("modelTokens", model, false)] {
                if d[key].get(&k).is_none() {
                    d[key][&k] = zero(turns);
                }
                add(&mut d[key][&k], &bucket);
            }
        }
        c.lines += String::from_utf8_lossy(&bytes[..end]).split('\n').count();
    }
    let d = &mut c.data;
    d["totalTokens"] = json!(
        n(&d["inputTokens"])
            + n(&d["cacheReadTokens"])
            + n(&d["cacheWriteTokens"])
            + n(&d["outputTokens"])
    );
    d["effectiveTokens"] = json!(effective(
        n(&d["inputTokens"]),
        n(&d["cacheReadTokens"]),
        n(&d["cacheWriteTokens"]),
        n(&d["outputTokens"])
    ));
    c.rest = bytes[end.map(|v| v + 1).unwrap_or(0)..].to_vec();
    c.probe = bytes[bytes.len().saturating_sub(64)..].to_vec();
    c.size = st.len();
    c.modified = modified;
    c.created = st.created().ok();
    let result = c.data.clone();
    cache.insert(path.into(), c);
    Some(result)
}
