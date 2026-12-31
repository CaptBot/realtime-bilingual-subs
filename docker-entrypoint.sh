#!/usr/bin/env bash
# First start downloads ~1.5 GB of models into the /data volume;
# later starts reuse them. Set SUBS_KEY to pin the access key,
# otherwise one is generated, stored in /data/config/key and printed once.
set -euo pipefail
ROOT="${SUBS_ROOT:-/data}"
mkdir -p "$ROOT"/{models,cache,config}

# --- TinyASR / TinyLID models ---
for f in en-ru-uk.tzf zh.tzf ja.tzf silero_vad.onnx tinylid.bin; do
  if [ ! -s "$ROOT/models/$f" ]; then
    echo "downloading $f"
    curl -fL --retry 3 -o "$ROOT/models/$f.gz" \
      "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/$f.gz"
    gunzip -f "$ROOT/models/$f.gz"
  fi
done

# --- Hy-MT3-1.8B GGUF Q4_K_M (served by the companion llama.cpp container) ---
if ! ls "$ROOT"/models/*Q4_K_M*.gguf >/dev/null 2>&1; then
  FILE=$(curl -sf "https://huggingface.co/api/models/tencent/Hy-MT3-1.8B-GGUF" \
    | grep -o '"rfilename":"[^"]*Q4_K_M[^"]*\.gguf"' | head -1 \
    | sed 's/.*:"//; s/"$//')
  echo "downloading $FILE"
  curl -fL --retry 3 -o "$ROOT/models/$FILE" \
    "https://huggingface.co/tencent/Hy-MT3-1.8B-GGUF/resolve/main/$FILE"
fi

# --- access key ---
if [ -z "${SUBS_KEY:-}" ]; then
  if [ ! -s "$ROOT/config/key" ]; then
    openssl rand -hex 16 > "$ROOT/config/key"
    chmod 600 "$ROOT/config/key"
    echo "=================================================="
    echo "Generated access key: $(cat "$ROOT/config/key")"
    echo "Open http://<host>:${SUBS_PORT:-8090}/#key=<that key> once."
    echo "=================================================="
  fi
  SUBS_KEY=$(cat "$ROOT/config/key")
  export SUBS_KEY
fi

# --- run both processes; container exits if either dies ---
GGUF=$(ls "$ROOT"/models/*Q4_K_M*.gguf | head -1)
LD_LIBRARY_PATH=/app /app/llama-server -m "$GGUF" --host 127.0.0.1 --port 8082 \
  -c 2048 -t "${HYMT_THREADS:-3}" -np 1 --jinja &
LLAMA_PID=$!
subs-server &
SUBS_PID=$!
trap 'kill $LLAMA_PID $SUBS_PID 2>/dev/null || true' TERM INT
wait -n $LLAMA_PID $SUBS_PID
echo "a process exited, shutting down container" >&2
kill $LLAMA_PID $SUBS_PID 2>/dev/null || true
exit 1
