# Realtime Bilingual Subtitles

**English** | [简体中文](README.zh-CN.md)

Self-hosted real-time bilingual subtitles: streaming speech recognition +
instant translation + LLM sentence refinement, all on one small CPU server
(4 vCPU / 8 GiB is plenty). The browser only captures audio and renders
subtitles — no model runs client-side.

## How it works

```
Browser (mic / tab audio)
  │  240 ms slices of 16 kHz int16 PCM, HTTP POST
  │  (adaptive batching: queued slices merge into the next POST,
  │   so lag stays bounded even when round-trip > slice interval)
  ▼
subs-server (single Rust binary)
  ├─ TinyASR (native)        streaming partial words → committed sentences
  ├─ Bergamot / Firefox MT   instant translation of the live line (~10–20 ms)
  └─ Hy-MT3-1.8B (llama.cpp) async whole-sentence refinement with
                              previous-sentence context, replaces instant line
```

- **Live line**: partial transcript + instant Bergamot translation, updated
  as words stream in.
- **History**: each committed sentence first shows the Bergamot translation,
  then is overwritten by the Hy-MT refinement (badged), which receives the
  previous sentence as context — colloquialisms like "Hell yeah" come out
  right instead of literally.
- CJK punctuation is normalized to full-width (decimals/times preserved).
- **Input language: auto-detect or pinned** — a dropdown chooses
  auto-detection (TinyLID, Whisper-tiny encoder) or a fixed input
  language; output is `zh` / `en` / `ja`. In auto mode the first ~3 s of
  audio are buffered, classified among English/Chinese/Japanese, then
  replayed into the matching ASR model so no words are lost. Detection
  locks for the session; restart to switch input language. If input and
  output languages match, subtitles pass through untranslated.
- Inputs: microphone, or tab/system audio via `getDisplayMedia`
  (share a video tab with audio to subtitle it live).
- SRT export, per-sentence timestamps, live lag indicator in the status bar.
- API guarded by an access key (`X-Key` header); max 2 concurrent sessions.

## Measured latency

Real-time-paced test, 75 s of English video audio through the public
endpoint (includes proxy round-trips):

| Metric | Value |
|---|---|
| Audio POST round-trip | median 229 ms, p90 331 ms |
| Queue backlog (subtitle lag) | median 0.24 s, no growth over time |
| Sentence commit delay | median 1.24 s after sentence end |
| Bergamot instant translation | 9–21 ms |
| Hy-MT refinement | mostly 400–900 ms (async, never blocks live line) |

Server-side chunk processing is 20–97 ms; end-to-end live-line lag is
dominated by network round-trip + slice interval.

## Deploy with Docker (recommended)

One container runs everything: subs-server plus llama-server
(Hy-MT3-1.8B refinement), built on the official llama.cpp server
image. Models are **not** in the image or the repo — download the
model pack (1.43 GB) to your machine first, extract it, and the
compose file bind-mounts that directory into the container.

**Step 1 — clone and download the models**

Model pack: [realtime-bilingual-subs-models.tar.gz (Google Drive)](https://drive.google.com/file/d/1IQheotKleA-eB82d3TkosYPupt_qKktT/view?usp=drivesdk)
(SHA-256: `9776170d75733c826a57d2a9f3aef0cbb9cec25e5f1f01a8ff4fb6c950c66052`)

```bash
git clone https://github.com/CaptBot/realtime-bilingual-subs
cd realtime-bilingual-subs

# download the model pack (or use the Drive link above in a browser)
curl -L -o realtime-bilingual-subs-models.tar.gz \
  "https://drive.usercontent.google.com/download?id=1IQheotKleA-eB82d3TkosYPupt_qKktT&export=download&confirm=t"

# extract into the project directory -> creates ./subs-data/models/
tar xzf realtime-bilingual-subs-models.tar.gz
ls subs-data/models/
# en-ru-uk.tzf  zh.tzf  ja.tzf  silero_vad.onnx  tinylid.bin  Hy-MT3-1.8B-Q4_K_M.gguf
```

**Step 2 — start the container**

`docker-compose.yml` mounts `./subs-data` on your machine to `/data`
inside the single container (models, Bergamot cache and the access
key all live there, so they survive container rebuilds):

```bash
docker compose up -d --build
docker compose logs -f        # wait until you see "listening on 0.0.0.0:8090"
curl http://localhost:8090/health
```

**Step 3 — open the UI: URL and key**

- URL (same machine): `http://localhost:8090/`
  From another device on your LAN: `http://<machine-ip>:8090/`
  (microphone / tab-audio capture needs HTTPS or localhost, so remote
  use needs a TLS reverse proxy in front).
- Key: if you set `SUBS_KEY` in `docker-compose.yml`, that is the key.
  Otherwise one is generated on first start — look it up with:

  ```bash
  cat subs-data/config/key        # on the host, next to docker-compose.yml
  docker compose logs | grep "Generated access key"   # or from the logs
  ```

- First visit, put the key in the URL once; the page stores it in
  localStorage and strips it from the address bar:

  ```
  http://localhost:8090/#key=<paste-the-key-here>
  ```

  After that, plain `http://localhost:8090/` works in that browser.
  API calls use the same key as the `X-Key` header.

## Deploy without Docker

Requirements: Linux with systemd user session, Rust toolchain, `curl`,
`openssl`, and llama.cpp's `llama-server` binary.

```bash
# copy server/ to the target machine, e.g. /data/subs/src/server, then:
bash server/deploy.sh
```

`deploy.sh` is idempotent. It downloads the TinyASR/TinyLID models and the
Hy-MT3-1.8B Q4_K_M GGUF, builds `subs-server`, generates an access key
(`$SUBS_ROOT/config/key`, mode 600), and installs two systemd user units
(`subs`, `subs-hymt`). Bergamot/Firefox models are fetched on first use
by the [fxtranslate](https://github.com/XapaJIaMnu/fxtranslate) engine.

Configuration (environment, written to `$SUBS_ROOT/config/env` by deploy):

| Variable | Default | Meaning |
|---|---|---|
| `SUBS_KEY` | generated | API access key |
| `SUBS_PORT` | `8090` | HTTP port |
| `SUBS_MODELS` | `$SUBS_ROOT/models` | TinyASR model directory |
| `HYMT_URL` | `http://127.0.0.1:8082` | llama-server endpoint |
| `SUBS_ROOT` | `/data/subs` | install root (deploy-time) |
| `LLAMA_SERVER` | PATH lookup | llama-server binary (deploy-time) |

Open `http://<host>:8090/#key=<your-key>` once; the key is stored in
localStorage and stripped from the URL.

## API

All `/api/*` endpoints require the `X-Key` header. The web UI also has a
collapsible "API protocol & examples" panel with the full protocol and
curl / Python examples.

| Endpoint | Description |
|---|---|
| `POST /api/session` | `{src: "auto", tgt}` → `{session}` (`src` may also pin `en`/`zh`/`ja`) |
| `POST /api/chunk?session=…` | raw 16 kHz int16 PCM body → `{partial, commits, refined}` |
| `GET /api/poll?session=…` | fetch pending refinements |
| `POST /api/finish?session=…` | end session, flush final sentence |
| `POST /api/translate` | plain-text translation: `{src, tgt, text}` → Bergamot + Hy-MT results with timings |
| `GET /health` | loaded models + Hy-MT status (no key needed) |

## Limitations

- One ASR language per session (TinyASR is single-language per model);
  auto-detection locks after the first seconds, so mixed-language speech
  needs a session restart to switch.
- Proper nouns / product names may be misrecognized (no hotword list yet).
- Transport is HTTP POST, not WebSocket; a proxy stall shows up as a
  temporary lag spike that then catches up automatically.

## Credits

- [TinyASR](https://github.com/dkaraush/tinyasr) — streaming ASR (Apache-2.0)
- [Bergamot / Firefox Translations](https://github.com/mozilla/translations)
  models via [fxtranslate](https://github.com/XapaJIaMnu/fxtranslate)
- [Hy-MT3-1.8B](https://huggingface.co/tencent/Hy-MT3-1.8B-GGUF) — Tencent
  translation model, served by [llama.cpp](https://github.com/ggml-org/llama.cpp)
