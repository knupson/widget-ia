if command -v python3 >/dev/null 2>&1; then
  python3 - << 'PYEOF'
import os, glob, json, time, socket, subprocess, re

host = socket.gethostname()
now = time.time()

def pid_alive(pid):
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
    except Exception:
        return False
    try:
        with open("/proc/%d/cmdline" % pid, "rb") as fp:
            return b"claude" in fp.read().lower()
    except Exception:
        return True

running_procs = ""
try:
    running_procs = subprocess.check_output(["ps", "-u", str(os.getuid()), "-o", "pid=,comm=,args="], text=True, stderr=subprocess.DEVNULL)
except Exception:
    pass

has_agy_proc = bool(re.search(r"\b(agy|antigravity|jetski)\b", running_procs, re.I))

for f in glob.glob(os.path.expanduser("~/.claude/sessions/*.json")):
    try:
        mtime = os.path.getmtime(f)
        if now - mtime > 86400:
            continue
        with open(f, "r", encoding="utf-8", errors="ignore") as fp:
            data = json.load(fp)
        pid = int(data.get("pid") or 0)
        alive = pid_alive(pid)
        st = "closed"
        if alive:
            st = "waiting_input" if data.get("status") == "idle" else "running"
        print(json.dumps({
            "__host": host,
            "provider": "claude",
            "sessionId": str(data.get("sessionId") or pid or os.path.basename(f)),
            "title": data.get("name") or "Sesión Claude SSH",
            "cwd": data.get("cwd") or "",
            "state": st,
            "updatedAt": int(mtime * 1000)
        }))
    except Exception:
        pass

brain_dirs = glob.glob(os.path.expanduser("~/.gemini/antigravity-cli/brain/*"))
brain_dirs.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
for idx, d in enumerate(brain_dirs[:10]):
    tf = os.path.join(d, ".system_generated", "logs", "transcript.jsonl")
    if not os.path.isfile(tf):
        continue
    try:
        mtime = os.path.getmtime(tf)
        if now - mtime > 86400:
            continue
        conv_id = os.path.basename(d)
        in_tok = cr_tok = cw_tok = out_tok = turns = 0
        title = ""
        last_msg = ""
        last_type = ""
        last_status = ""
        with open(tf, "r", encoding="utf-8", errors="ignore") as fp:
            for line in fp:
                line = line.strip()
                if not line:
                    continue
                try:
                    obj = json.loads(line)
                except Exception:
                    continue
                t = obj.get("type") or ""
                last_type = t
                last_status = obj.get("status") or ""
                if t == "USER_INPUT":
                    turns += 1
                    if not title:
                        raw = str(obj.get("content") or "")
                        m = re.search(r"<USER_REQUEST>\s*([\s\S]*?)\s*</USER_REQUEST>", raw)
                        txt = (m.group(1) if m else raw).strip().splitlines()[0] if (m or raw.strip()) else ""
                        title = txt[:80]
                elif t == "PLANNER_RESPONSE":
                    in_tok += int(obj.get("input_tokens") or 0)
                    cr_tok += int(obj.get("cache_read_tokens") or 0)
                    cw_tok += int(obj.get("cache_creation_tokens") or 0)
                    out_tok += int(obj.get("output_tokens") or 0)
                    c = str(obj.get("content") or "").strip()
                    if c:
                        last_msg = c.splitlines()[0][:180]
        is_recent_active = (idx == 0 and has_agy_proc and (now - mtime < 1800)) or (now - mtime < 45)
        if is_recent_active:
            st = "waiting_input" if (last_type == "PLANNER_RESPONSE" and last_status == "DONE") else "running"
        else:
            st = "closed"
        print(json.dumps({
            "__host": host,
            "provider": "agy",
            "sessionId": conv_id,
            "title": title or f"AGY {conv_id[:8]}",
            "cwd": "",
            "state": st,
            "updatedAt": int(mtime * 1000),
            "turns": max(1, turns),
            "message": last_msg,
            "tokens": {
                "input": in_tok,
                "cacheRead": cr_tok,
                "cacheWrite": cw_tok,
                "output": out_tok
            }
        }))
    except Exception:
        pass
PYEOF
else
  if [ -d "$HOME/.claude/sessions" ]; then
    for f in "$HOME/.claude/sessions"/*.json; do
      [ -e "$f" ] || continue
      cat "$f" 2>/dev/null | tr -d '\n\r'
      echo ""
    done
  fi
fi