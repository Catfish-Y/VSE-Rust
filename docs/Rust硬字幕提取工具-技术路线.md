# Rust 硬字幕提取工具 · 技术路线

| 项目 | 内容 |
|---|---|
| 文档版本 | v1.1（精简整理） |
| 项目根目录 | `D:/VSCode/VSE-Rust` |
| 当前状态 | v0.6.1（待发布）；未修复项见《未修复项与后续待办.md》 |
| 参考实现 | VSE 3.1.0（Apache-2.0） |
| 依据 | 《硬字幕提取混合方案技术设计文档》v1.0、《开发需求清单》v1.0 |

> 实现偏差（以代码与 `外部资产准备清单.md` 为准）：
> 1. M1 不做二值化——落盘彩色原帧供 OCR，掩码只作检测判定与 M2 前景加权。
> 2. ffmpeg 不用共享库绑定——子进程调用本仓库自建精简 LGPL 静态构建（23.01MB）。
> 3. tiny/small/medium 三档模型全部随包（168MiB）。

## 1 关键决策

| 编号 | 决策 |
|---|---|
| D1 | 双引擎：ONNX PP-OCRv6（快速档）+ 本地 VLM（质量档），统一 `Recognizer` trait |
| D2 | CLI + Tauri 2 桌面；HTTP API 已随 hse-api 落地 |
| D3 | 自研探测为主；GPLv2 的 VideoSubFinder 仅可选外挂、不分发 |
| D4 | Windows x64 优先，CPU + DirectML；Linux/macOS 二期 |

## 2 总体架构

```
CLI / Tauri 桌面 / HTTP API
        └─ 编排状态机（manifest 断点续跑 + 三级配置指纹）
           M0 预检 → M1 检测 → M2 条带 → M3 网格 → M4 识别 → M5 后处理 → M6 输出
           M0–M3、M5–M6 不加载模型；M4 为唯一模型阶段
        └─ Recognizer：onnx(PP-OCRv6) | llama-server | openai
外部：ffmpeg 子进程（精简 LGPL） / 可选 VSF
```

## 3 技术选型

| 层 | 选型 |
|---|---|
| 解码 / 探测 / 软字幕 | ffmpeg + ffprobe 子进程 rawvideo 管道（纯 std，零 C 绑定）；M1 全片解码可选 CPU / GPU（默认 D3D12VA，探测失败回退 D3D11VA；GPU 侧 fps+ROI 裁剪后仅回读 ROI，需 FFmpeg hse7+，D3D11VA 回退链兼容 hse5+）；M0/预览 seek 固定 CPU；不可用自动回退 CPU |
| 图像算法 | image/imageproc + 自写 pHash/SSIM/CLAHE/几何变换 |
| 传统 OCR | ort 2.0.0-rc.10 + PP-OCRv6 ONNX，CPU/DirectML |
| 本地 VLM | llama.cpp `llama-server` sidecar（常驻、崩溃隔离） |
| 并行 / 服务 | rayon、tokio、axum、clap、tracing、serde |
| GUI | Tauri 2 + Svelte 5 |
| 错误 | thiserror（库）+ anyhow（应用） |

## 4 目录

```
crates/ hse-{core,video,detect,strip,grid,recognize,post,output,cli,api}
app/    Tauri 2 桌面（src-tauri 后端 + Svelte 前端）
docs/   本文档、资产清单、未修复项、CI-Release 备忘
scripts/ 资产下载 / FFmpeg 构建 / 冒烟 / PE 归一化
third_party/ 二进制与模型占位（不入库）
```

工作目录的 config / manifest / strips / grids JSON 契约沿用设计文档 §2.4 与 §4，保证中间产物可检视与断点续跑。

## 5 算法对照

| 模块 | 当前实现 |
|---|---|
| M0 probe_band | 75 分位阈值、最小高度 24px，禁用 edgeDensity / strongContrast 判字 |
| M1 背景剥离 | 时域中值 + 前景差分；彩色原帧落盘，掩码只作判定 / 加权 |
| M2 去重 | 前景加权 pHash / SSIM；短闪标记 |
| M4 ONNX | DB 后处理 + CTC 解码 + 几何变换全纯 Rust，零 C 依赖 |
| M4 VLM | temperature 0.2，失败降 0.1 重试；Schema 校验 + missing 标记 |
| M5 清洗 / 时间轴 | 规则命中计数；按真实时间排序后合并，end_t 按实测间隔补偿 |

## 6 里程碑

| 里程碑 | 内容 | 状态 |
|---|---|---|
| M-A | workspace、契约、状态机、CLI、tracing | 完成 |
| M-B | M0→M1→M2→M3 | 完成；VSF 产物解析（M-B2）未做 |
| M-C1 | ONNX 引擎 + 三档模型 + DML | 完成，三档 CI 冒烟 |
| M-C2 | llama-server sidecar + GLM-OCR Q4 | 代码完成；模型可用性 spike 未做 |
| M-D | M5/M6、断点续跑、异常降级 | 完成 |
| M-E | Tauri 桌面 + HTTP API | 完成 |
| M-F | TC-01~12 验收 | 未做 |
| 二期 | ASS、剧本对齐、sushi 同步、Linux/macOS、备用模型增强 | 未做 |

## 7 验收指标（M-F 待执行）

- 标准影视剧 CER ≤ 0.08；花字/艺术字 CER ≤ 0.20（VLM 档相对纯 OCR 下降 ≥ 30%）。
- 时间轴误差 ≤ 0.5s（95 分位）；SRT 可被 VLC / PotPlayer 加载。
- 10 分钟 1080p：CPU ≤ 5 分钟、GPU ≤ 2 分钟；峰值内存 / 显存 ≤ 4GB。
- 无字幕输出空 SRT + 告警；损坏视频明确错误码；全程离线；中文 / 空格路径正常。

## 8 风险与对策

| 风险 | 对策 |
|---|---|
| 自研探测召回率不足（≥85%） | 以 VSF 输出做对照测试集；不达标优化位置 / 高频判据，VSF 外挂兜底 |
| GLM-OCR 的 llama.cpp 支持度 / mmproj 可用性 | M-C2 先做 spike；不可用换 HyOCR-1.5 或 PaddleOCR-VL |
| DirectML EP 配置踩坑 | CPU 先跑通，DML 作为 feature 增量启用；GPU 真机验证待做 |
| SSIM/pHash 与 Python 版数值偏差 | 用 VSE 中间产物做金标准回归，阈值可配置 |
| Tauri WebView2 依赖 | Win10/11 多数内置；安装包提供 bootstrapper 兜底 |

## 9 前置条件

Windows x64（MSVC）、Rust stable、Node 22。资产由 `scripts/fetch-ffmpeg.ps1` / `scripts/fetch-models.ps1` 一键准备，CI / Release 自动下载；操作约束见《CI-Release 操作备忘.md》。
