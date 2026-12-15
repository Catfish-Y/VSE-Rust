# VSE-Rust（HSE 硬字幕提取）

视频硬字幕提取工具的 Rust 实现，脱胎于 [video-subtitle-extractor](https://github.com/YaoFANGUK/video-subtitle-extractor)（VSE）的混合方案设计。目标：**小巧、高效、安全**的 Windows x64 客户端。

## 特性

- **M0–M6 全流水线**：预检 → 字幕带检测 → 条带构建去重 → 网格编排 → 识别 → 后处理 → SRT/JSON；断点续跑（manifest 状态机 + 三级配置指纹防缓存错配）
- **检测零模型**：自研时域中值背景建模 + 前景差分（纯 Rust + ffmpeg 抽帧），M0–M3 不加载任何 OCR/VLM 模型；软字幕轨直接导出短路
- **双引擎识别**（统一 `Recognizer` trait）：
  - **快速档 `onnx`**：PP-OCRv6 det+rec 本地推理，DB 后处理 / CTC 解码 / 几何变换全部纯 Rust（零 C 依赖）；**v0.2.0 起默认 DirectML GPU 加速**（NVIDIA/AMD/Intel 显卡均可，无 GPU 自动回退 CPU），字幕条带短边缩放策略 + 低置信度自动重试
  - **质量档 `llama-server` / `openai`**：GLM-OCR Q4 本地 sidecar 或外部 OpenAI 兼容 API，网格拼图识别
- **三种形态**：CLI（`hse.exe`）、HTTP API（`hse-server.exe`，axum）、桌面 GUI（Tauri 2 + Svelte 5）
- **桌面 GUI**：可播放预览（播放/暂停/逐帧/进度条跳转，暂停时框选字幕区域；WebView2 不支持的编码自动降级 ffmpeg 抽帧）+ **设置中心**（20 项精度/速度参数，含中文影响说明，单项/全部可恢复默认）+ 结果条目点击回跳预览核对
- **许可干净**：ffmpeg 采用 BtbN win64-**lgpl** 构建；ONNX Runtime MIT；DirectML MIT；PP-OCRv6 Apache-2.0；GPLv2 的 VideoSubFinder 仅作可选外挂、不随包分发（见 `THIRD_PARTY_NOTICES.md`）

## 仓库结构

```
crates/
  hse-core/       契约 struct、配置、manifest 状态机、工作目录、错误码
  hse-video/      M0 预检（ffprobe）+ ffmpeg rawvideo 管道解码
  hse-detect/     M1 自研探测器（时域中值 + 差分）+ ROI 候选
  hse-strip/      M2 去重（pHash/SSIM）→ 分句 → 条带排版
  hse-grid/       M3 网格编排（VLM 档用；onnx 档强制逐条带 1x1）
  hse-recognize/  M4 识别层：onnx / openai / llama-server sidecar
  hse-post/       M5 合并、清洗、时间轴校准
  hse-output/     M6 SRT / JSON 输出
  hse-cli/        流水线编排 + CLI 入口
  hse-api/        HTTP 服务（任务提交/状态/产物）
app/              Tauri 2 桌面端（src-tauri 后端 + Svelte 前端）
third_party/      外部资产占位目录（二进制/模型不入库，见各目录 README）
docs/             技术路线、外部资产准备清单
.github/workflows CI（测试门禁）+ Release（smoke 前置 → 构建 → 产物校验 → 发布）
```

## 外部资产（运行前必需）

仓库只含源码。快速档需要 3 类资产，**下载与放置详见 [`docs/外部资产准备清单.md`](docs/外部资产准备清单.md)**：

| 资产 | 放置目录 |
|---|---|
| ffmpeg.exe + ffprobe.exe（BtbN win64-lgpl） | `third_party/ffmpeg/` |
| onnxruntime.dll **1.22.0**（与 ort 2.0.0-rc.10 配套，版本红线） | `third_party/onnxruntime/` |
| DirectML.dll **1.15.x**（GPU 加速运行库，MIT，约 18MB；CPU 模式可缺省） | `third_party/directml/`（或 exe 同目录） |
| PP-OCRv6 **tiny / small / medium** det+rec 共 6 套（各含 inference.onnx + inference.yml） | `third_party/models/PP-OCRv6_<档位>_<det\|rec>_onnx/` |

模型一键准备（ModelScope 官方源，逐文件 SHA256 校验）：

```powershell
pwsh scripts/fetch-models.ps1 -Dest third_party/models          # 三档全下，约 168MiB
pwsh scripts/fetch-models.ps1 -Dest third_party/models -Tiers small
```

> CI 与 Release 自动下载全部资产，**本地无需预先准备即可推送构建**。

本地运行环境变量（PowerShell，仓库根目录）：

```powershell
$env:HSE_FFMPEG         = "$PWD\third_party\ffmpeg\ffmpeg.exe"
$env:HSE_FFPROBE        = "$PWD\third_party\ffmpeg\ffprobe.exe"
$env:ORT_DYLIB_PATH     = "$PWD\third_party\onnxruntime\onnxruntime.dll"
$env:HSE_ONNX_MODEL_DIR = "$PWD\third_party\models"
```

发布包（CI 产出）中上述资产与 exe 同目录/`models/` 子目录，自动解析，无需环境变量。

## 构建与测试

仅面向 **Windows x64（MSVC）**。需要 Rust stable、Node 22（前端）。

```powershell
# 前端（Tauri 上下文需要 dist）
cd app; npm install; npm run build; cd ..

cargo test --workspace                          # 纯算法单测（无需 DLL/模型）
cargo test -p hse-recognize -- --ignored        # ONNX 真实推理冒烟（需资产就位）
cargo build --release -p hse-cli -p hse-api     # CLI + HTTP 服务
cd app; npx tauri build                         # 桌面端（NSIS）
```

## 使用

```powershell
hse extract --video 视频.mp4                    # 默认配置提取 → work/output/subtitles.srt
hse init-config --video 视频.mp4                # 生成 config.json 模板后按需修改
hse-server --port 8787                          # HTTP API
```

GUI：选择视频 → 预检（可播放预览：空格播放/暂停、←/→逐帧、进度条跳转；暂停时拖动框选字幕带，不框选则自动定位）→ 选引擎档位（⚙设置中心可调设备/精度/速度参数）→ 开始提取 → 结果列表点击回跳画面核对 → 复制/导出字幕。

## CI / Release 测试门禁

- **ci.yml**（push/PR）：fmt/clippy（软）→ `cargo test --workspace`（硬）→ 下载 ORT 1.22.0 + **三档模型** → **逐档** ONNX 真实推理冒烟（硬）→ 构建 CLI/桌面产物
- **release.yml**（tag `v*` / 手动）：独立 **smoke job 前置**（全部单测 + **三档** ONNX 冒烟），任一档失败则不构建、不发布；构建后校验 zip 内 **23 项**必需资产齐全（含 DirectML.dll 与其 LICENSE）、模型字节数一致才上传 Release

三档必须逐档冒烟：det 后处理参数与 rec 字典长度各不相同
（tiny 6906 / small 18710 / medium 18710 类），只测默认档会漏掉换档失配。

## 许可

本项目源码 Apache-2.0（见 `LICENSE`）。随包第三方组件许可见 `THIRD_PARTY_NOTICES.md` 与发布包内 `ONNXRUNTIME_LICENSE`。