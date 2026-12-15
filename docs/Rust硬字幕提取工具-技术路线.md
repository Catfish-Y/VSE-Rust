# Rust 硬字幕提取工具 · 开发思路与技术路线

| 项目 | 内容 |
|---|---|
| 文档版本 | v1.0 |
| 日期 | 2026-12-14 |
| 状态 | 已确认关键决策，可启动开发 |
| 项目根目录 | `D:/VSCode/VSE-Rust` |
| 参考代码 | `D:/VSCode/video-subtitle-extractor-main`（VSE 3.1.0，Apache-2.0） |
| 依据文档 | 《硬字幕提取混合方案技术设计文档》v1.0、《硬字幕提取混合方案-开发需求清单》v1.0 |

> **v0.3.0 实现偏差说明（2026-12-15）**：本文档为立项期设计，以下三处实现已按实测调整，
> 以代码与 `docs/外部资产准备清单.md` 为准：
> 1. **M1 不做二值化**：原设计的「CLAHE+自适应二值化」会把 OCR 输入变成二值掩码，
>    丢失笔画灰度与颜色，实测识别质量差。现改为**落盘彩色原帧**供 OCR，
>    前景掩码只用于检测判定与 M2 去重加权（`hse-detect/src/imgproc.rs` 顶部有说明）。
> 2. **ffmpeg 不用共享库绑定**：改为子进程调用**本仓库自建的精简 LGPL 静态构建**
>    （组件白名单，实测 23.01MB），零 C 绑定、零第三方 DLL 依赖。
> 3. **模型三档全部随包**：tiny/small/medium 共 6 套（168MiB），不再是「按需下载」。

---

## 1. 已确认的关键决策

| 编号 | 决策点 | 结论 |
|---|---|---|
| D1 | 识别引擎策略 | **双引擎同时开发**：ONNX PP-OCRv6（快速档）与本地 VLM GLM-OCR（质量档）并行，统一 `Recognizer` trait 可插拔 |
| D2 | 客户端形态 | **CLI + Tauri 2 桌面**：核心为 Rust CLI 二进制，GUI 用 Tauri 2（系统 WebView），安装包 10MB 级 |
| D3 | VideoSubFinder | **自研为主，VSF 可选外挂**：默认纯 Rust 探测器；用户自行放置 VSF 时可启用加速；不随包分发 GPLv2 二进制 |
| D4 | 平台优先级 | **Windows 优先，CPU + DirectML**；Linux/macOS 二期 |

## 2. 现状与重写动机

### 2.1 VSE 3.1.0 参考项目盘点

- 架构：Python + PySide6 GUI + ONNX Runtime（CPU/DML）+ PP-OCRv6 六档模型（169MB）+ 外挂 VideoSubFinder.exe / ffmpeg。
- 可移植资产（Apache-2.0，算法蓝本）：
  - `backend/main.py`（1111 行）：抽帧、OCR 调度、去重、分句、输出全流程；
  - `backend/tools/onnx_ocr.py`（536 行）：PP-OCRv6 ONNX 前后处理（det DB 后处理、rec CTC 解码）；
  - `backend/tools/video_decoder.py`（821 行）：硬解探测（D3D11/QSV/NVDEC）、失败回退；
  - `backend/tools/reformat.py`：分词、typoMap 替换、标点规范化；
  - `backend/sushi/`：时间轴平移同步（二期可选移植）；
  - `models/PP-OCRv6_*_onnx`：现成 ONNX 模型，直接复用。
- 痛点：Python 运行时 + Qt + onnxruntime 整包数百 MB；多进程架构复杂；GPLv2 的 VSF 耦合。

### 2.2 重写目标

以 Rust 落地设计文档的「混合方案」（M0–M3 纯 CPU 检测 + M4 可插拔识别），达成：

- **小巧**：核心二进制 ~15–30MB + ffmpeg 共享库 ~30MB；模型按需下载（OCR 快速档 ~20MB / GLM-OCR Q4 ~600MB）；GUI 壳 ~10MB 级。
- **高效**：无 GC、rayon 帧级并行、检测阶段零模型、VLM 常驻 + 网格拼接（推理调用减少 ~97%）。
- **安全**：内存安全、Tauri 沙箱、全程离线（NFR-10）、GPLv2 依赖进程隔离且不分发。

## 3. 总体架构

```
客户端层    CLI（clap） │ Tauri 2 桌面 │ HTTP API（axum，二期）
              └──────────────┬──────────────┘
Rust 核心   编排状态机（manifest.json 断点续跑 / config schema 校验）
            M0 预检 → M1 检测 → M2 条带 → M3 网格 → M4 识别 → M5 后处理 → M6 输出
            M0–M3、M5–M6 纯 CPU，绝不加载模型；M4 唯一模型阶段
              └──────────────┬──────────────┘
识别引擎层  trait Recognizer { recognize(image) -> Vec<CellText> }
            ① ort + PP-OCRv6（CPU/DML，快速档）
            ② llama.cpp sidecar + GLM-OCR Q4（常驻 llama-server，质量档）
            ③ 外部 OpenAI 兼容 API（vLLM/Ollama/内网，二期可选）
外部依赖    ffmpeg 共享库（LGPL） │ image/imageproc（纯 Rust） │ VSF（GPLv2 可选外挂）
```

工作目录结构、config/manifest/strips/grids JSON 契约**严格沿用设计文档 §2.4 与 §4**，保证中间产物可检视（NFR-07）、断点续跑（FR-INT-01）、验收标准可逐条对应。

## 4. 技术选型

| 层 | 选型 | 理由 |
|---|---|---|
| 视频解码/探测/软字幕导出 | `ffmpeg-next`（LGPL 共享库绑定） | 硬解、seek 抽帧、ffprobe 等价能力一站式；比纯 Rust 解码器成熟 |
| 图像处理 | `image` + `imageproc` + 自写核心算法 | pHash、SSIM、逐行差分、CLAHE、自适应二值化自实现（算法简单，避免绑 OpenCV 大库） |
| 传统 OCR | `ort`（ONNX Runtime Rust 绑定） | 直接复用 VSE 的 PP-OCRv6 ONNX 模型；CPU/DirectML EP |
| 本地 VLM | llama.cpp `llama-server` sidecar（MIT） | GLM-OCR Q4 CPU 可跑；常驻满足 FR-M4-01；崩溃隔离；二期可评估 `llama-cpp-2` 进程内绑定 |
| 并行/异步 | `rayon` + `tokio` | 帧级数据并行 + 异步 IO / sidecar 生命周期管理 |
| CLI | `clap` + `indicatif` | `subtitle-extract --video --config --output-dir --format --verbose`（FR-M6-04） |
| GUI | Tauri 2 + 轻量前端（Solid/Svelte） | 系统 WebView，安装包最小；进度经 Tauri event 推送 |
| HTTP API | `axum`（二期） | `POST /api/v1/extract`、`GET /api/v1/task/<id>` |
| 配置/契约 | `serde` + `jsonschema` | FR-INT-02、FR-DC-01~08 |
| 文本相似度/清洗 | `strsim`（Levenshtein/Jaro）+ `regex` | FR-M5-01/02，对齐 VSE reformat.py 行为 |
| 日志 | `tracing` + `tracing-subscriber` | 每阶段起止/耗时/产物路径（NFR-06） |
| 错误处理 | `thiserror`（库）+ `anyhow`（应用） | 错误码规范：UnsupportedVideoError / RecognitionFormatError 等 |

## 5. Workspace 布局

```
VSE-Rust/
├── Cargo.toml                  # workspace
├── crates/
│   ├── hse-core/               # 契约类型 + 编排状态机 + manifest（无重依赖）
│   ├── hse-video/              # ffmpeg 解码/探测/抽帧/软字幕导出（M0）
│   ├── hse-detect/             # 逐行差分 ROI + 帧筛选 + 背景剥离 + 水印标记（M1）
│   ├── hse-strip/              # pHash/SSIM 去重 + 分句 + 条带（M2）
│   ├── hse-grid/               # 网格拼接 + 映射表（M3）
│   ├── hse-recognize/          # Recognizer trait + onnx 引擎 + llama sidecar + openai 客户端（M4）
│   ├── hse-post/               # 合并/清洗/时间轴校准（M5）
│   ├── hse-output/             # SRT/JSON/ASS 写出（M6）
│   └── hse-cli/                # CLI 入口，串联全流程
├── app/                        # Tauri 2 桌面壳（src-tauri 复用 crates + 前端）
├── docs/                       # 本文档、契约 schema、ADR
├── tests/                      # 集成测试 + 测试集清单（TC-01~12）
└── third_party/                # ffmpeg 共享库、可选 VSF（不入库，下载脚本获取）
```

设计要点：`hse-core` 只含类型与状态机，各阶段 crate 依赖单向（core ← video ← detect ← strip ← grid ← recognize ← post ← output），可独立单测、mock 联调。

## 6. 关键算法移植对照

| Rust 模块 | VSE 蓝本 | 设计文档依据 | 注意事项 |
|---|---|---|---|
| M0 probe_band 逐行差分 | 新写（VSE 无此能力） | §5.1 | 75 分位阈值、最小高度 24px；**禁用 edgeDensity/strongContrast 判字**（FR-M0-04） |
| M1 背景剥离 | VSF ccti 优先 → 自研时域中值背景 + 前景差分 | FR-M1-04 | 自研为默认路径（D3 决策）。**v0.3.0：落盘彩色原帧供 OCR，掩码只作判定/加权，不二值化** |
| M2 pHash/SSIM 去重 | main.py 相似度逻辑 + Levenshtein | §5.2 | **v0.3.0：前景区域加权比对**（掩码作权重，原帧作内容）；短闪字幕标记 short_flash |
| M4 ONNX 前后处理 | onnx_ocr.py（DB 后处理 + CTC 解码） | — | ✅ 已用 ort 重写；轮廓追踪（Suzuki-Abe 简化外轮廓）/凸包+旋转卡壳/凸多边形偏移/透视变换均纯 Rust 自实现（geom.rs），零 C 依赖 |
| M4 VLM 网格识别 | 新写 | §3 M4 Prompt 模板 | temperature 0.2，失败降 0.1 重试一次；Schema 校验 + missing 标记 |
| M5 清洗/typoMap | reformat.py | FR-M5-02 | 规则命中计数写日志 |
| M5 时间轴校准 | main.py 输出段 | §5.4 | endT = 末帧 + 采样间隔；间隔 <0.3s 合并 |

## 7. 里程碑计划（双引擎并行）

| 里程碑 | 内容 | 对应需求包 | 并行关系 |
|---|---|---|---|
| M-A 骨架 | workspace、契约 struct + schema、状态机、CLI 框架、tracing | A | 起点 |
| M-B 检测链路 | M0 预检/软字幕导出 → M1 自研探测器 → M2 条带去重 → M3 网格 | B + C | 与 M-C 并行 |
| M-C1 ONNX 引擎 ✅ | ort 集成 + PP-OCRv6 前后处理移植 + DML EP | D（快速档） | 代码完成（2026-12-14）：纯 Rust 几何/CTC/字典（geom/imgops/dict/onnx.rs），ort 2 load-dynamic，CPU 先行 + directml feature；runtime=onnx 强制逐条带模式 + manifest config_hash 防缓存错配；CI/Release 下载 ORT 1.22.0 DLL（与 ort 2.0.0-rc.10 配套，版本红线）+ **tiny/small/medium 三档模型全部随包**（ModelScope 官方 ONNX 源，12 文件已实测 200 + SHA256 校验，合计 168MiB；共享脚本 scripts/fetch-models.ps1 + models.psd1 为单一事实来源）。det 参数与 rec 字典逐档从 inference.yml 自动读取；CI/Release **逐档**真实推理冒烟，产物校验 29 项（v0.3.0 起含 FFmpeg 许可与 BUILD-INFO）。ort rc.10 关键 API 已对照 docs.rs 逐项核实；待首次构建验证 |
| M-C2 VLM 引擎 | llama-server sidecar 管理（健康检查/常驻/重启）+ GLM-OCR Q4 + Prompt + Schema 校验 | D（质量档） | 与 M-C1 并行 |
| M-D 输出闭环 | M5 合并清洗校准 + M6 SRT/JSON + 断点续跑 + 异常降级（FR-ERR-01~08） | E + F | 依赖 B/C |
| M-E 客户端 | Tauri 2 壳（任务列表/选区/进度）+ HTTP API | FR-M6-04 | 依赖 D |
| M-F 验收 | 测试集 TC-01~12、CER/时间轴/性能对标 NFR-01~04 | H | 依赖 E |
| 二期 | ASS 输出、剧本对齐、sushi 时间轴同步移植、Linux/macOS、备用模型切换增强 | I + G | — |

关键路径：A → B/C → D → E → F（与需求清单 §6 一致，D 拆为 C1/C2 双引擎并行）。

## 8. 验收指标（沿用需求清单）

- 标准影视剧 CER ≤ 0.08；花字/艺术字 CER ≤ 0.20（VLM 档相对纯 OCR 下降 ≥30%）
- 时间轴误差 ≤ 0.5s（95 分位）；SRT 可被 VLC/PotPlayer 加载
- 10 分钟 1080p：CPU ≤ 5 分钟、GPU ≤ 2 分钟；峰值内存 ≤ 4GB、显存 ≤ 4GB
- 无字幕视频：空 SRT + 告警，不静默成功；损坏视频：明确错误码
- 全程离线（模型下载除外）；路径含中文/空格全流程正常

## 9. 风险与对策

| 风险 | 影响 | 对策 |
|---|---|---|
| 自研探测器召回率不达标（≥85%） | M1 质量 | 先以 VSF 输出为基准做对照测试集；不达标时优化判据（位置固定+高频变化），VSF 外挂兜底 |
| ort 的 DirectML EP 在 Rust 侧配置踩坑 | 快速档性能 | 一期先 CPU 跑通，DML 作为 feature flag 增量启用；参考 VSE hardware_accelerator.py 设备枚举逻辑 |
| GLM-OCR Q4 的 llama.cpp 支持度/多模态投影文件（mmproj）可用性 | 质量档 | M-C2 第一步做模型可用性验证（spike），不可用则按 FR-M4-02 换 HyOCR-1.5 或 PaddleOCR-VL |
| ffmpeg-next 绑定构建复杂（Windows MSVC） | 骨架进度 | **已规避**：不用 C 绑定，改子进程调用自建精简 LGPL 静态构建（`scripts/build-ffmpeg.sh`），环境变量 HSE_FFMPEG/HSE_FFPROBE 可覆盖 |
| SSIM/pHash 自实现与 Python 版数值偏差 | 去重阈值漂移 | 用 VSE 中间产物做金标准回归测试，阈值可配置 |
| Tauri WebView2 运行时依赖 | 分发体积 | Win10/11 多数已内置；安装包提供 evergreen bootstrapper 兜底 |

## 10. 启动前准备清单

1. 安装 rustup（stable-x86_64-pc-windows-msvc）+ VS Build Tools（含 C++ 工作负载）
2. 获取 ffmpeg（`pwsh scripts/fetch-ffmpeg.ps1 -Dest third_party/ffmpeg`，自建精简 LGPL 构建）
3. 复用 VSE `models/PP-OCRv6_small_*_onnx` 作为快速档首发模型
4. 下载 GLM-OCR Q4 GGUF + mmproj（M-C2 spike 验证）
5. 准备 ≥3 段测试视频（标准影视剧/花字/无字幕）用于早期回归
6. `cargo init` workspace，落 M-A 骨架
