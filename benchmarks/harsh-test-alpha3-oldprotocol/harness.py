#!/usr/bin/env python3
import json, os, signal, statistics, subprocess, sys, time
from pathlib import Path

ROOT = Path.home() / "workspace/mediahub-rs/harsh-test-alpha3-oldprotocol"
RAW = ROOT / "raw"; RAW.mkdir(parents=True, exist_ok=True)
MH = str(Path.home() / "workspace/mediahub-rs/target/release/mh")
YT = str(Path.home() / "workspace/bin/yt-dlp")
DENO = str(Path.home() / "workspace/mediahub-plugin-research/toolchains/deno/deno")
PACE = 2.5
_prev = ROOT / "results.json"
results = json.loads(_prev.read_text()) if _prev.exists() else {"meta": {"started": time.strftime("%Y-%m-%dT%H:%M:%S%z")}, "requests": 0, "aborted": None}
bot_streak = 0

def save():
    (ROOT / "results.json").write_text(json.dumps(results, ensure_ascii=False, indent=1))

def run(cmd, timeout=120, env_extra=None, network=True, raw_name=None):
    """Run with wait4 for per-child maxrss. Returns dict."""
    global bot_streak
    if network:
        time.sleep(PACE)
        results["requests"] += 1
    env = dict(os.environ); env.pop("HTTPS_PROXY", None); env.pop("HTTP_PROXY", None)
    if env_extra: env.update(env_extra)
    t0 = time.perf_counter()
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env, cwd=ROOT)
    try:
        out, err = p.communicate(timeout=timeout)
        rc = p.returncode; timed = False
    except subprocess.TimeoutExpired:
        p.kill(); out, err = p.communicate(); rc = -999; timed = True
    dt = time.perf_counter() - t0
    # rusage of children (cumulative max; approximate peak)
    import resource
    rss_kb = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    text_out = out.decode("utf-8", "replace"); text_err = err.decode("utf-8", "replace")
    if raw_name:
        (RAW / (raw_name + ".out")).write_text(text_out)
        (RAW / (raw_name + ".err")).write_text(text_err)
    bot = any(s in text_err for s in ["confirm you’re not a bot", "confirm you're not a bot", "HTTP Error 429", "Too Many Requests"])
    if network and cmd[0] == YT:
        bot_streak = bot_streak + 1 if bot else 0
        if bot_streak >= 2:
            results["aborted"] = "2 consecutive 429/bot-check on yt-dlp arm"
    return {"rc": rc, "secs": round(dt, 3), "timeout": timed, "bot": bot,
            "panic": "panic" in text_err.lower(), "rss_kb_cum": rss_kb,
            "stdout": text_out, "stderr": text_err[-1500:]}

def mh_info(vid, tag):
    r = run([MH, "--json", "--cache-dir", f"/tmp/mhrc-{tag}", "info",
             f"https://www.youtube.com/watch?v={vid}"], raw_name=f"mh-info-{tag}")
    item = None
    try: item = json.loads(r["stdout"])["item"]
    except Exception: pass
    return r, item

def yt_info(vid, tag, deno=False):
    cmd = [YT, "--no-cache-dir", "--no-warnings", "-J", "--no-playlist"]
    if deno: cmd += ["--js-runtimes", f"deno:{DENO}"]
    else: cmd += ["--extractor-args", "youtube:player_client=default"]
    cmd.append(f"https://www.youtube.com/watch?v={vid}")
    r = run(cmd, timeout=180, raw_name=f"yt{'deno' if deno else ''}-info-{tag}")
    info = None
    try: info = json.loads(r["stdout"])
    except Exception: pass
    return r, info

def fmt_stats_mh(item):
    if not item: return {}
    fs = item.get("formats") or []
    return {"count": len(fs), "itags": sorted({str(f.get("format_id")) for f in fs}),
            "max_h": max([f.get("height") or 0 for f in fs], default=0),
            "duration": item.get("duration_secs"), "title": item.get("title"),
            "is_live": item.get("is_live"), "upload_date": item.get("upload_date")}

def fmt_stats_yt(info):
    if not info: return {}
    fs = info.get("formats") or []
    return {"count": len(fs), "itags": sorted({str(f.get("format_id")) for f in fs}),
            "max_h": max([f.get("height") or 0 for f in fs], default=0),
            "duration": info.get("duration"), "title": info.get("title"),
            "is_live": info.get("is_live"), "live_status": info.get("live_status"),
            "subs": len(info.get("subtitles") or {}), "auto_caps": len(info.get("automatic_captions") or {}),
            "chapters": len(info.get("chapters") or [])}

CORPUS = [
    ("standard", "dQw4w9WgXcQ"), ("4k60", "aqz-KE-bpKQ"), ("topic", "dSUTw8uQTqI"),
    ("short-vertical", "KUwRvvyc-n0"), ("verylong-10h", "cdKop6aixVE"),
    ("live-or-replay", "rFZHOHl-L8A"), ("kids", "XqZsoesa55w"),
    ("music", "kJQP7kiw5Fk"), ("age-restricted", "Emn143O0H1Y"),
    ("private-deleted-fake", "00000000000"),
]

def phase_correctness():
    rows = []
    for name, vid in CORPUS:
        if results["aborted"]: break
        rm, im = mh_info(vid, name)
        ry, iy = yt_info(vid, name)
        rd, idn = yt_info(vid, name, deno=True)
        sm, sy, sd = fmt_stats_mh(im), fmt_stats_yt(iy), fmt_stats_yt(idn)
        inter = len(set(sm.get("itags", [])) & set(sy.get("itags", [])))
        row = {"archetype": name, "id": vid,
               "mh": {k: rm[k] for k in ("rc", "secs", "panic", "timeout")}, "mh_stats": sm,
               "mh_err": rm["stderr"][-400:] if rm["rc"] else "",
               "yt": {k: ry[k] for k in ("rc", "secs", "panic", "timeout", "bot")}, "yt_stats": sy,
               "yt_err": ry["stderr"][-400:] if ry["rc"] else "",
               "ytdeno": {k: rd[k] for k in ("rc", "secs", "timeout", "bot")}, "ytdeno_stats": sd,
               "itag_overlap_mh_yt": inter,
               "itag_recall_vs_yt": round(inter / len(sy["itags"]), 3) if sy.get("itags") else None,
               "duration_delta": (abs((sm.get("duration") or 0) - (sy.get("duration") or 0))
                                  if sm.get("duration") and sy.get("duration") else None)}
        rows.append(row); results["correctness"] = rows; save()
        print(name, "mh", rm["rc"], sm.get("count"), f"{rm['secs']}s",
              "| yt", ry["rc"], sy.get("count"), f"{ry['secs']}s",
              "| deno", rd["rc"], sd.get("count"), f"{rd['secs']}s", flush=True)

QUERIES = ["الوايلي", "ويجز", "كايروكي", "el waili", "wegz dorak gai", "marwan pablo",
           "rick astley never gonna", "lofi hip hop radio", "rick astly nevre gona"]

def phase_search():
    rows = []
    for i, q in enumerate(QUERIES):
        if results["aborted"]: break
        rm = run([MH, "--json", "--cache-dir", f"/tmp/mhrs-{i}", "search", "--limit", "10", q],
                 raw_name=f"mh-search-{i}")
        mh_ids = []
        try:
            d = json.loads(rm["stdout"])
            cards = d.get("cards") or d.get("items") or d.get("results") or (d if isinstance(d, list) else [])
            mh_ids = [c.get("id") or c.get("video_id") for c in cards]
        except Exception as e:
            rm["parse_err"] = str(e)
        ry = run([YT, "--no-cache-dir", "--no-warnings", "--flat-playlist", "-J",
                  f"ytsearch10:{q}"], timeout=180, raw_name=f"yt-search-{i}")
        yt_ids = []
        try:
            d = json.loads(ry["stdout"])
            yt_ids = [e.get("id") for e in (d.get("entries") or [])]
        except Exception as e:
            ry["parse_err"] = str(e)
        rows.append({"query": q, "mh_rc": rm["rc"], "mh_secs": rm["secs"], "mh_ids": mh_ids,
                     "mh_dupes": len(mh_ids) - len(set(mh_ids)),
                     "yt_rc": ry["rc"], "yt_secs": ry["secs"], "yt_ids": yt_ids,
                     "yt_dupes": len(yt_ids) - len(set(yt_ids)),
                     "overlap10": len(set(mh_ids) & set(yt_ids))})
        results["search"] = rows; save()
        print("search", q, len(mh_ids), f"{rm['secs']}s", "vs", len(yt_ids), f"{ry['secs']}s",
              "overlap", rows[-1]["overlap10"], flush=True)

def pct(vals, p):
    if not vals: return None
    s = sorted(vals); k = max(0, min(len(s) - 1, int(round(p / 100 * (len(s) - 1)))))
    return round(s[k], 3)

def phase_perf():
    cold = {}
    for label, cmd in [("mh", [MH, "--version"]), ("yt", [YT, "--version"])]:
        ts = []
        for _ in range(20):
            r = run(cmd, network=False, timeout=30); ts.append(r["secs"])
        cold[label] = {"p50": pct(ts, 50), "p95": pct(ts, 95), "min": min(ts), "all": ts}
        print("cold", label, cold[label]["p50"], cold[label]["p95"], flush=True)
    results["cold_start"] = cold; save()
    # 20 distinct IDs: corpus playable + search ids
    ids = [v for n, v in CORPUS if n not in ("private-deleted-fake", "age-restricted")]
    for row in results.get("search", []):
        for vid in row["mh_ids"] + row["yt_ids"]:
            if vid and vid not in ids: ids.append(vid)
    ids = ids[:20]
    lat = {"mh": [], "yt": []}; ok = {"mh": 0, "yt": 0}; rss = {}
    for i, vid in enumerate(ids):
        if results["aborted"]: break
        rm, im = mh_info(vid, f"perf{i}")
        ry, iy = yt_info(vid, f"perf{i}")
        lat["mh"].append(rm["secs"]); lat["yt"].append(ry["secs"])
        ok["mh"] += rm["rc"] == 0; ok["yt"] += ry["rc"] == 0
        rss = {"mh_rss_kb_cum": rm["rss_kb_cum"], "yt_rss_kb_cum": ry["rss_kb_cum"]}
        print("perf", i, vid, rm["secs"], ry["secs"], flush=True)
    results["perf_info"] = {"ids": ids, "mh": {"p50": pct(lat["mh"], 50), "p95": pct(lat["mh"], 95), "ok": ok["mh"], "all": lat["mh"]},
                            "yt": {"p50": pct(lat["yt"], 50), "p95": pct(lat["yt"], 95), "ok": ok["yt"], "all": lat["yt"]}, "rss": rss,
                            "binary_bytes": {"mh": os.path.getsize(MH), "yt": os.path.getsize(YT)}}
    save()

def ffprobe(path):
    r = subprocess.run(["ffprobe", "-v", "quiet", "-print_format", "json",
                        "-show_format", "-show_streams", str(path)],
                       capture_output=True, text=True)
    try:
        d = json.loads(r.stdout)
        return {"duration": float(d["format"]["duration"]),
                "streams": [(s["codec_type"], s["codec_name"], s.get("height")) for s in d["streams"]]}
    except Exception:
        return {"error": r.stderr[-300:]}

def phase_download():
    dl = {}
    for arm in ("mh", "yt"):
        outdir = ROOT / f"dl-{arm}"; outdir.mkdir(exist_ok=True)
        for f in outdir.iterdir(): f.unlink()
        if arm == "mh":
            cmd = [MH, "--cache-dir", "/tmp/mhrdl", "download",
                   "https://www.youtube.com/watch?v=dQw4w9WgXcQ", "360p", "-o", str(outdir)]
        else:
            cmd = [YT, "--no-cache-dir", "--no-warnings", "-f", "bv*[height<=360]+ba/b[height<=360]",
                   "--merge-output-format", "mkv", "-o", str(outdir / "%(id)s.%(ext)s"),
                   "https://www.youtube.com/watch?v=dQw4w9WgXcQ"]
        r = run(cmd, timeout=600, raw_name=f"dl-{arm}")
        files = [f for f in outdir.iterdir() if f.suffix not in (".part", ".ytdl")]
        info = {"rc": r["rc"], "secs": r["secs"], "err_tail": r["stderr"][-400:]}
        if files:
            f = max(files, key=lambda x: x.stat().st_size)
            info.update({"file": f.name, "bytes": f.stat().st_size,
                         "mib_s": round(f.stat().st_size / 1048576 / r["secs"], 2),
                         "probe": ffprobe(f)})
        dl[arm] = info; results["download"] = dl; save()
        print("download", arm, info, flush=True)
    # resume: mh 1080p kill mid, rerun
    outdir = ROOT / "dl-resume"; outdir.mkdir(exist_ok=True)
    for f in outdir.iterdir(): f.unlink()
    cmd = [MH, "--cache-dir", "/tmp/mhrdl2", "download",
           "https://www.youtube.com/watch?v=dQw4w9WgXcQ", "1080p", "-o", str(outdir)]
    time.sleep(PACE); results["requests"] += 1
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, cwd=ROOT)
    time.sleep(4); p.kill(); out1 = p.communicate()[0].decode("utf-8", "replace")
    parts = [(f.name, f.stat().st_size) for f in outdir.iterdir()]
    r2 = run(cmd, timeout=600, raw_name="dl-resume2")
    files = [f for f in outdir.iterdir() if f.suffix not in (".part", ".ytdl")]
    res = {"killed_after_s": 4, "parts_after_kill": parts, "rerun_rc": r2["rc"],
           "rerun_secs": r2["secs"], "out_tail": out1[-300:]}
    if files:
        f = max(files, key=lambda x: x.stat().st_size)
        res.update({"file": f.name, "bytes": f.stat().st_size, "probe": ffprobe(f)})
    dl["mh_resume"] = res; results["download"] = dl; save()
    print("resume", res, flush=True)

def phase_robust():
    bad = ["", "not a url", "https://", "https://www.youtube.com/watch?v=",
           "https://www.youtube.com/watch?v=!!!", "ftp://example.com/x",
           "https://example.com/video", "youtube.com/watch?v=dQw4w9WgXcQ"]
    rows = []
    for i, u in enumerate(bad):
        rm = run([MH, "--json", "--cache-dir", f"/tmp/mhrb-{i}", "info", u], timeout=60,
                 raw_name=f"mh-bad-{i}")
        ry = run([YT, "--no-cache-dir", "--no-warnings", "-J", "--no-playlist", u],
                 timeout=60, raw_name=f"yt-bad-{i}")
        rows.append({"input": u, "mh_rc": rm["rc"], "mh_secs": rm["secs"], "mh_panic": rm["panic"],
                     "mh_err": rm["stderr"][-250:], "yt_rc": ry["rc"], "yt_secs": ry["secs"],
                     "yt_panic": ry["panic"], "yt_err": ry["stderr"][-250:]})
        print("bad", repr(u), rm["rc"], rm["secs"], "|", ry["rc"], ry["secs"], flush=True)
    results["malformed"] = rows; save()
    off = {}
    for arm, cmd in [("mh", [MH, "--json", "--cache-dir", "/tmp/mhroff", "info",
                             "https://www.youtube.com/watch?v=dQw4w9WgXcQ"]),
                     ("yt", [YT, "--no-cache-dir", "--no-warnings", "-J",
                             "https://www.youtube.com/watch?v=dQw4w9WgXcQ"])]:
        r = run(cmd, timeout=60, env_extra={"HTTPS_PROXY": "http://127.0.0.1:1",
                                            "HTTP_PROXY": "http://127.0.0.1:1"},
                raw_name=f"{arm}-offline")
        off[arm] = {"rc": r["rc"], "secs": r["secs"], "timeout": r["timeout"],
                    "panic": r["panic"], "err": r["stderr"][-400:]}
        print("offline", arm, off[arm], flush=True)
    results["offline"] = off; save()
    # cancellation SIGINT during mh download
    outdir = ROOT / "dl-cancel"; outdir.mkdir(exist_ok=True)
    for f in outdir.iterdir(): f.unlink()
    time.sleep(PACE); results["requests"] += 1
    p = subprocess.Popen([MH, "--cache-dir", "/tmp/mhrdl3", "download",
                          "https://www.youtube.com/watch?v=dQw4w9WgXcQ", "1080p",
                          "-o", str(outdir)], stdout=subprocess.PIPE,
                         stderr=subprocess.STDOUT, cwd=ROOT)
    time.sleep(3); p.send_signal(signal.SIGINT)
    try: out = p.communicate(timeout=15)[0].decode("utf-8", "replace"); rc = p.returncode
    except subprocess.TimeoutExpired:
        p.kill(); out = p.communicate()[0].decode("utf-8", "replace"); rc = "hang>15s"
    results["cancel"] = {"rc": rc, "parts": [(f.name, f.stat().st_size) for f in outdir.iterdir()],
                         "out_tail": out[-400:]}
    print("cancel", results["cancel"], flush=True); save()

if __name__ == "__main__":
    phases = sys.argv[1:] or ["correctness", "search", "perf", "download", "robust"]
    for ph in phases:
        print("=== PHASE", ph, flush=True)
        globals()["phase_" + ph]()
        save()
    results["meta"]["finished"] = time.strftime("%Y-%m-%dT%H:%M:%S%z")
    save(); print("DONE requests=", results["requests"], "aborted=", results["aborted"])
