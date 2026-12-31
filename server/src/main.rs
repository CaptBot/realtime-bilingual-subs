//! Real-time bilingual subtitles, all on the server:
//! TinyASR (streaming words) -> Bergamot/Firefox Translations (instant line)
//! -> Hy-MT3-1.8B via llama.cpp (refined line, async per committed sentence).
//!
//! Transport is deliberately plain HTTP request/response: the browser POSTs
//! 320 ms of 16 kHz int16 PCM and gets subtitle events back in the reply.
//! No WebSocket, so any HTTP proxy in front works.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tinyasr::{Event, Models, Options, Session, Word};

const INDEX_HTML: &str = include_str!("../static/index.html");

// ---------- config ----------

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn api_key() -> String {
    env_or("SUBS_KEY", "")
}

fn models_dir() -> String {
    env_or("SUBS_MODELS", "/data/subs/models")
}

fn hymt_url() -> String {
    env_or("HYMT_URL", "http://127.0.0.1:8082")
}

// ---------- TinyASR models (leaked to 'static so Sessions can borrow) ----------

fn asr_models() -> &'static Mutex<HashMap<String, &'static Models>> {
    static M: OnceLock<Mutex<HashMap<String, &'static Models>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

/// src lang -> (model file, language code inside the model)
fn asr_spec(src: &str) -> Option<(&'static str, &'static str)> {
    match src {
        "en" => Some(("en-ru-uk.tzf", "en")),
        "zh" => Some(("zh.tzf", "zh-Hans")),
        "ja" => Some(("ja.tzf", "ja")),
        _ => None,
    }
}

/// TinyLID spoken-language identification (Whisper-tiny encoder, 4.4 MB).
/// Used when the client asks for src="auto": buffer the first seconds of
/// audio, detect among en/zh/ja, then start the matching ASR session and
/// replay the buffer so no words are lost.
fn load_lid() -> Result<&'static tinyasr::lid::Model, String> {
    static LID: OnceLock<Result<&'static tinyasr::lid::Model, String>> = OnceLock::new();
    LID.get_or_init(|| {
        let dir = models_dir();
        let bytes = std::fs::read(format!("{dir}/tinylid.bin"))
            .map_err(|e| format!("tinylid.bin: {e}"))?;
        let mut model = tinyasr::lid::Model::from_bytes(&bytes)
            .map_err(|e| format!("tinylid load: {e}"))?;
        if let Ok(vad) = std::fs::read(format!("{dir}/silero_vad.onnx")) {
            let _ = model.set_vad(&vad);
        }
        model.set_threads(2);
        eprintln!("[subs] tinylid loaded ({} languages)", model.languages().len());
        Ok(Box::leak(Box::new(model)) as &'static tinyasr::lid::Model)
    })
    .clone()
}

fn load_asr(src: &str) -> Result<&'static Models, String> {
    if let Some(m) = asr_models().lock().unwrap().get(src) {
        return Ok(m);
    }
    let (file, _) = asr_spec(src).ok_or_else(|| format!("unsupported source language: {src}"))?;
    let dir = models_dir();
    let t = Instant::now();
    let mut models = Models::load_file(
        format!("{dir}/{file}"),
        format!("{dir}/silero_vad.onnx"),
    )
    .map_err(|e| format!("tinyasr load {file}: {e}"))?;
    models.set_threads(2);
    let leaked: &'static Models = Box::leak(Box::new(models));
    eprintln!("[subs] tinyasr {src} loaded in {:.1}s", t.elapsed().as_secs_f64());
    asr_models().lock().unwrap().insert(src.to_string(), leaked);
    Ok(leaked)
}

// ---------- Bergamot (Firefox Translations models via fxtranslate) ----------

type FxEngine = fxtranslate::engine::Engine;

/// Engine holds a raw pointer (mmap'd weights) so it is not Send; every
/// access goes through the Mutex, one thread at a time.
struct SendEngine(FxEngine);
unsafe impl Send for SendEngine {}

fn fx_engines() -> &'static Mutex<HashMap<String, Arc<Mutex<SendEngine>>>> {
    static M: OnceLock<Mutex<HashMap<String, Arc<Mutex<SendEngine>>>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn fx_tag(lang: &str) -> &str {
    match lang {
        "zh" => "zh-Hans",
        other => other,
    }
}

fn load_fx(src: &str, tgt: &str) -> Result<Arc<Mutex<SendEngine>>, String> {
    let key = format!("{src}-{tgt}");
    if let Some(e) = fx_engines().lock().unwrap().get(&key) {
        return Ok(e.clone());
    }
    let t = Instant::now();
    let fetch = fxtranslate::fetch::NetworkFetch::new();
    let cache = fxtranslate::cache::Cache::locate();
    let engine = fxtranslate::loader::load_engine(&fetch, &cache, fx_tag(src), fx_tag(tgt))
        .or_else(|_| fxtranslate::loader::load_engine(&fetch, &cache, src, tgt))
        .map_err(|e| format!("bergamot load {key}: {e:?}"))?;
    eprintln!("[subs] bergamot {key} loaded in {:.1}s", t.elapsed().as_secs_f64());
    let arc = Arc::new(Mutex::new(SendEngine(engine)));
    fx_engines().lock().unwrap().insert(key, arc.clone());
    Ok(arc)
}

/// Instant translation. ja->zh pivots through English (Bergamot has no
/// direct ja-zh model); everything else is a direct model.
fn bergamot(src: &str, tgt: &str, text: &str) -> Result<String, String> {
    if text.trim().is_empty() || src == tgt {
        return Ok(text.trim().to_string());
    }
    if src == "ja" && tgt == "zh" {
        let en = bergamot("ja", "en", text)?;
        return bergamot("en", "zh", &en);
    }
    let engine = load_fx(src, tgt)?;
    let out = engine.lock().unwrap().0.translate(text);
    Ok(normalize_punct(tgt, out.trim()))
}

/// Bergamot emits half-width punctuation in zh/ja output; make it full-width
/// where it touches CJK text (leaving 8:15, 3.5, 1,000 alone).
fn normalize_punct(tgt: &str, text: &str) -> String {
    if tgt != "zh" && tgt != "ja" {
        return text.to_string();
    }
    let is_cjk = |c: char| {
        matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{3040}'..='\u{30ff}')
    };
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let full = match c {
            ',' => Some('，'),
            '.' => Some('。'),
            '?' => Some('？'),
            '!' => Some('！'),
            ':' => Some('：'),
            ';' => Some('；'),
            '(' => Some('（'),
            ')' => Some('）'),
            _ => None,
        };
        if let Some(f) = full {
            let prev = chars[..i].iter().rev().find(|ch| !ch.is_whitespace()).copied();
            let next = chars[i + 1..].iter().find(|ch| !ch.is_whitespace()).copied();
            let between_digits = prev.map(|p| p.is_ascii_digit()).unwrap_or(false)
                && next.map(|n| n.is_ascii_digit()).unwrap_or(false);
            let touches_cjk = prev.map(|p| is_cjk(p) || "，。？！：；、".contains(p)).unwrap_or(false)
                || next.map(is_cjk).unwrap_or(false);
            if touches_cjk && !between_digits {
                out.push(f);
                // swallow spaces after converted punctuation
                while i + 1 < chars.len() && chars[i + 1] == ' ' {
                    i += 1;
                }
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

// ---------- Hy-MT refinement via llama.cpp ----------

fn lang_name(lang: &str) -> &'static str {
    match lang {
        "en" => "English",
        "zh" => "Chinese",
        "ja" => "Japanese",
        _ => "English",
    }
}

fn hymt(src: &str, tgt: &str, text: &str) -> Result<String, String> {
    hymt_ctx(src, tgt, text, None)
}

/// Refine with the previous sentence as a prior chat turn, so pronouns and
/// colloquial tone carry over. (Inlining context into the prompt leaks the
/// context translation into the output; multi-turn tested clean.)
fn hymt_ctx(
    src: &str,
    tgt: &str,
    text: &str,
    prev: Option<(String, String)>,
) -> Result<String, String> {
    let _ = src;
    let prompt = |t: &str| {
        format!(
            "Translate the following text into {}. Note that you should only output the translated result without any additional explanation:\n\n{}",
            lang_name(tgt),
            t
        )
    };
    let mut messages = Vec::new();
    if let Some((prev_src, prev_mt)) = prev {
        if !prev_src.is_empty() && !prev_mt.is_empty() {
            messages.push(json!({"role": "user", "content": prompt(&prev_src)}));
            messages.push(json!({"role": "assistant", "content": prev_mt}));
        }
    }
    messages.push(json!({"role": "user", "content": prompt(text)}));
    let body = json!({
        "model": "hymt",
        "messages": messages,
        "temperature": 0.3,
        "top_p": 0.6,
        "top_k": 20,
        "repeat_penalty": 1.05,
        "max_tokens": 512,
        "stream": false
    });
    let resp: Value = ureq::post(&format!("{}/v1/chat/completions", hymt_url()))
        .timeout(Duration::from_secs(60))
        .send_json(body)
        .map_err(|e| format!("hymt request: {e}"))?
        .into_json()
        .map_err(|e| format!("hymt json: {e}"))?;
    let out = resp["choices"][0]["message"]["content"]
        .as_str()
        .ok_or_else(|| format!("hymt empty reply: {resp}"))?;
    Ok(normalize_punct(tgt, out.trim()))
}

fn hymt_healthy() -> bool {
    ureq::get(&format!("{}/health", hymt_url()))
        .timeout(Duration::from_secs(2))
        .call()
        .map(|r| r.status() == 200)
        .unwrap_or(false)
}

// ---------- sessions ----------

struct SessionState {
    /// None while src="auto" is still detecting the input language.
    sess: Option<Session<'static>>,
    src: String,
    tgt: String,
    detect_buf: Vec<f32>,
    detected: Option<(String, f32)>,
    next_id: u64,
    last_partial_src: String,
    last_partial_mt: String,
    last_mt_at: Instant,
    refined: Arc<Mutex<Vec<Value>>>,
    /// (id, src, best mt so far) per committed sentence, for refine context.
    history: Arc<Mutex<Vec<(u64, String, String)>>>,
    finished: bool,
    last_seen: Instant,
}

// Session's Options holds a non-Send clock closure (always None here);
// access is serialized by the session Mutex.
unsafe impl Send for SessionState {}

fn sessions() -> &'static Mutex<HashMap<String, Arc<Mutex<SessionState>>>> {
    static M: OnceLock<Mutex<HashMap<String, Arc<Mutex<SessionState>>>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn words_text(words: &[Word]) -> String {
    let mut s = String::new();
    for (i, w) in words.iter().enumerate() {
        if i > 0 && !w.join {
            s.push(' ');
        }
        s.push_str(&w.text);
    }
    s.trim().to_string()
}

fn spawn_refine(state: &SessionState, id: u64, src_text: String) {
    let refined = state.refined.clone();
    let history = state.history.clone();
    let (src, tgt) = (state.src.clone(), state.tgt.clone());
    std::thread::spawn(move || {
        let prev = {
            let h = history.lock().unwrap();
            h.iter()
                .rev()
                .find(|(hid, _, _)| *hid < id)
                .map(|(_, s, m)| (s.clone(), m.clone()))
        };
        let t = Instant::now();
        match hymt_ctx(&src, &tgt, &src_text, prev) {
            Ok(out) => {
                eprintln!("[subs] hymt refine #{id} in {:.2}s", t.elapsed().as_secs_f64());
                {
                    let mut h = history.lock().unwrap();
                    if let Some(entry) = h.iter_mut().find(|(hid, _, _)| *hid == id) {
                        entry.2 = out.clone();
                    }
                }
                refined.lock().unwrap().push(json!({
                    "id": id, "src": src_text, "mt": out, "engine": "hymt",
                    "ms": t.elapsed().as_millis() as u64
                }));
            }
            Err(e) => eprintln!("[subs] hymt refine #{id} failed: {e}"),
        }
    });
}

/// Turn TinyASR events into subtitle JSON. Committed sentences get an
/// instant Bergamot line now and a Hy-MT refinement asynchronously.
fn process_events(state: &mut SessionState, events: Vec<Event>) -> Value {
    let mut commits = Vec::new();
    let mut partial: Option<Value> = None;
    for ev in events {
        match ev {
            Event::Commit(words) => {
                let text = words_text(&words);
                if text.is_empty() {
                    continue;
                }
                let id = state.next_id;
                state.next_id += 1;
                let t = Instant::now();
                let mt = bergamot(&state.src, &state.tgt, &text)
                    .unwrap_or_else(|e| format!("[bergamot error: {e}]"));
                commits.push(json!({
                    "id": id, "src": text, "mt": mt, "engine": "bergamot",
                    "ms": t.elapsed().as_millis() as u64,
                    "start": words.first().map(|w| w.start),
                    "end": words.last().map(|w| w.end)
                }));
                let src_text = commits.last().unwrap()["src"].as_str().unwrap().to_string();
                let mt_text = commits.last().unwrap()["mt"].as_str().unwrap().to_string();
                state
                    .history
                    .lock()
                    .unwrap()
                    .push((id, src_text.clone(), mt_text));
                if state.src != state.tgt {
                    spawn_refine(state, id, src_text);
                }
                state.last_partial_src.clear();
                state.last_partial_mt.clear();
            }
            Event::Replace(words) => {
                // Only emitted at finish() when tinypar is loaded; we don't
                // load it, but surface it as a full-text correction anyway.
                let text = words_text(&words);
                if !text.is_empty() {
                    commits.push(json!({"id": 0, "src": text, "mt": "", "engine": "replace"}));
                }
            }
            Event::Partial { open, tail } => {
                let mut words = open;
                words.extend(tail);
                let text = words_text(&words);
                if text.is_empty() {
                    // Streaming pass briefly reports empty during re-decodes;
                    // keep showing the last partial instead of flickering.
                    partial = Some(json!({
                        "src": state.last_partial_src,
                        "mt": state.last_partial_mt
                    }));
                    continue;
                }
                // Throttle instant translation of the moving partial line.
                let due = state.last_mt_at.elapsed() >= Duration::from_millis(120);
                if text != state.last_partial_src && (due || state.last_partial_mt.is_empty()) {
                    if let Ok(mt) = bergamot(&state.src, &state.tgt, &text) {
                        state.last_partial_mt = mt;
                    }
                    state.last_partial_src = text.clone();
                    state.last_mt_at = Instant::now();
                }
                partial = Some(json!({"src": text, "mt": state.last_partial_mt}));
            }
            Event::Eou { .. } => {}
        }
    }
    let refined: Vec<Value> = state.refined.lock().unwrap().drain(..).collect();
    let detected = state
        .detected
        .as_ref()
        .map(|(lang, p)| json!({"lang": lang, "p": p}));
    json!({"commits": commits, "partial": partial, "refined": refined, "detected": detected})
}

// ---------- HTTP ----------

fn respond_json(req: tiny_http::Request, status: u16, body: Value) {
    let data = serde_json::to_vec(&body).unwrap_or_default();
    let header = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
    let _ = req.respond(
        tiny_http::Response::from_data(data)
            .with_status_code(status)
            .with_header(header),
    );
}

fn authorized(req: &tiny_http::Request) -> bool {
    let key = api_key();
    if key.is_empty() {
        return true;
    }
    req.headers().iter().any(|h| {
        h.field.as_str().as_str().eq_ignore_ascii_case("x-key") && h.value.as_str() == key
    })
}

fn query_param(url: &str, name: &str) -> Option<String> {
    let q = url.split('?').nth(1)?;
    for pair in q.split('&') {
        let mut it = pair.splitn(2, '=');
        if it.next() == Some(name) {
            return it.next().map(|s| s.to_string());
        }
    }
    None
}

fn new_session_id() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("s{:x}{:x}", n, std::process::id())
}

fn handle(mut req: tiny_http::Request) {
    let method = req.method().as_str().to_string();
    let url = req.url().to_string();
    let path = url.split('?').next().unwrap_or("/").to_string();

    if method == "GET" && path == "/" {
        let header =
            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..])
                .unwrap();
        let _ = req.respond(tiny_http::Response::from_string(INDEX_HTML).with_header(header));
        return;
    }
    if method == "GET" && path == "/health" {
        let asr: Vec<String> = asr_models().lock().unwrap().keys().cloned().collect();
        let fx: Vec<String> = fx_engines().lock().unwrap().keys().cloned().collect();
        respond_json(req, 200, json!({"ok": true, "asr_loaded": asr, "bergamot_loaded": fx, "hymt": hymt_healthy()}));
        return;
    }
    if !authorized(&req) {
        respond_json(req, 401, json!({"error": "unauthorized"}));
        return;
    }

    let mut body = Vec::new();
    let _ = req.as_reader().read_to_end(&mut body);

    match (method.as_str(), path.as_str()) {
        ("POST", "/api/session") => {
            let v: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
            let src = v["src"].as_str().unwrap_or("auto").to_string();
            let tgt = v["tgt"].as_str().unwrap_or("zh").to_string();
            if !matches!(tgt.as_str(), "en" | "zh" | "ja")
                || (src != "auto" && (asr_spec(&src).is_none() || src == tgt))
            {
                respond_json(req, 400, json!({"error": format!("unsupported pair: {src}->{tgt}")}));
                return;
            }
            // Warm models in the background. For auto, the ASR session is
            // created after TinyLID picks the language from the first
            // seconds of audio; preload all candidates so detection is
            // the only wait.
            {
                let (s, t) = (src.clone(), tgt.clone());
                std::thread::spawn(move || {
                    if s == "auto" {
                        let _ = load_lid();
                        for cand in ["en", "zh", "ja"] {
                            let _ = load_asr(cand);
                            if cand != t {
                                let _ = bergamot(cand, &t, "hello");
                            }
                        }
                    } else {
                        let _ = load_asr(&s);
                        let _ = bergamot(&s, &t, "hello");
                    }
                });
            }
            let sess = if src == "auto" {
                None
            } else {
                let models = match load_asr(&src) {
                    Ok(m) => m,
                    Err(e) => {
                        respond_json(req, 500, json!({"error": e}));
                        return;
                    }
                };
                let (_, code) = asr_spec(&src).unwrap();
                match Session::new(models, code, Options::default()) {
                    Ok(s) => Some(s),
                    Err(e) => {
                        respond_json(req, 500, json!({"error": e}));
                        return;
                    }
                }
            };
            // Expire idle/finished sessions, cap concurrency (each active
            // session burns CPU). Finished sessions linger 20 s so refined
            // lines can still be polled, but they don't count toward the cap:
            // stop -> start again immediately must always work.
            {
                let mut map = sessions().lock().unwrap();
                map.retain(|_, s| {
                    let st = s.lock().unwrap();
                    let idle = st.last_seen.elapsed();
                    if st.finished {
                        idle < Duration::from_secs(20)
                    } else {
                        idle < Duration::from_secs(180)
                    }
                });
                let active = map
                    .values()
                    .filter(|s| !s.lock().unwrap().finished)
                    .count();
                if active >= 2 {
                    respond_json(req, 429, json!({"error": "too many active sessions"}));
                    return;
                }
            }
            let id = new_session_id();
            let state = SessionState {
                sess,
                src,
                tgt,
                detect_buf: Vec::new(),
                detected: None,
                next_id: 1,
                last_partial_src: String::new(),
                last_partial_mt: String::new(),
                last_mt_at: Instant::now() - Duration::from_secs(1),
                refined: Arc::new(Mutex::new(Vec::new())),
                history: Arc::new(Mutex::new(Vec::new())),
                finished: false,
                last_seen: Instant::now(),
            };
            sessions()
                .lock()
                .unwrap()
                .insert(id.clone(), Arc::new(Mutex::new(state)));
            respond_json(req, 200, json!({"session": id}));
        }
        ("POST", "/api/chunk") | ("POST", "/api/finish") => {
            let sid = query_param(&url, "session").unwrap_or_default();
            let state = sessions().lock().unwrap().get(&sid).cloned();
            let state = match state {
                Some(s) => s,
                None => {
                    respond_json(req, 404, json!({"error": "unknown session"}));
                    return;
                }
            };
            let mut st = state.lock().unwrap();
            st.last_seen = Instant::now();
            let samples: Vec<f32> = body
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
                .collect();
            // Auto language detection: buffer audio until TinyLID is
            // confident (or 6 s max), then start ASR and replay the buffer.
            if st.sess.is_none() {
                st.detect_buf.extend_from_slice(&samples);
                let buf_sec = st.detect_buf.len() as f32 / 16000.0;
                let finishing = path == "/api/finish";
                if buf_sec < 3.0 && !finishing {
                    respond_json(req, 200, json!({
                        "commits": [], "refined": [], "detected": null,
                        "partial": {"src": "（正在识别输入语言…）", "mt": ""}
                    }));
                    return;
                }
                let guess = load_lid()
                    .ok()
                    .and_then(|lid| lid.detect(&st.detect_buf, &["en", "zh", "ja"]));
                let (lang, p) = guess.unwrap_or_else(|| ("en".to_string(), 0.0));
                if p < 0.55 && buf_sec < 6.0 && !finishing {
                    respond_json(req, 200, json!({
                        "commits": [], "refined": [], "detected": null,
                        "partial": {"src": "（正在识别输入语言…）", "mt": ""}
                    }));
                    return;
                }
                eprintln!("[subs] tinylid detected {lang} p={p:.3} after {buf_sec:.1}s");
                st.src = lang.clone();
                st.detected = Some((lang.clone(), p));
                let models = match load_asr(&lang) {
                    Ok(m) => m,
                    Err(e) => {
                        respond_json(req, 500, json!({"error": e}));
                        return;
                    }
                };
                let (_, code) = asr_spec(&lang).unwrap();
                match Session::new(models, code, Options::default()) {
                    Ok(s) => st.sess = Some(s),
                    Err(e) => {
                        respond_json(req, 500, json!({"error": e}));
                        return;
                    }
                }
                let buffered = std::mem::take(&mut st.detect_buf);
                let mut events = st.sess.as_mut().unwrap().push(&buffered);
                if finishing {
                    st.finished = true;
                    events.extend(st.sess.as_mut().unwrap().finish());
                }
                let out = process_events(&mut st, events);
                drop(st);
                respond_json(req, 200, out);
                return;
            }
            let events = if path == "/api/finish" {
                st.finished = true;
                st.sess.as_mut().unwrap().finish()
            } else {
                st.sess.as_mut().unwrap().push(&samples)
            };
            let out = process_events(&mut st, events);
            drop(st);
            if path == "/api/finish" {
                // Keep the session briefly so refined lines can be polled.
            }
            respond_json(req, 200, out);
        }
        ("GET", "/api/poll") => {
            let sid = query_param(&url, "session").unwrap_or_default();
            let state = sessions().lock().unwrap().get(&sid).cloned();
            match state {
                Some(s) => {
                    let st = s.lock().unwrap();
                    let refined: Vec<Value> = st.refined.lock().unwrap().drain(..).collect();
                    respond_json(req, 200, json!({"refined": refined}));
                }
                None => respond_json(req, 404, json!({"error": "unknown session"})),
            }
        }
        ("POST", "/api/translate") => {
            let v: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
            let src = v["src"].as_str().unwrap_or("en").to_string();
            let tgt = v["tgt"].as_str().unwrap_or("zh").to_string();
            let text = v["text"].as_str().unwrap_or("").to_string();
            let t = Instant::now();
            let berg = bergamot(&src, &tgt, &text);
            let berg_ms = t.elapsed().as_millis() as u64;
            let prev = match (v["prev_src"].as_str(), v["prev_mt"].as_str()) {
                (Some(a), Some(b)) => Some((a.to_string(), b.to_string())),
                _ => None,
            };
            let t = Instant::now();
            let hy = hymt_ctx(&src, &tgt, &text, prev);
            let hy_ms = t.elapsed().as_millis() as u64;
            respond_json(
                req,
                200,
                json!({
                    "bergamot": berg.as_ref().ok(),
                    "bergamot_error": berg.as_ref().err(),
                    "bergamot_ms": berg_ms,
                    "hymt": hy.as_ref().ok(),
                    "hymt_error": hy.as_ref().err(),
                    "hymt_ms": hy_ms
                }),
            );
        }
        _ => respond_json(req, 404, json!({"error": "not found"})),
    }
}

fn main() {
    let port: u16 = env_or("SUBS_PORT", "8090").parse().unwrap_or(8090);
    // Preload the common ASR model + Bergamot pair so first use is fast.
    std::thread::spawn(|| {
        let _ = load_lid();
        let _ = load_asr("en");
        let _ = bergamot("en", "zh", "hello");
        let _ = load_asr("zh");
        let _ = load_asr("ja");
    });
    let server = tiny_http::Server::http(("0.0.0.0", port)).expect("bind");
    eprintln!("[subs] listening on 0.0.0.0:{port}");
    let server = Arc::new(server);
    for req in server.incoming_requests() {
        let _server = server.clone();
        std::thread::spawn(move || handle(req));
    }
}
