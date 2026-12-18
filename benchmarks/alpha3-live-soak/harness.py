#!/usr/bin/env python3
import subprocess, json, time, os, re, glob, signal, sys
MH=os.path.expanduser("~/workspace/mediahub-rs/target/release/mh")
OUT=os.path.expanduser("~/workspace/mediahub-rs/alpha3-soak-downloads")
os.makedirs(OUT,exist_ok=True)
rows=[]
def run(args,timeout=600):
    t=time.time(); p=subprocess.run([MH]+args,capture_output=True,text=True,timeout=timeout)
    return p,time.time()-t
def probe(path):
    if not path or not os.path.exists(path): return None
    p=subprocess.run(["ffprobe","-v","error","-show_entries","stream=codec_type,codec_name,width,height:format=duration,size","-of","json",path],capture_output=True,text=True)
    try: return json.loads(p.stdout)
    except: return {"error":p.stderr[:200]}
def dl(label,vid,preset,extra=[]):
    d=os.path.join(OUT,label); os.makedirs(d,exist_ok=True)
    before=set(glob.glob(d+"/*"))
    try:
        p,dt=run(["--json","download",vid,preset,"-o",d]+extra)
        files=[f for f in glob.glob(d+"/*") if f not in before]
        main=max(files,key=os.path.getsize) if files else None
        pr=probe(main) if main and not main.endswith((".vtt",".srt")) else None
        streams=[f"{s.get('codec_type')}:{s.get('codec_name')}:{s.get('width','')}x{s.get('height','')}" for s in (pr or {}).get("streams",[])]
        row=dict(label=label,video=vid,preset=preset,extra=extra,rc=p.returncode,sec=round(dt,2),
                 file=os.path.basename(main) if main else None,size=os.path.getsize(main) if main else 0,
                 streams=streams,files=[(os.path.basename(f),os.path.getsize(f)) for f in files],
                 stdout_tail=p.stdout[-300:],stderr_tail=p.stderr[-300:])
    except Exception as e:
        row=dict(label=label,video=vid,preset=preset,extra=extra,rc=None,error=str(e))
    rows.append(row); print(json.dumps(row,ensure_ascii=False),flush=True); time.sleep(2); return row

def dur(s):
    if not s: return 99999
    parts=[int(x) for x in s.split(":")]; v=0
    for x in parts: v=v*60+x
    return v
queries=["El Waili","NASA rocket launch","cooking pasta recipe","football highlights","TED talk short","nature animals","anime trailer","python coding tutorial","Cairokee","space documentary"]
picked=[]
for q in queries:
    try:
        p,dt=run(["--json","search",q,"--limit","8"],timeout=60)
        items=json.loads(p.stdout)["items"]
        cand=[i for i in items if i["kind"]=="video" and 60<=dur(i.get("duration_text"))<=600]
        if cand: picked.append((q,cand[0]))
        print("SEARCH",q,cand[0]["id"] if cand else None,cand[0]["title"][:60] if cand else "",flush=True)
    except Exception as e: print("SEARCH FAIL",q,e,flush=True)
    time.sleep(2)
presets=["144p","240p","360p","480p","720p","1080p","progressive","audio","360p","720p"]
for (q,item),preset in zip(picked,presets):
    dl("varied-"+re.sub(r'[^a-z0-9]+','-',q.lower()),item["id"],preset)
# all qualities one video
for preset in ["144p","240p","360p","480p","720p","1080p","best","progressive","audio"]:
    dl("rick-"+preset,"dQw4w9WgXcQ",preset)
dl("rick-f137-251","dQw4w9WgXcQ","best",["-f","137+251"])
dl("rick-f18","dQw4w9WgXcQ","best",["-f","18"])
# subtitles + embed
dl("subs-embed","aircAruvnKk","360p",["--write-subs","--write-auto-subs","--sub-langs","en,ar,es","--embed-subs","--embed-chapters"])
dl("subs-auto-srt","dQw4w9WgXcQ","144p",["--write-auto-subs","--sub-langs","ar,fr,de,ja","--sub-format","srt"])
# dubbed audio
for lang in ["es","ar","hi","orig"]:
    dl("dub-"+lang,"0e3GPea1Tyg","360p",["--audio-lang",lang])
# resume kill
d=os.path.join(OUT,"resume"); os.makedirs(d,exist_ok=True)
proc=subprocess.Popen([MH,"--json","download","aqz-KE-bpKQ","1080p","-o",d],stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
killed=None; t=time.time()
while time.time()-t<120:
    parts=glob.glob(d+"/**/*.part",recursive=True)+glob.glob(d+"/*.part")
    sizes=[os.path.getsize(x) for x in parts]
    if sizes and max(sizes)>4*1024*1024:
        killed=dict(parts=[(os.path.basename(x),os.path.getsize(x)) for x in parts],sec=round(time.time()-t,2)); proc.kill(); break
    if proc.poll() is not None: break
    time.sleep(0.5)
try: out,err=proc.communicate(timeout=30)
except: out,err="",""
print("RESUME-KILL",killed,"rc",proc.returncode,flush=True)
time.sleep(2)
r=dl("resume","aqz-KE-bpKQ","1080p")
r["kill_evidence"]=killed
json.dump(dict(picked=[(q,i["id"],i["title"]) for q,i in picked],rows=rows),open(os.path.join(os.path.dirname(__file__),"results.json"),"w"),indent=1,ensure_ascii=False)
print("DONE",len(rows),"ok",sum(1 for r in rows if r.get("rc")==0))
