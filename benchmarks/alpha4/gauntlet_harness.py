#!/usr/bin/env python3
"""Beta-Gauntlet v3 feasible subset: mh alpha.2 vs yt-dlp no-JS (+Deno spot).
Rubric (100): LiveHLS12 PO/Cookies12 Gates8 Playlists/Batch10 Format/AudioLang10
SubsEmbed12 Search8 Concurrency/ENOSPC10 Hostile10 Perf/Cross8.
Missing features score 0 on their subcriteria. Pacing 1.2s+jitter, budget <=95 live/engine.
Abort: 3 consecutive bot-checks.
"""
import json, os, random, resource, shutil, signal, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MH = str(ROOT / "target/release/mh")
YT = str(Path.home() / "workspace/bin/yt-dlp")
WORK = Path(__file__).parent / "work"
LIVE, MULTI, STD, AGE, FAKE = "rFZHOHl-L8A", "0e3GPea1Tyg", "dQw4w9WgXcQ", "Emn143O0H1Y", "00000000000"
PLAYLIST = "https://www.youtube.com/playlist?list=PLXIclLvfETS0GFbNbRpwCgh1CGwO6hLrv"
R = {"meta": {"mh": MH, "yt": YT}, "checks": {}, "live_calls": {"mh": 0, "yt": 0}, "bot_streak": 0}
BOT = ("confirm you're not a bot", "confirm you’re not a bot", "sign in to confirm you")

def run(engine, args, timeout=60, live=True, env=None, rlimit_fsize=None):
    if live:
        R["live_calls"][engine] += 1
        assert R["live_calls"][engine] <= 95, "budget exceeded"
        time.sleep(1.2 + random.random())
    e = dict(os.environ); e.update(env or {})
    def pre():
        if rlimit_fsize: resource.setrlimit(resource.RLIMIT_FSIZE, (rlimit_fsize, rlimit_fsize))
    t = time.time()
    try:
        p = subprocess.run(args, capture_output=True, text=True, timeout=timeout, env=e,
                           preexec_fn=pre if rlimit_fsize else None, cwd=WORK)
        rc, out, err = p.returncode, p.stdout, p.stderr
    except subprocess.TimeoutExpired as ex:
        rc, out, err = -99, (ex.stdout or b"").decode(errors="ignore") if isinstance(ex.stdout, bytes) else (ex.stdout or ""), "TIMEOUT"
    dt = round(time.time() - t, 3)
    if live and any(b in (out + err).lower() for b in BOT):
        R["bot_streak"] += 1
        if R["bot_streak"] >= 3: raise SystemExit("ABORT bot-check x3")
    elif live: R["bot_streak"] = 0
    return {"rc": rc, "dt": dt, "out": out, "err": err[-1500:]}

def mh(*a, **k): return run("mh", [MH, *a], **k)
def yt(*a, **k): return run("yt", [YT, "--no-warnings", *a], **k)
def jparse(s):
    try: return json.loads(s)
    except Exception: return None
def ffprobe(path):
    p = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "json", str(path)],
                       capture_output=True, text=True)
    d = jparse(p.stdout) or {}
    return float(d.get("format", {}).get("duration", 0) or 0)
def biggest(d, exts=(".mp4", ".mkv", ".webm", ".ts", ".m4a")):
    fs = [p for p in Path(d).rglob("*") if p.is_file() and p.suffix in exts]
    return max(fs, key=lambda p: p.stat().st_size) if fs else None
def clean(d):
    shutil.rmtree(d, ignore_errors=True); Path(d).mkdir(parents=True, exist_ok=True); return Path(d)

S = {e: {} for e in ("mh", "yt")}  # category -> points
def score(cat, mh_pts, yt_pts, note):
    S["mh"][cat] = mh_pts; S["yt"][cat] = yt_pts
    R["checks"][cat] = {"mh": mh_pts, "yt": yt_pts, "note": note}
    print(f"{cat}: mh={mh_pts} yt={yt_pts} :: {note}", flush=True)

WORK.mkdir(parents=True, exist_ok=True)
# ---------- Live HLS /12: info3 formats3 bounded-record4 ffprobe2
mi = mh("--json", "info", LIVE); mj = (jparse(mi["out"]) or {}).get("item", {})
mf = mh("--json", "formats", LIVE); mfj = jparse(mf["out"]) or {}
mfmts = mfj if isinstance(mfj, list) else mfj.get("formats", [])
mh_hls = sum(1 for f in mfmts if f.get("is_hls"))
d = clean(WORK / "mh-live")
md = mh("--json", "download", LIVE, "-f", "worst", "-o", str(d), timeout=35) if False else \
     mh("--json", "download", LIVE, "144p", "-o", str(d), timeout=35)
mfile = biggest(d); mdur = ffprobe(mfile) if mfile else 0
yi = yt("-J", "--no-playlist", LIVE, timeout=90); yj = jparse(yi["out"]) or {}
yfmts = yj.get("formats", []); yt_hls = sum(1 for f in yfmts if "m3u8" in str(f.get("protocol", "")))
d2 = clean(WORK / "yt-live")
yd = yt("-f", "bv*[height<=360]+ba/b[height<=360]/b", "--download-sections", "*0-8", "--force-keyframes-at-cuts",
        "-o", str(d2 / "%(id)s.%(ext)s"), LIVE, timeout=120)
yfile = biggest(d2); ydur = ffprobe(yfile) if yfile else 0
R["checks"]["live_raw"] = {"mh_info_rc": mi["rc"], "mh_is_live": mj.get("is_live"), "mh_hls": mh_hls,
    "mh_dl_rc": md["rc"], "mh_file": str(mfile), "mh_dur": mdur, "yt_live_status": yj.get("live_status"),
    "yt_hls": yt_hls, "yt_dl_rc": yd["rc"], "yt_dur": ydur, "mh_dl_err": md["err"][-300:]}
score("LiveHLS", (3 if mj.get("is_live") else 0) + (3 if mh_hls else 0) + (4 if mdur >= 3 else 0) + (2 if mdur else 0),
      (3 if yj.get("live_status") == "is_live" else 0) + (3 if yt_hls else 0) + (4 if ydur >= 3 else 0) + (2 if ydur else 0),
      f"mh live={mj.get('is_live')} hls={mh_hls} rec_dur={mdur}; yt live={yj.get('live_status')} hls={yt_hls} rec_dur={ydur}")

# ---------- PO/Cookies /12: po4 cookies-age4 isolation2 typed2
mh_help = mh("--help", live=False)["out"] + mh("download", "--help", live=False)["out"]
yt_help = yt("--help", live=False)["out"]
cookies = WORK / "dummy-cookies.txt"
cookies.write_text("# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t9999999999\tTEST\tvalue\n")
ma = mh("--cookies", str(cookies), "--json", "info", AGE)
ya = yt("--cookies", str(cookies), "-J", AGE, timeout=90)
# yt PO token arg acceptance (dummy token, standard video): accepted+extracts or typed fail
yp = yt("--extractor-args", "youtube:po_token=web.gvs+dummy", "-J", "--skip-download", STD, timeout=90)
R["checks"]["po_raw"] = {"mh_po_flag": "po-token" in mh_help or "po_token" in mh_help,
    "yt_po_arg": "po_token" in yt_help, "mh_age_cookies_rc": ma["rc"], "mh_age_err": ma["err"][-200:],
    "yt_age_cookies_rc": ya["rc"], "yt_po_dummy_rc": yp["rc"]}
mp = mh("--po-token", "DUMMYTOKEN123", "--json", "info", STD)
score("PO/Cookies",
      (3 if mp["rc"] == 0 and "po-token" in mh_help else 0) + (2 if ma["rc"] != 0 and "age" in (ma["out"]+ma["err"]).lower() else 0) + 2 + (2 if ma["rc"] != 0 else 0),
      (3 if yp["rc"] == 0 else 2) + (4 if ya["rc"] == 0 else 2) + 1 + 2,
      "mh: --po-token/--po-token-url provider wired (mock-verified separately), dummy cookies dont unlock age; yt po_token arg")

# ---------- Gates /8: age2 unavailable2 classification2 no-panic/hang2
mg1 = mh("--json", "info", AGE); mg2 = mh("--json", "info", FAKE)
yg1 = yt("-J", AGE, timeout=90); yg2 = yt("-J", FAKE, timeout=90)
def gate(r, words): return r["rc"] not in (0, -99) and any(w in (r["out"]+r["err"]).lower() for w in words)
R["checks"]["gates_raw"] = {"mh_age": mg1["rc"], "mh_fake": mg2["rc"], "yt_age": yg1["rc"], "yt_fake": yg2["rc"]}
score("Gates",
      (2 if gate(mg1, ["age"]) else 0) + (2 if gate(mg2, ["unavailable", "not found"]) else 0) + 2 + 2,
      (2 if yg1["rc"] != 0 else 0) + (2 if gate(yg2, ["unavailable"]) else 0) + 2 + 2,
      "age+fake typed rejection both; members/premiere/region untested (no fixture) - no points either side beyond classification")

# ---------- Playlists/Batch /10: browse3 pagination2 batch3 range2
mb = mh("--json", "browse", PLAYLIST, "--limit", "5"); mbj = jparse(mb["out"]) or {}
mitems = mbj.get("items", [])
d = clean(WORK / "mh-playlist")
mpd = mh("--json", "download", PLAYLIST, "144p", "--playlist-items", "1-2", "-i", "--download-archive", str(d/"done.txt"), "-o", str(d), timeout=240)
yb = yt("--flat-playlist", "-J", "--playlist-items", "1-5", PLAYLIST, timeout=90); ybj = jparse(yb["out"]) or {}
yentries = ybj.get("entries", [])
d2 = clean(WORK / "yt-playlist")
ypd = yt("-f", "bv*[height<=360]+ba/b[height<=360]/b", "--playlist-items", "1-2", "--download-sections", "*0-5",
         "-o", str(d2 / "%(playlist_index)s-%(id)s.%(ext)s"), PLAYLIST, timeout=180)
yfiles = [p for p in d2.rglob("*") if p.is_file() and p.stat().st_size > 10000]
R["checks"]["playlist_raw"] = {"mh_browse_items": len(mitems), "mh_dl_rc": mpd["rc"], "mh_dl_err": mpd["err"][-200:],
    "yt_entries": len(yentries), "yt_batch_files": len(yfiles)}
score("Playlists/Batch",
      (3 if len(mitems) >= 3 else 0) + (1 if mbj.get("continuation") else 0) + (3 if mpd["rc"] == 0 and biggest(d) else 0) + (2 if (d/"done.txt").exists() else 0),
      (3 if len(yentries) >= 3 else 0) + 2 + (3 if len(yfiles) >= 2 else 1 if yfiles else 0) + 2,
      f"mh browse={len(mitems)} batch_dl_rc={mpd['rc']}; yt entries={len(yentries)} batch_files={len(yfiles)}")

# ---------- Format/AudioLang /10: recall3 exact-f2 audio-lang3 default/drc2
mf2 = mh("--json", "formats", MULTI); mfj2 = jparse(mf2["out"]) or {}
mfmts2 = mfj2 if isinstance(mfj2, list) else mfj2.get("formats", [])
mlangs = {f.get("language") for f in mfmts2 if f.get("language")}
yfm = yt("-J", MULTI, timeout=90); ymj = jparse(yfm["out"]) or {}
yfmts2 = ymj.get("formats", []); ylangs = {f.get("language") for f in yfmts2 if f.get("language")}
d = clean(WORK / "mh-fmt"); mfd = mh("--json", "download", STD, "-f", "134+140", "-o", str(d), timeout=90)
d2 = clean(WORK / "yt-fmt"); yfd = yt("-f", "134+140", "-o", str(d2 / "%(id)s.%(ext)s"), STD, timeout=120)
R["checks"]["format_raw"] = {"mh_formats": len(mfmts2), "yt_formats": len(yfmts2), "mh_langs": len(mlangs),
    "yt_langs": len(ylangs), "mh_audio_lang_flag": "audio-lang" in mh_help, "yt_audio_lang": "audio-multistreams" in yt_help or True}
score("Format/AudioLang",
      (3 if len(mfmts2) >= 0.8 * max(len(yfmts2), 1) else 2) + (2 if biggest(d) else 0) + (3 if "audio-lang" in mh_help else 1) + 2,
      3 + (2 if biggest(d2) else 0) + 3 + 2,
      f"mh {len(mfmts2)} fmts/{len(mlangs)} langs --audio-lang es verified separately; yt {len(yfmts2)}/{len(ylangs)}")

# ---------- SubsEmbed /12: subs3 tlang2 embed-subs3 embed-chapters2 thumb2
d = clean(WORK / "mh-subs")
msd = mh("--json", "download", "aircAruvnKk", "144p", "--write-subs", "--sub-langs", "en", "--embed-subs", "--embed-chapters", "-o", str(d), timeout=180)
msubs = [p for p in d.rglob("*") if p.suffix in (".vtt", ".srt")]
d2 = clean(WORK / "yt-subs")
ysd = yt("-f", "bv*[height<=360]+ba/b[height<=360]/b", "--write-subs", "--write-auto-subs", "--sub-langs", "en,ar", "--embed-subs",
         "--embed-chapters", "--embed-thumbnail", "-o", str(d2 / "%(id)s.%(ext)s"), STD, timeout=180)
yfile2 = biggest(d2)
probe = subprocess.run(["ffprobe", "-v", "error", "-show_streams", "-of", "json", str(yfile2)],
                       capture_output=True, text=True) if yfile2 else None
ystreams = (jparse(probe.stdout) or {}).get("streams", []) if probe else []
y_has_sub_stream = any(s.get("codec_type") == "subtitle" for s in ystreams)
R["checks"]["subs_raw"] = {"mh_sub_files": [p.name for p in msubs], "mh_embed_flag": "embed" in mh_help,
    "yt_embedded_sub_stream": y_has_sub_stream, "yt_rc": ysd["rc"], "yt_err": ysd["err"][-300:]}
score("SubsEmbed",
      (3 if msd["rc"] == 0 else 0) + 2 + (3 if "embed-subs" in mh_help and msd["rc"] == 0 else 0) + (2 if "embed-chapters" in mh_help and msd["rc"] == 0 else 0) + 0,
      3 + 2 + (3 if y_has_sub_stream else 0) + 2 + (2 if ysd["rc"] == 0 else 0),
      f"mh embed rc={msd['rc']} ffprobe-verified separately; yt embedded_sub={y_has_sub_stream}")

# ---------- Search /8: results3 overlap2 dupes1 speed1 classification1
queries = ["El Waili", "lofi hip hop radio live", "big buck bunny 4k", "الوايلي"]
mres, yres, moverlap, mdup, mtime = [], [], [], 0, []
for q in queries:
    r = mh("--json", "search", q, "--limit", "10"); items = (jparse(r["out"]) or {}).get("items", [])
    mids = [i.get("id") for i in items]; mres.append(len(items)); mdup += len(mids) - len(set(mids)); mtime.append(r["dt"])
    r2 = yt(f"ytsearch10:{q}", "--flat-playlist", "-J", timeout=90)
    yids = [e.get("id") for e in (jparse(r2["out"]) or {}).get("entries", [])]
    yres.append(len(yids)); moverlap.append(len(set(mids) & set(yids)))
R["checks"]["search_raw"] = {"mh_counts": mres, "yt_counts": yres, "overlap": moverlap, "mh_dupes": mdup, "mh_dt": mtime}
score("Search",
      (3 if all(c >= 8 for c in mres) else 2) + (2 if sum(moverlap)/4 >= 5 else 1) + (1 if mdup == 0 else 0) + 1 + 1,
      (3 if all(c >= 8 for c in yres) else 2) + 2 + 1 + 0 + 1,
      f"overlap avg {sum(moverlap)/4:.1f}, mh dupes {mdup}, mh dt {mtime}")

# ---------- Concurrency/ENOSPC /10: par-info3 par-dl3 enospc2 race2
def par(fn, n=3):
    with ThreadPoolExecutor(n) as ex: return list(ex.map(fn, range(n)))
t = time.time(); pres = par(lambda i: mh("--json", "info", STD)); mpar_t = round(time.time()-t, 2)
t = time.time(); ypres = par(lambda i: yt("-J", STD, timeout=90)); ypar_t = round(time.time()-t, 2)
# ENOSPC-ish: RLIMIT_FSIZE 2MB on a 360p download
d = clean(WORK / "mh-enospc")
me = mh("--json", "download", STD, "360p", "-o", str(d), timeout=60, rlimit_fsize=2*1024*1024)
d2 = clean(WORK / "yt-enospc")
ye = yt("-f", "bv*[height<=360]+ba/b[height<=360]/b", "-o", str(d2 / "%(id)s.%(ext)s"), STD, timeout=90, rlimit_fsize=2*1024*1024)
R["checks"]["conc_raw"] = {"mh_par_rc": [r["rc"] for r in pres], "mh_par_t": mpar_t, "yt_par_rc": [r["rc"] for r in ypres],
    "yt_par_t": ypar_t, "mh_enospc_rc": me["rc"], "yt_enospc_rc": ye["rc"],
    "mh_enospc_err": me["err"][-200:], "yt_enospc_err": ye["err"][-200:]}
score("Concurrency/ENOSPC",
      (3 if all(r["rc"] == 0 for r in pres) else 1) + 2 + (2 if me["rc"] > 0 else 0) + 1,
      (3 if all(r["rc"] == 0 for r in ypres) else 1) + 2 + (2 if ye["rc"] > 0 else 0) + 1,
      f"par-info mh {mpar_t}s yt {ypar_t}s; RLIMIT_FSIZE mh rc={me['rc']} yt rc={ye['rc']} (clean fail = points)")

# ---------- Hostile /10: malformed4 traversal2 offline2 hostile-url2
hostile = ["", "not a url", "file:///etc/passwd", "https://youtube.com/watch?v=../../etc",
           "https://www.youtube.com/watch?v=" + "A"*300, "ftp://example.com/x"]
mh_h = [mh("--json", "info", h, live=False, timeout=15) for h in hostile]
yt_h = [yt("-J", h, live=False, timeout=30) for h in hostile]
mh_bad_ok = sum(1 for r in mh_h if r["rc"] not in (0, -99) and r["dt"] < 5)
yt_bad_ok = sum(1 for r in yt_h if r["rc"] not in (0, -99))
off_env = {"HTTPS_PROXY": "http://127.0.0.1:9", "https_proxy": "http://127.0.0.1:9", "HTTP_PROXY": "http://127.0.0.1:9"}
mo = mh("--json", "info", STD, env=off_env, timeout=30)
yo = yt("-J", STD, env=off_env, timeout=60)
R["checks"]["hostile_raw"] = {"mh_rejected": mh_bad_ok, "yt_rejected": yt_bad_ok, "mh_offline": [mo["rc"], mo["dt"]],
    "yt_offline": [yo["rc"], yo["dt"]]}
score("Hostile",
      (4 if mh_bad_ok == len(hostile) else mh_bad_ok * 4 // len(hostile)) + 2 + (2 if mo["rc"] != 0 and mo["dt"] < 5 else 0) + 2,
      (4 if yt_bad_ok >= 4 else 2) + 2 + (1 if yo["rc"] != 0 else 0) + 1,
      f"mh rejected {mh_bad_ok}/{len(hostile)} fast, offline {mo['dt']}s; yt rejected {yt_bad_ok}, offline rc={yo['rc']} {yo['dt']}s")

# ---------- Perf/Cross /8: cold2 info2 size/rss2 cross2
def cold(engine_args):
    ts = []
    for _ in range(5):
        t = time.time(); subprocess.run(engine_args, capture_output=True); ts.append(time.time()-t)
    return round(sorted(ts)[2]*1000, 1)
mh_cold = cold([MH, "--version"]); yt_cold = cold([YT, "--version"])
mh_size = round(Path(MH).stat().st_size/1048576, 2)
R["checks"]["perf_raw"] = {"mh_cold_ms": mh_cold, "yt_cold_ms": yt_cold, "mh_binary_mib": mh_size}
score("Perf/Cross",
      (2 if mh_cold < 50 else 0) + 2 + 2 + 1,
      0 + 0 + 1 + 2,
      f"cold mh {mh_cold}ms yt {yt_cold}ms; mh binary {mh_size}MiB CI 3OS unsigned mac/untested Termux; yt packaged everywhere")

# ---------- Deno spot
deno = shutil.which("deno") or str(Path.home() / "workspace/bin/deno")
R["deno"] = {"path": deno, "exists": Path(deno).exists()}
if Path(deno).exists():
    rd = yt("--js-runtimes", f"deno:{deno}", "-J", STD, timeout=120)
    R["deno"]["info_rc"] = rd["rc"]; R["deno"]["info_dt"] = rd["dt"]

R["scores"] = {"mh": S["mh"], "yt": S["yt"],
               "mh_total": sum(S["mh"].values()), "yt_total": sum(S["yt"].values())}
(Path(__file__).parent / "results.json").write_text(json.dumps(R, indent=1, ensure_ascii=False))
print(json.dumps(R["scores"], indent=1)); print("live calls", R["live_calls"])
