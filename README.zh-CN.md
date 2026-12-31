# 实时双语字幕

[English](README.md) | **简体中文**

自托管的实时双语字幕：流式语音识别 + 即时翻译 + 大模型整句精修，
全部跑在一台小 CPU 服务器上（4 vCPU / 8 GiB 足够）。浏览器只负责
采集音频和显示字幕，客户端不跑任何模型。

## 工作原理

```
浏览器（麦克风 / 标签页音频）
  │  每 240 ms 一片 16 kHz int16 PCM，HTTP POST
  │  （自适应合并：积压的切片合并进下一个 POST，
  │   即使往返延迟超过切片间隔，字幕滞后也不会无限增长）
  ▼
subs-server（单个 Rust 二进制）
  ├─ TinyASR（原生）          流式逐词输出 → 整句定稿
  ├─ Bergamot / Firefox MT   实时行即时翻译（约 10–20 ms）
  └─ Hy-MT3-1.8B（llama.cpp）异步整句精修，带上一句上下文，
                              覆盖即时译文
```

- **实时行**：逐词更新的原文 + Bergamot 即时译文。
- **历史列表**：每句定稿先显示 Bergamot 译文，随后被 Hy-MT 精修版
  覆盖（带徽标）。精修时带上一句上下文，口语如 "Hell yeah" 能译成
  「太对了」而不是字面直译。
- 中日文标点自动转全角（小数、时间等数字间标点保留，如 3.5、8:15）。
- **输入语言可选自动检测或指定**：下拉框选择自动检测（TinyLID，
  Whisper-tiny 编码器）或固定输入语言；输出为 `zh` / `en` / `ja`。
  自动模式下前约 3 秒音频先缓冲，在英/中/日中
  分类判定后回放进对应的 ASR 模型，开头的话不丢失。识别结果在会话
  内锁定，换输入语言需重启会话。输入输出同语言时原文直通。
- 输入来源：麦克风，或通过 `getDisplayMedia` 共享标签页/系统音频
  （共享正在播放视频的标签页即可实时出字幕）。
- 支持 SRT 导出、每句时间戳、状态栏实时延迟显示。
- API 由访问 key 保护（`X-Key` 请求头）；最多 2 个并发会话。

## 实测延迟

以实时速度喂入 75 秒英文视频音频、经公网入口的测试（包含代理往返）：

| 指标 | 数值 |
|---|---|
| 音频 POST 往返 | 中位 229 ms，p90 331 ms |
| 队列积压（字幕滞后） | 中位 0.24 秒，不随时间增长 |
| 整句定稿延迟 | 句末后中位 1.24 秒 |
| Bergamot 即时翻译 | 9–21 ms |
| Hy-MT 精修 | 多为 400–900 ms（异步，不挡实时行） |

服务器端单片处理 20–97 ms；实时行端到端滞后主要由网络往返和
切片间隔决定。

## Docker 部署（推荐）

一个容器跑全部：subs-server + llama-server（Hy-MT3-1.8B 精修），
基于官方 llama.cpp server 镜像构建。模型**不在**镜像和仓库里——
先把模型包下载到你的机器上解压，compose 会把该目录映射进容器。

**第 1 步 — 克隆仓库，下载模型**

模型包：[realtime-bilingual-subs-models.tar.gz（Google Drive）](https://drive.google.com/file/d/1IQheotKleA-eB82d3TkosYPupt_qKktT/view?usp=drivesdk)
（SHA-256：`9776170d75733c826a57d2a9f3aef0cbb9cec25e5f1f01a8ff4fb6c950c66052`）

```bash
git clone https://github.com/CaptBot/realtime-bilingual-subs
cd realtime-bilingual-subs

# 下载模型包（也可以用上面的 Drive 链接在浏览器里下）
curl -L -o realtime-bilingual-subs-models.tar.gz \
  "https://drive.usercontent.google.com/download?id=1IQheotKleA-eB82d3TkosYPupt_qKktT&export=download&confirm=t"

# 解压到项目目录 -> 生成 ./subs-data/models/
tar xzf realtime-bilingual-subs-models.tar.gz
ls subs-data/models/
# en-ru-uk.tzf  zh.tzf  ja.tzf  silero_vad.onnx  tinylid.bin  Hy-MT3-1.8B-Q4_K_M.gguf
```

**第 2 步 — 启动容器**

`docker-compose.yml` 把你机器上的 `./subs-data` 映射到单容器内部的
`/data`（模型、Bergamot 缓存、访问 key 都在里面，重建容器不丢失）：

```bash
docker compose up -d --build
docker compose logs -f        # 看到 "listening on 0.0.0.0:8090" 即启动完成
curl http://localhost:8090/health
```

**第 3 步 — 打开界面：URL 和 key**

- URL（本机）：`http://localhost:8090/`
  局域网其他设备：`http://<机器IP>:8090/`
  （麦克风/标签页音频采集需要 HTTPS 或 localhost，远程使用请在前面
  套一层 TLS 反向代理。）
- Key：如果你在 `docker-compose.yml` 里设了 `SUBS_KEY`，key 就是它；
  没设则首次启动自动生成，这样查：

  ```bash
  cat subs-data/config/key        # 宿主机上，docker-compose.yml 同目录
  docker compose logs | grep "Generated access key"   # 或从日志里看
  ```

- 第一次访问把 key 拼在 URL 后面打开一次，页面会存入 localStorage
  并从地址栏抹掉：

  ```
  http://localhost:8090/#key=<把key粘在这里>
  ```

  之后该浏览器直接打开 `http://localhost:8090/` 即可。
  API 调用用同一把 key，放在 `X-Key` 请求头。

## 非 Docker 部署

要求：带 systemd 用户会话的 Linux、Rust 工具链、`curl`、`openssl`，
以及 llama.cpp 的 `llama-server` 二进制。

```bash
# 把 server/ 拷到目标机器，例如 /data/subs/src/server，然后：
bash server/deploy.sh
```

`deploy.sh` 是幂等的。它会下载 TinyASR/TinyLID 模型和
Hy-MT3-1.8B Q4_K_M GGUF，构建 `subs-server`，生成访问 key
（`$SUBS_ROOT/config/key`，权限 600），并安装两个 systemd 用户服务
（`subs`、`subs-hymt`）。Bergamot/Firefox 模型由
[fxtranslate](https://github.com/XapaJIaMnu/fxtranslate) 引擎在首次
使用时自动下载。

配置（环境变量，由 deploy 写入 `$SUBS_ROOT/config/env`）：

| 变量 | 默认值 | 含义 |
|---|---|---|
| `SUBS_KEY` | 自动生成 | API 访问 key |
| `SUBS_PORT` | `8090` | HTTP 端口 |
| `SUBS_MODELS` | `$SUBS_ROOT/models` | TinyASR 模型目录 |
| `HYMT_URL` | `http://127.0.0.1:8082` | llama-server 地址 |
| `SUBS_ROOT` | `/data/subs` | 安装根目录（部署时） |
| `LLAMA_SERVER` | PATH 查找 | llama-server 二进制（部署时） |

浏览器打开一次 `http://<host>:8090/#key=<你的key>`，key 会存入
localStorage 并从地址栏抹掉。

## API

所有 `/api/*` 端点都需要 `X-Key` 请求头。网页底部有折叠的
「API 接口协议与调用示例」面板，含完整协议说明与 curl / Python 示例。

| 端点 | 说明 |
|---|---|
| `POST /api/session` | `{src: "auto", tgt}` → `{session}`（src 也可写死 `en`/`zh`/`ja`） |
| `POST /api/chunk?session=…` | 原始 16 kHz int16 PCM → `{partial, commits, refined, detected}` |
| `GET /api/poll?session=…` | 取已完成的精修结果 |
| `POST /api/finish?session=…` | 结束会话，冲出最后一句 |
| `POST /api/translate` | 纯文本翻译：`{src, tgt, text}` → Bergamot + Hy-MT 结果及耗时 |
| `GET /health` | 已加载模型与 Hy-MT 状态（免 key） |

## 限制

- 每个会话一种 ASR 语言（TinyASR 单语言模型）；自动识别在前几秒
  锁定，混合语言讲话需重启会话切换。
- 专有名词/产品名可能识别错误（暂无热词表）。
- 传输是 HTTP POST 而非 WebSocket；代理抖动会造成短暂滞后尖峰，
  随后自动追回。

## 致谢

- [TinyASR](https://github.com/dkaraush/tinyasr) — 流式语音识别（Apache-2.0），含 TinyLID 语言识别
- [Bergamot / Firefox Translations](https://github.com/mozilla/translations)
  模型，经 [fxtranslate](https://github.com/XapaJIaMnu/fxtranslate) 运行
- [Hy-MT3-1.8B](https://huggingface.co/tencent/Hy-MT3-1.8B-GGUF) — 腾讯
  翻译模型，由 [llama.cpp](https://github.com/ggml-org/llama.cpp) 服务
