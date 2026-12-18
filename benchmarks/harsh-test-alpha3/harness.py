#!/usr/bin/env python3
"""Alpha.2 harsh test (Neon protocol 8884d6283c7224f7, feasible subset).
Updates for v0.1.0-alpha.2:
- Real per-process peak RSS via os.wait4() ru_maxrss (no cumulative RUSAGE_CHILDREN skew).
- Configurable active live fixture via MH_LIVE_ID (default: jfKfPfyJRdk).
- Multi-audio default-language & DRC format ID checks on 0e3GPea1Tyg.
- Live HLS format download check via explicit `-f <id>` + ffprobe verification.
- Strict `--json` stdout check on `mh download`.
- Bare YouTube ID & schemeless URL normalization verification.
Budget: ~70 live/engine calls, 2s jitter pace."""
import hashlib, json, os, random, statistics, subprocess, sys, time
from pathlib import Path

HOME = Path.home()
ROOT = HOME / "workspace/mediahub-rs/harsh-test-alpha3"
ROOT.mkdir(parents=True, exist_ok=True)
MH = str(HOME / "workspace/mediahub-rs/target/release/mh")
YT = str(HOME / "workspace/bin/yt-dlp")
LIVE_ID = os.environ.get("MH_LIVE_ID", "jfKfPfyJRdk")
_prev = ROOT / "results.json"
R = json.loads(_prev.read_text()) if _prev.exists() else {
    "meta": {
        "started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "protocol": "Neon 8884d6283c7224f7 feasible subset (alpha.2)",
        "live_fixture": LIVE_ID,
    },
    "requests": 0,
    "hard_fails": [],
}
random.seed(42)


def save():
    (ROOT / "results.json").write_text(json.dumps(R, ensure_ascii=False, indent=1))


def _ru_maxrss_mb(rusage):
    # Linux reports ru_maxrss in KiB; macOS reports bytes.
    if sys.platform == "darwin":
        return round(rusage.ru_maxrss / (1024 * 1024), 2)
    return round(rusage.ru_maxrss / 1024.0, 2)


def run(cmd, timeout=180, network=True, env_extra=None):
    if network:
        time.sleep(2 + random.random())
        R["requests"] += 1
    env = dict(os.environ)
    if env_extra:
        env.update(env_extra)
    t0 = time.perf_counter()
    peak_rss_mb = None
    timed = False
    p = subprocess.Popen(
        cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env, cwd=ROOT
    )
    try:
        # Read pipes while process runs, then collect per-process rusage via os.wait4 on POSIX.
        out_b, err_b = p.communicate(timeout=timeout) if not hasattr(os, "wait4") else (None, None)
        if hasattr(os, "wait4"):
            import selectors
            sel = selectors.DefaultSelector()
            sel.register(p.stdout, selectors.EVENT_READ)
            sel.register(p.stderr, selectors.EVENT_READ)
            out_chunks, err_chunks = [], []
            deadline = t0 + timeout
            while sel.get_map():
                rem = deadline - time.perf_counter()
                if rem <= 0:
                    p.kill()
                    timed = True
                    break
                for key, _ in sel.select(timeout=min(0.25, rem)):
                    data = os.read(key.fd, 65536)
                    if not data:
                        sel.unregister(key.fileobj)
                    elif key.fileobj is p.stdout:
                        out_chunks.append(data)
                    else:
                        err_chunks.append(data)
            sel.close()
            p.stdout.close()
            p.stderr.close()
            _, status, rusage = os.wait4(p.pid, 0)
            peak_rss_mb = _ru_maxrss_mb(rusage)
            if timed:
                rc = -999
            elif os.WIFEXITED(status):
                rc = os.WEXITSTATUS(status)
            elif os.WIFSIGNALED(status):
                rc = -os.WTERMSIG(status)
            else:
                rc = -1
            out_b = b"".join(out_chunks)
            err_b = b"".join(err_chunks)
        else:
            rc = p.returncode
        out = out_b.decode("utf-8", "replace")
        err = err_b.decode("utf-8", "replace")
    except subprocess.TimeoutExpired as e:
        p.kill()
        p.wait()
        rc, timed = -999, True
        out = (e.stdout or b"").decode("utf-8", "replace")
        err = (e.stderr or b"").decode("utf-8", "replace")
    return {
        "rc": rc,
        "secs": round(time.perf_counter() - t0, 3),
        "peak_rss_mb": peak_rss_mb,
        "timeout": timed,
        "panic": "panic" in err.lower(),
        "stdout": out,
        "stderr": err[-1200:],
    }


def mh_info(vid):
    r = run([MH, "--json", "info", f"https://www.youtube.com/watch?v={vid}"])
    item, strict = None, False
    try:
        item = json.loads(r["stdout"])["item"]
        strict = True
    except Exception:
        pass
    if r["rc"] == 0 and not strict:
        R["hard_fails"].append(f"stdout pollution on info {vid}")
    if r["panic"]:
        R["hard_fails"].append(f"panic on info {vid}")
    return r, item, strict


def yt_info(vid):
    r = run(
        [
            YT,
            "--no-cache-dir",
            "--no-warnings",
            "-J",
            "--no-playlist",
            f"https://www.youtube.com/watch?v={vid}",
        ]
    )
    try:
        return r, json.loads(r["stdout"])
    except Exception:
        return r, None


FIXTURES = [
    ("first-video", "jNQXAC9IVRw"),
    ("4k60", "aqz-KE-bpKQ"),
    ("hdr", "LXb3EKWsInQ"),
    ("8k", "1La4QzGeaaQ"),
    ("multi-audio", "0e3GPea1Tyg"),
    ("subs-chapters", "aircAruvnKk"),
    ("long-asr", "rfscVS0vtbw"),
    ("standard", "dQw4w9WgXcQ"),
    ("live", LIVE_ID),
    ("short", "KUwRvvyc-n0"),
    ("kids", "XqZsoesa55w"),
    ("age", "Emn143O0H1Y"),
    ("fake", "00000000000"),
]


def phase_fixtures():
    rows = []
    for name, vid in FIXTURES:
        rm, im, strict = mh_info(vid)
        ry, iy = yt_info(vid)
        fm = (im or {}).get("formats") or []
        fy = (iy or {}).get("formats") or []
        it_m = {str(f.get("format_id")) for f in fm}
        it_y = {str(f.get("format_id")) for f in fy}
        audio_langs = sorted(
            {f.get("language") for f in fm if f.get("has_audio") and f.get("language")}
        )
        default_audio_ids = [
            f.get("format_id") for f in fm if f.get("is_default_audio")
        ]
        drc_ids = [f.get("format_id") for f in fm if f.get("is_drc")]
        row = {
            "name": name,
            "id": vid,
            "mh_rc": rm["rc"],
            "mh_secs": rm["secs"],
            "mh_rss_mb": rm["peak_rss_mb"],
            "mh_strict_json": strict,
            "mh_formats": len(fm),
            "mh_hls": sum(1 for f in fm if f.get("is_hls")),
            "mh_max_h": max([f.get("height") or 0 for f in fm], default=0),
            "mh_audio_langs": len(audio_langs),
            "mh_default_audio": len(default_audio_ids),
            "mh_drc": len(drc_ids),
            "mh_subs": len((im or {}).get("subtitles") or []),
            "mh_subs_auto": sum(
                1 for s in (im or {}).get("subtitles") or [] if s.get("is_auto")
            ),
            "mh_chapters": len((im or {}).get("chapters") or []),
            "mh_live": (im or {}).get("is_live"),
            "mh_err": rm["stderr"][-300:] if rm["rc"] else "",
            "yt_rc": ry["rc"],
            "yt_secs": ry["secs"],
            "yt_rss_mb": ry["peak_rss_mb"],
            "yt_formats": len(fy),
            "yt_max_h": max([f.get("height") or 0 for f in fy], default=0),
            "yt_subs": len((iy or {}).get("subtitles") or {}),
            "yt_auto": len((iy or {}).get("automatic_captions") or {}),
            "yt_chapters": len((iy or {}).get("chapters") or []),
            "yt_live_status": (iy or {}).get("live_status"),
            "recall": round(len(it_m & it_y) / len(it_y), 3) if it_y else None,
        }
        rows.append(row)
        R["fixtures"] = rows
        save()
        print(
            name,
            "mh",
            rm["rc"],
            len(fm),
            f"hls{row['mh_hls']}",
            f"langs{row['mh_audio_langs']}",
            f"subs{row['mh_subs']}",
            f"chap{row['mh_chapters']}",
            f"{rm['secs']}s",
            f"rss={rm['peak_rss_mb']}MB",
            "| yt",
            ry["rc"],
            len(fy),
            f"subs{row['yt_subs']}+{row['yt_auto']}",
            f"chap{row['yt_chapters']}",
            "recall",
            row["recall"],
            flush=True,
        )


QUERIES = [
    "الوايلي",
    "el waili",
    "wegz dorak gai",
    "rick astley never gonna",
    "rick astly nevre gona",
]


def phase_search():
    rows = []
    for q in QUERIES:
        rm = run([MH, "--json", "search", "--limit", "10", q])
        ids = []
        try:
            d = json.loads(rm["stdout"])
            ids = [c.get("id") for c in d.get("items") or []]
        except Exception:
            if rm["rc"] == 0:
                R["hard_fails"].append(f"stdout pollution search {q}")
        ry = run(
            [
                YT,
                "--no-cache-dir",
                "--no-warnings",
                "--flat-playlist",
                "-J",
                f"ytsearch10:{q}",
            ]
        )
        yids = []
        try:
            yids = [
                e.get("id") for e in json.loads(ry["stdout"]).get("entries") or []
            ]
        except Exception:
            pass
        vid_m = [i for i in ids if i and not i.startswith("UC")]
        vid_y = [i for i in yids if i and not i.startswith("UC")]
        rows.append(
            {
                "q": q,
                "mh_rc": rm["rc"],
                "mh_secs": rm["secs"],
                "mh_rss_mb": rm["peak_rss_mb"],
                "mh_n": len(ids),
                "mh_videos": len(vid_m),
                "mh_dupes": len(ids) - len(set(ids)),
                "yt_rc": ry["rc"],
                "yt_secs": ry["secs"],
                "yt_rss_mb": ry["peak_rss_mb"],
                "yt_n": len(yids),
                "overlap10": len(set(vid_m) & set(vid_y)),
            }
        )
        R["search"] = rows
        save()
        print(
            "search",
            q,
            len(ids),
            f"{rm['secs']}s",
            "vs",
            len(yids),
            "overlap",
            rows[-1]["overlap10"],
            flush=True,
        )


def probe(path):
    r = subprocess.run(
        [
            "ffprobe",
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            str(path),
        ],
        capture_output=True,
        text=True,
    )
    try:
        d = json.loads(r.stdout)
        return {
            "duration": float(d["format"]["duration"]),
            "streams": [
                (s["codec_type"], s["codec_name"], s.get("height"))
                for s in d["streams"]
            ],
        }
    except Exception:
        return {"error": r.stderr[-200:]}


def phase_download():
    out = ROOT / "dl"
    out.mkdir(exist_ok=True)
    for f in out.iterdir():
        f.unlink()
    r = run(
        [
            MH,
            "--json",
            "download",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "360p",
            "-o",
            str(out),
            "--write-subs",
            "--sub-langs",
            "en",
        ],
        timeout=600,
    )
    dl_json_ok = False
    try:
        parsed = json.loads(r["stdout"])
        dl_json_ok = isinstance(parsed, dict) and bool(parsed.get("file") or parsed.get("path"))
    except Exception:
        if r["rc"] == 0:
            R["hard_fails"].append("stdout pollution on download --json")
    files = {f.name: f.stat().st_size for f in out.iterdir()}
    media = [f for f in out.iterdir() if f.suffix in (".mkv", ".mp4", ".webm")]
    subs = [f for f in out.iterdir() if f.suffix in (".vtt", ".srt")]
    if r["rc"] == 0 and (not media or max(f.stat().st_size for f in media) == 0):
        R["hard_fails"].append("silent corruption: 360p rc0 empty/missing")
    R["download_360_subs"] = {
        "rc": r["rc"],
        "secs": r["secs"],
        "rss_mb": r["peak_rss_mb"],
        "json_ok": dl_json_ok,
        "files": files,
        "probe": probe(max(media, key=lambda f: f.stat().st_size)) if media else None,
        "sub_bytes": subs[0].stat().st_size if subs else 0,
        "sub_head": subs[0].read_text(errors="replace")[:120] if subs else "",
    }
    save()
    print("dl360+subs", R["download_360_subs"]["rc"], "json_ok", dl_json_ok, files, flush=True)
    phase_hls_download()
    phase_resume()


def phase_hls_download():
    # Verify real HLS download via explicit `-f <hls_format_id>` on short fixture.
    _, item, _ = mh_info("jNQXAC9IVRw")
    hls_fmts = [
        f
        for f in (item or {}).get("formats") or []
        if f.get("is_hls") and f.get("has_video")
    ]
    if not hls_fmts:
        R["download_hls"] = {"skipped": "no HLS video format returned"}
        save()
        return
    hls_fmts.sort(key=lambda f: (f.get("height") or 0, f.get("bitrate_bps") or 0))
    chosen = hls_fmts[0]["format_id"]
    out_hls = ROOT / "dl-hls"
    out_hls.mkdir(exist_ok=True)
    for f in out_hls.iterdir():
        f.unlink()
    r = run(
        [
            MH,
            "--json",
            "download",
            "jNQXAC9IVRw",
            "-f",
            str(chosen),
            "-o",
            str(out_hls),
        ],
        timeout=300,
    )
    media = [
        f
        for f in out_hls.iterdir()
        if f.suffix in (".ts", ".mp4", ".mkv", ".webm", ".m4a")
    ]
    R["download_hls"] = {
        "format_id": chosen,
        "rc": r["rc"],
        "secs": r["secs"],
        "rss_mb": r["peak_rss_mb"],
        "files": {f.name: f.stat().st_size for f in out_hls.iterdir()},
        "probe": probe(max(media, key=lambda f: f.stat().st_size)) if media else None,
    }
    if r["rc"] == 0 and (not media or max(f.stat().st_size for f in media) == 0):
        R["hard_fails"].append("silent corruption: hls download empty/missing")
    save()
    print("dl_hls", chosen, R["download_hls"]["rc"], R["download_hls"]["files"], flush=True)


def phase_resume():
    # byte-gated resume: 1080p, kill after meta shows >=2 completed chunks
    out2 = ROOT / "dl-resume"
    out2.mkdir(exist_ok=True)
    for f in out2.iterdir():
        f.unlink()
    cmd = [
        MH,
        "download",
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "1080p",
        "-o",
        str(out2),
    ]
    time.sleep(2)
    R["requests"] += 1
    p = subprocess.Popen(
        cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, cwd=ROOT
    )
    killed, completed = False, 0
    t0 = time.time()
    while time.time() - t0 < 120:
        metas = list(out2.glob("*.part.meta"))
        done = 0
        for m in metas:
            try:  # v1 text format: v1/total/chunk/bits
                lines = m.read_text().splitlines()
                done += lines[3].count("1") if len(lines) > 3 else 0
            except Exception:
                pass
        completed = max(completed, done)
        if done >= 2:
            p.kill()
            killed = True
            break
        if p.poll() is not None:
            break
        time.sleep(0.5)
    p.wait()
    parts = {f.name: f.stat().st_size for f in out2.iterdir()}
    r2 = run(cmd, timeout=900)
    media2 = [f for f in out2.iterdir() if f.suffix in (".mkv", ".mp4", ".webm")]
    res = {
        "killed_byte_gated": killed,
        "completed_chunks_at_kill": completed,
        "parts_after_kill": parts,
        "rerun_rc": r2["rc"],
        "rerun_secs": r2["secs"],
        "rerun_rss_mb": r2["peak_rss_mb"],
    }
    if media2:
        f = max(media2, key=lambda x: x.stat().st_size)
        res.update(
            {
                "file": f.name,
                "bytes": f.stat().st_size,
                "probe": probe(f),
                "sha256": hashlib.sha256(f.read_bytes()).hexdigest()[:16],
            }
        )
        if f.stat().st_size == 0:
            R["hard_fails"].append("silent corruption resume")
    R["resume"] = res
    save()
    print("resume", res, flush=True)


def phase_hostile():
    bad = [
        "",
        "not a url",
        "https://",
        "https://www.youtube.com/watch?v=",
        "https://www.youtube.com/watch?v=!!!",
        "ftp://example.com/x",
        "https://example.com/video",
        "https://www.youtube.com/watch?v=../../etc/passwd",
    ]
    rows = []
    for u in bad:
        r = run([MH, "--json", "info", u], timeout=60, network=False)
        rows.append(
            {
                "input": u,
                "rc": r["rc"],
                "secs": r["secs"],
                "panic": r["panic"],
                "timeout": r["timeout"],
                "err": r["stderr"][-200:],
            }
        )
        if r["panic"]:
            R["hard_fails"].append(f"panic hostile {u!r}")
        if r["timeout"]:
            R["hard_fails"].append(f"hang hostile {u!r}")
    R["hostile"] = rows
    # Normalization acceptance checks (bare 11-char ID + schemeless URL).
    norm_rows = []
    for u in ["dQw4w9WgXcQ", "youtube.com/watch?v=dQw4w9WgXcQ"]:
        r = run([MH, "--json", "info", u], timeout=60, network=True)
        ok_id = None
        try:
            ok_id = json.loads(r["stdout"])["item"]["id"]
        except Exception:
            pass
        norm_rows.append({"input": u, "rc": r["rc"], "secs": r["secs"], "id": ok_id})
    R["normalization"] = norm_rows
    save()
    print(
        "hostile",
        [(x["rc"], x["secs"]) for x in rows],
        "norm",
        norm_rows,
        flush=True,
    )
    off = run(
        [MH, "--json", "info", "https://www.youtube.com/watch?v=dQw4w9WgXcQ"],
        timeout=60,
        network=False,
        env_extra={
            "HTTPS_PROXY": "http://127.0.0.1:1",
            "HTTP_PROXY": "http://127.0.0.1:1",
            "https_proxy": "http://127.0.0.1:1",
            "http_proxy": "http://127.0.0.1:1",
        },
    )
    R["offline"] = {"rc": off["rc"], "secs": off["secs"], "timeout": off["timeout"]}
    save()
    print("offline", R["offline"], flush=True)


def phase_perf_conc():
    cold = {}
    for label, cmd in [("mh", [MH, "--version"]), ("yt", [YT, "--version"])]:
        runs = [run(cmd, network=False, timeout=30) for _ in range(20)]
        ts = [x["secs"] for x in runs]
        rss = [x["peak_rss_mb"] for x in runs if x["peak_rss_mb"] is not None]
        cold[label] = {
            "p50": round(statistics.median(ts), 4),
            "min": min(ts),
            "rss_mb_p50": round(statistics.median(rss), 2) if rss else None,
        }
    R["cold"] = cold
    # concurrency: 3 parallel info, distinct videos
    ids = ["dQw4w9WgXcQ", "aqz-KE-bpKQ", "jNQXAC9IVRw"]
    time.sleep(2)
    R["requests"] += 3
    t0 = time.perf_counter()
    ps = [
        subprocess.Popen(
            [MH, "--json", "info", f"https://www.youtube.com/watch?v={i}"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            cwd=ROOT,
        )
        for i in ids
    ]
    oks = 0
    for p in ps:
        out, _ = p.communicate(timeout=120)
        try:
            json.loads(out)
            oks += p.returncode == 0
        except Exception:
            pass
    R["concurrency3"] = {"ok": oks, "wall_secs": round(time.perf_counter() - t0, 2)}
    # soak: 6 sequential searches
    ok = 0
    ts = []
    for i in range(6):
        r = run([MH, "--json", "search", "--limit", "5", f"lofi beats {i}"])
        ts.append(r["secs"])
        try:
            json.loads(r["stdout"])
            ok += r["rc"] == 0
        except Exception:
            pass
    R["soak6"] = {"ok": ok, "secs": ts}
    save()
    print("cold", cold, "conc", R["concurrency3"], "soak", R["soak6"], flush=True)


if __name__ == "__main__":
    for ph in sys.argv[1:] or ["fixtures", "search", "download", "hostile", "perf_conc"]:
        print("=== PHASE", ph, flush=True)
        globals()["phase_" + ph]()
        save()
    R["meta"]["finished"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    save()
    print("DONE requests=", R["requests"], "hard_fails=", R["hard_fails"])
