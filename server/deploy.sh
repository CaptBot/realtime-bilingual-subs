#!/usr/bin/env bash
# Deploy realtime bilingual subtitles on this machine.
# Idempotent: safe to re-run. Everything lives under $SUBS_ROOT (default /data/subs).
# Requires: cargo, curl, openssl, systemd user session, and llama.cpp's
# llama-server (set LLAMA_SERVER to its path if not on PATH).
set -euo pipefail
ROOT="${SUBS_ROOT:-/data/subs}"
LLAMA_SERVER="${LLAMA_SERVER:-$(command -v llama-server || echo /data/qwen3-serve/bin/llama-server)}"
mkdir -p "$ROOT"/{models,cache,bin,config,src}
exec > >(tee -a "$ROOT/deploy.log") 2>&1
echo "=== deploy $(date -Is) ==="

# --- TinyASR models ---
cd "$ROOT/models"
for f in en-ru-uk.tzf zh.tzf ja.tzf silero_vad.onnx tinylid.bin; do
  if [ ! -s "$f" ]; then
    echo "downloading $f"
    curl -fL --retry 3 -o "$f.gz" \
      "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/$f.gz"
    gunzip -f "$f.gz"
  fi
  ls -lh "$f"
done

# --- Hy-MT3-1.8B GGUF Q4_K_M ---
if ! ls "$ROOT"/models/*Q4_K_M*.gguf >/dev/null 2>&1; then
  echo "resolving Hy-MT3 GGUF filename"
  GGUF=$(python3 - <<'PY'
import json, urllib.request
req = urllib.request.Request(
    "https://huggingface.co/api/models/tencent/Hy-MT3-1.8B-GGUF",
    headers={"User-Agent": "subs-deploy"})
d = json.load(urllib.request.urlopen(req, timeout=30))
names = [s["rfilename"] for s in d.get("siblings", []) if s["rfilename"].endswith(".gguf")]
print("\n".join(names))
pick = [n for n in names if "Q4_K_M" in n] or names
print("PICK:" + pick[0])
PY
)
  echo "$GGUF"
  FILE=$(echo "$GGUF" | sed -n 's/^PICK://p')
  echo "downloading $FILE"
  curl -fL --retry 3 -o "$ROOT/models/$FILE" \
    "https://huggingface.co/tencent/Hy-MT3-1.8B-GGUF/resolve/main/$FILE"
fi
ls -lh "$ROOT"/models/*.gguf
GGUF_PATH=$(ls "$ROOT"/models/*Q4_K_M*.gguf | head -1)

# --- build subs-server ---
if [ -d "$ROOT/src/server" ]; then
  cd "$ROOT/src/server"
  echo "cargo build --release"
  CARGO_HOME="$ROOT/cargo" cargo build --release
  cp target/release/subs-server "$ROOT/bin/subs-server.new"
  mv -f "$ROOT/bin/subs-server.new" "$ROOT/bin/subs-server"
fi
ls -lh "$ROOT/bin/subs-server"

# --- access key (generated once, never printed in full to chat by us) ---
if [ ! -s "$ROOT/config/key" ]; then
  openssl rand -hex 16 > "$ROOT/config/key"
  chmod 600 "$ROOT/config/key"
fi
KEY=$(cat "$ROOT/config/key")
cat > "$ROOT/config/env" <<EOF
SUBS_KEY=$KEY
SUBS_PORT=8090
SUBS_MODELS=$ROOT/models
HYMT_URL=http://127.0.0.1:8082
XDG_CACHE_HOME=$ROOT/cache
EOF
chmod 600 "$ROOT/config/env"

# --- systemd user units ---
mkdir -p ~/.config/systemd/user
cat > ~/.config/systemd/user/subs-hymt.service <<EOF
[Unit]
Description=Hy-MT3-1.8B translation (llama-server)
After=network-online.target

[Service]
Type=simple
ExecStart=$LLAMA_SERVER -m $GGUF_PATH --host 127.0.0.1 --port 8082 -c 2048 -t 3 -np 1 --jinja
Restart=always
RestartSec=5

[Install]
WantedBy=default.target
EOF
cat > ~/.config/systemd/user/subs.service <<EOF
[Unit]
Description=Realtime bilingual subtitles (TinyASR + Bergamot + Hy-MT)
After=network-online.target subs-hymt.service

[Service]
Type=simple
EnvironmentFile=$ROOT/config/env
ExecStart=$ROOT/bin/subs-server
Restart=always
RestartSec=5

[Install]
WantedBy=default.target
EOF
systemctl --user daemon-reload
systemctl --user enable subs-hymt subs
systemctl --user restart subs-hymt subs
sleep 3
systemctl --user --no-pager status subs-hymt subs | head -30 || true
for i in $(seq 1 30); do
  if curl -sf http://127.0.0.1:8090/health; then echo; break; fi
  sleep 2
done
echo "=== deploy done $(date -Is) ==="
