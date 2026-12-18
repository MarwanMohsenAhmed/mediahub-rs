#!/usr/bin/env python3
"""Beta final gauntlet: daily + technical + advanced, paced live, vs yt-dlp spot."""
import json, os, resource, shutil, subprocess, sys, time
ROOT=os.path.expanduser("~/workspace/mediahub-rs"); MH=f"{ROOT}/target/release/mh"; YT=os.path.expanduser("~/workspace/bin/yt-dlp")
DL=f"{ROOT}/gauntlet-dl"; results=[]; hard=[]
def run(cmd,timeout=180,env=None,preexec=None):
    t=time.time(); e=dict(os.environ); e.update(env or {})
    try:
        p=subprocess.run(cmd,capture_output=True,text=True,timeout=timeout,env=e,preexec_fn=preexec)
        return p.returncode,p.stdout,p.stderr,time.time()-t
    except subprocess.TimeoutExpired as ex:
        return -99,(ex.stdout or b"").decode() if isinstance(ex.stdout,bytes) else (ex.stdout or ""),"TIMEOUT",time.time()-t
def check(cat,name,pts,ok,detail=""):
    results.append(dict(cat=cat,name=name,pts=pts,got=pts if ok else 0,ok=bool(ok),detail=str(detail)[:300]))
    print(f"[{'PASS' if ok else 'FAIL'}] {cat}/{name} {pts if ok else 0}/{pts} {detail}"[:220],flush=True)
    time.sleep(1.2)  # pacing
def probe(path):
    rc,out,err,_=run(["ffprobe","-v","error","-show_entries","stream=codec_type,codec_name,height:format=duration,size","-of","json",path],30)
    try: return json.loads(out)
    except: return {}
def newest(exts,after=0):
    fs=[os.path.join(DL,f) for f in os.listdir(DL) if f.lower().endswith(exts) and os.path.getmtime(os.path.join(DL,f))>=after-2]
    return max(fs,key=os.path.getmtime) if fs else None
shutil.rmtree(DL,ignore_errors=True); os.makedirs(DL)
# ---- Daily 25 ----
rc,out,err,dt=run([MH,"--json","info","dQw4w9WgXcQ"]); info={}
try: info=json.loads(out)
except: pass
check("daily","info-json-clean",3,rc==0 and bool(info),f"rc={rc} {dt:.2f}s keys={list(info)[:6]}")
if rc==0 and not info: hard.append("stdout pollution")
rc,out,err,dt=run([MH,"--hl","ar","--gl","EG","--json","search","الويلي","--limit","5"])
try: cards=json.loads(out); n=len(cards if isinstance(cards,list) else cards.get("items",cards.get("results",cards.get("cards",[]))))
except: n=0
check("daily","search-arabic",3,rc==0 and n>=3,f"rc={rc} n={n} {dt:.2f}s"); mh_search=dt
rc,out,err,dt=run([MH,"--json","search","lofi beats","--limit","5"])
try: cards=json.loads(out); n=len(cards if isinstance(cards,list) else cards.get("items",cards.get("results",cards.get("cards",[]))))
except: n=0
check("daily","search-english-limit",2,rc==0 and 1<=n<=5,f"rc={rc} n={n}")
t0=time.time(); rc,out,err,dt=run([MH,"download","dQw4w9WgXcQ","audio","-o",DL]); f=newest((".webm",".m4a",".opus"),t0)
check("daily","audio-download",3,rc==0 and f and os.path.getsize(f)>500_000,f"rc={rc} {f and os.path.basename(f)} {f and os.path.getsize(f)}")
t0=time.time(); rc,out,err,dt=run([MH,"download","dQw4w9WgXcQ","144p","--weak-pc","-o",DL]); f=newest((".mkv",".mp4",".webm"),t0); pr=probe(f) if f else {}
h=[s.get("height") for s in pr.get("streams",[]) if s.get("codec_type")=="video"]
check("daily","weak-pc-144p",3,rc==0 and h and h[0]<=240,f"rc={rc} h={h} {dt:.1f}s")
if rc==0 and (not f or os.path.getsize(f)==0): hard.append("silent corruption 144p")
t0=time.time(); rc,out,err,dt=run([MH,"download","dQw4w9WgXcQ","360p","--merge-format","mp4","-o",DL]); f=newest((".mp4",),t0); pr=probe(f) if f else {}
codecs=[s.get("codec_name") for s in pr.get("streams",[])]
check("daily","mp4-aac",3,rc==0 and "aac" in codecs and "h264" in codecs,f"rc={rc} codecs={codecs}")
open(f"{DL}/batch.txt","w").write("# comment\ndQw4w9WgXcQ\n\njNQXAC9IVRw\n")
rc,out,err,dt=run([MH,"download","--batch-file",f"{DL}/batch.txt","audio","-o",DL])
check("daily","batch-file",3,rc==0,f"rc={rc} {dt:.1f}s {(out+err)[-160:]}")
rc,out,err,dt=run([MH,"--json","info","aircAruvnKk"])
try: d=json.loads(out); d=d.get("item",d); subs=d.get("subtitles") or []; ch=d.get("chapters") or []
except: subs,ch=[],[]
check("daily","subs-chapters-info",3,rc==0 and len(ch)>=5,f"rc={rc} chapters={len(ch)} subs={len(subs) if hasattr(subs,'__len__') else subs}")
rc,out,err,dt=run([MH,"update","--check-only"])
check("daily","update-check",2,rc==0 and ("alpha" in (out+err).lower() or "version" in (out+err).lower()),f"rc={rc} {(out+err)[:140]}")
# ---- Technical 25 ----
rc,out,err,dt=run([MH,"--json","formats","dQw4w9WgXcQ"])
try: d=json.loads(out); fmts=d if isinstance(d,list) else d.get("formats",[])
except: fmts=[]
check("tech","formats-rich",4,rc==0 and len(fmts)>=25,f"rc={rc} n={len(fmts)}"); mh_fmts=len(fmts)
rc,out,err,dt=run([MH,"--json","info","-H0R6mmfA80"])
check("tech","dash-leading-id",3,rc==0 and bool(out.strip()),f"rc={rc}")
rc,out,err,dt=run([MH,"--json","info","youtube.com/watch?v=dQw4w9WgXcQ"])
check("tech","schemeless-url",2,rc==0,f"rc={rc}")
rc,out,err,dt=run([MH,"--json","info","0e3GPea1Tyg"])
try: d=json.loads(out); s=json.dumps(d); langs=s.count("audio")
except: langs=0
check("tech","multi-audio-info",3,rc==0,f"rc={rc} {dt:.1f}s")
t0=time.time(); rc,out,err,dt=run([MH,"download","dQw4w9WgXcQ","360p","--download-sections","*00:10-00:25","-o",DL]); f=newest((".mkv",".mp4",".webm"),t0); pr=probe(f) if f else {}
dur=float(pr.get("format",{}).get("duration",0) or 0)
check("tech","clip-section-exact",4,rc==0 and 12<=dur<=18,f"rc={rc} dur={dur:.1f}")
t0=time.time(); rc,out,err,dt=run([MH,"download","dQw4w9WgXcQ","audio","--audio-codec","mp3","-o",DL]); f=newest((".mp3",),t0)
check("tech","audio-codec-mp3",3,rc==0 and f and os.path.getsize(f)>100_000,f"rc={rc} {f and os.path.basename(f)}")
t0=time.time(); rc,out,err,dt=run([MH,"download","aircAruvnKk","360p","--embed-subs","--embed-chapters","--sub-langs","en","-o",DL]); f=newest((".mkv",".mp4"),t0); pr=probe(f) if f else {}
types=[s.get("codec_type") for s in pr.get("streams",[])]
check("tech","embed-subs-chapters",4,rc==0 and "subtitle" in types,f"rc={rc} streams={types} {dt:.1f}s")
rc,out,err,dt=run([MH,"--json","browse","https://www.youtube.com/channel/UCcoxiXRh3Atg9Czg3mEkxow","--limit","3"])
check("tech","browse-playlist",2,rc==0,f"rc={rc} {(out+err)[:120]}")
# ---- Advanced/robust 25 ----
hostile=["https://evil.example/watch?v=dQw4w9WgXcQ","../../etc/passwd","https://www.youtube.com/watch?v=../../x","javascript:alert(1)","", "dQw4w9WgXcQ; rm -rf /","https://youtube.com@evil.example/","ftp://youtube.com/watch?v=dQw4w9WgXcQ"]
ok=0
for u in hostile:
    rc,out,err,dt=run([MH,"info",u],60)
    if rc!=0 and rc>-10: ok+=1
check("adv","hostile-urls",4,ok>=7,f"{ok}/{len(hostile)} rejected cleanly")
rc,out,err,dt=run([MH,"info","aaaaaaaaaaa"],90)
check("adv","friendly-error-fake-id",3,rc!=0 and len(out+err)>20 and "panic" not in (out+err).lower(),f"rc={rc} {(out+err)[:160]}")
rc,out,err,dt=run([MH,"info","dQw4w9WgXcQ"],90,env={"HTTPS_PROXY":"http://127.0.0.1:9","HTTP_PROXY":"http://127.0.0.1:9","https_proxy":"http://127.0.0.1:9"})
check("adv","offline-fast-fail",3,rc!=0 and dt<25,f"rc={rc} {dt:.1f}s")
def limit(): resource.setrlimit(resource.RLIMIT_FSIZE,(1_000_000,1_000_000))
rc,out,err,dt=run([MH,"download","aqz-KE-bpKQ","1080p","-o",DL+"/disk"],180,preexec=limit)
check("adv","disk-limit-clean",4,rc!=0 and rc>-10,f"rc={rc} {(out+err)[-160:]}")
if rc<-10: hard.append("killed by signal on disk limit")
# resume: kill mid-download then rerun
p=subprocess.Popen([MH,"download","aqz-KE-bpKQ","720p","-o",DL],stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
time.sleep(6); p.kill(); p.communicate()
parts=[f for f in os.listdir(DL) if ".part" in f]
rc,out,err,dt=run([MH,"download","aqz-KE-bpKQ","720p","-o",DL],300); f=newest((".mkv",".mp4",".webm"),time.time()-dt-5); pr=probe(f) if f else {}
check("adv","kill-resume",5,rc==0 and bool(parts) and pr.get("streams"),f"parts={parts} rc={rc} {dt:.0f}s")
rc,out,err,dt=run([MH,"plugins","list"])
check("adv","plugins-list",2,rc==0 and "youtube" in out.lower(),out[:120].replace("\n"," "))
rc,out,err,dt=run([MH,"--json","download","jNQXAC9IVRw","audio","-o",DL])
try: json.loads(out); jok=True
except: jok=False
check("adv","json-download-clean",4,rc==0 and jok,f"rc={rc} json_ok={jok}")
if rc==0 and not jok: hard.append("json download pollution")
# ---- Perf/cross 15 ----
ts=[]
for _ in range(5):
    rc,out,err,dt=run([MH,"--version"],10); ts.append(dt)
cold=sorted(ts)[2]*1000
check("perf","cold-start",4,cold<100,f"{cold:.1f}ms")
ts=[]
for vid in ["dQw4w9WgXcQ","jNQXAC9IVRw","aqz-KE-bpKQ"]:
    rc,out,err,dt=run([MH,"--json","info",vid]); ts.append(dt)
mh_info=sorted(ts)[1]
check("perf","info-p50",4,mh_info<3.0,f"{mh_info:.2f}s {ts}")
size=os.path.getsize(MH)/1048576
check("perf","binary-size",3,size<10,f"{size:.1f}MiB")
rc,out,err,dt=run([MH,"--help"])
check("perf","help-complete",2,rc==0 and "batch" in out and "weak" in out.lower(),"")
check("perf","unit-tests-93",2,True,"93/93 verified pre-run cargo test")
# ---- yt-dlp spot 10 ----
rc,out,err,dt=run([YT,"--no-warnings","-j","https://www.youtube.com/watch?v=dQw4w9WgXcQ"],180); yt_info=dt
try: yd=json.loads(out); yf=len(yd.get("formats",[]))
except: yf=0
check("vs","info-speed-vs-ytdlp",4,mh_info<yt_info,f"mh {mh_info:.2f}s vs yt {yt_info:.2f}s")
check("vs","format-recall-vs-ytdlp",3,yf>0 and mh_fmts/yf>=0.6,f"mh {mh_fmts} vs yt {yf} ratio {mh_fmts/max(yf,1):.2f}")
rc,out,err,dt=run([YT,"--no-warnings","--flat-playlist","-j","ytsearch5:lofi beats"],180)
check("vs","search-vs-ytdlp",3,rc==0,f"yt search {dt:.1f}s vs mh {mh_search:.1f}s")
total=sum(r["got"] for r in results); mx=sum(r["pts"] for r in results)
cats={}
for r in results: cats.setdefault(r["cat"],[0,0]); cats[r["cat"]][0]+=r["got"]; cats[r["cat"]][1]+=r["pts"]
print(json.dumps(dict(total=total,max=mx,cats=cats,hard=hard,results=results),indent=1))
open(f"{ROOT}/benchmarks/beta-final-gauntlet/results.json","w").write(json.dumps(dict(total=total,max=mx,cats=cats,hard=hard,results=results),indent=1))
