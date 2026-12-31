import json, time, urllib.request

KEY = open("/data/subs/config/key").read().strip()
BASE = "http://127.0.0.1:8090"

def post(path, data, ctype):
    req = urllib.request.Request(BASE + path, data=data,
        headers={"Content-Type": ctype, "X-Key": KEY})
    return json.loads(urllib.request.urlopen(req, timeout=60).read())

def get(path):
    req = urllib.request.Request(BASE + path, headers={"X-Key": KEY})
    return json.loads(urllib.request.urlopen(req, timeout=60).read())

s = post("/api/session", json.dumps({"src": "en", "tgt": "zh"}).encode(), "application/json")
sid = s["session"]
print("session", sid)
pcm = open("/tmp/jfk.pcm", "rb").read()
chunk = 5120 * 2  # 320 ms of int16
t0 = time.time()
for i in range(0, len(pcm), chunk):
    t = time.time()
    out = post(f"/api/chunk?session={sid}", pcm[i:i+chunk], "application/octet-stream")
    ms = (time.time() - t) * 1000
    p = out.get("partial") or {}
    print(f"[{time.time()-t0:5.2f}s resp {ms:5.0f}ms] partial: {p.get('src','')!r} -> {p.get('mt','')!r}")
    for c in out.get("commits", []):
        print("  COMMIT", c)
    for r in out.get("refined", []):
        print("  REFINED", r)
    # pace like real time
    dt = 0.32 - (time.time() - t)
    if dt > 0:
        time.sleep(dt)
out = post(f"/api/finish?session={sid}", b"", "application/octet-stream")
print("finish", json.dumps(out, ensure_ascii=False))
for _ in range(10):
    time.sleep(0.7)
    out = get(f"/api/poll?session={sid}")
    if out.get("refined"):
        print("poll refined", json.dumps(out, ensure_ascii=False))
        break
print("total", round(time.time() - t0, 2), "s")
