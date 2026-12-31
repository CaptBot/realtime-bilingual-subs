import json, urllib.request

KEY = open("/data/subs/config/key").read().strip()

def translate(src, tgt, text):
    req = urllib.request.Request(
        "http://127.0.0.1:8090/api/translate",
        data=json.dumps({"src": src, "tgt": tgt, "text": text}).encode(),
        headers={"Content-Type": "application/json", "X-Key": KEY},
    )
    print(src, "->", tgt, text)
    print(" ", urllib.request.urlopen(req, timeout=180).read().decode())

translate("en", "zh", "The quick brown fox jumps over the lazy dog.")
translate("en", "zh", "Real-time subtitles should appear word by word, without waiting for the whole sentence.")
translate("zh", "en", "人工智能正在改变我们的生活方式。")
translate("ja", "zh", "今日はとても良い天気ですね。")
