# VSE-Rust（HSE 硬字幕提取）

视频硬字幕提取工具的 Rust 实现，脱胎于 [video-subtitle-extractor](https://github.com/YaoFANGUK/video-subtitle-extractor)（VSE）的混合方案设计。目标：**小巧、高效、安全**的 Windows x64 客户端。

## 特性

- **M0–M6 全流水线**：预检 → 字幕带检测 → 条带构建去重 → 网格编排 → 识别 → 后处理 → SRT/JSON；断点续跑（manifest 状态机 + 三级配置指纹防缓存错配）
- **默认内存模式**：图像中间产物与任务日志不落盘，只保留 manifest 等 KB 级 JSON；在设置中心「调试」开启调试模式（或 CLI `--debug`）后才写入全部中间 PNG 与 `run.log`。输出字幕按源视频名命名（`output/<视频名>.srt` / `.json`）
- **识别密度三档**：`default`（去重后代表帧）｜`adaptive`（短闪/低置信句逐帧识别后择优合并）｜`dense`（每帧识别后按句聚合去重）
- **检测零模型**：自研时域中值背景建模 + 前景差分（纯 Rust + ffmpeg 抽帧，M1 中值/差分/滤波 rayon 并行），M0–M3 不加载任何 OCR/VLM 模型；软字幕轨直接导出短路
- **双引擎识别**（统一 `Recognizer` trait）：
  - **快速档 `onnx`**：PP-OCRv6 det+rec 本地推理，DB 后处理 / CTC 解码 / 几何变换全部纯 Rust（零 C 依赖）；**v0.2.0 起默认 DirectML GPU 加速**（NVIDIA/AMD/Intel 显卡均可，无 GPU 自动回退 CPU），字幕条带短边缩放策略 + 低置信度自动重试
  - **v0.3.0 识别质量修正**：OCR 输入改为**彩色原帧的字幕区域裁切**（此前误送前景二值掩码，丢失笔画与颜色信息）；M2 去重改为**前景区域加权**比对，掩码只用于加权、不再作为识别输入
  - **质量档 `llama-server` / `openai`**：GLM-OCR Q4 本地 sidecar 或外部 OpenAI 兼容 API，网格拼图识别
- **三种形态**：CLI（`hse.exe`）、HTTP API（`hse-server.exe`，axum）、桌面 GUI（Tauri 2 + Svelte 5）
- **桌面 GUI**：**支持把视频文件直接拖放到主界面选片**（Tauri 原生拖放事件，格式校验 + 拖放反馈，也可点击「选择视频」）+ 可播放预览（播放/暂停/逐帧/进度条跳转，暂停时框选字幕区域；WebView2 不支持的编码自动降级 ffmpeg 抽帧）+ **设置中心**（23 项精度/速度/调试参数，含中文影响说明，单项/全部可恢复默认；**GPU 按显卡名称选择**，不再手填设备序号）+ 结果条目点击回跳预览核对 + **终止任务**（弹窗确认后协作式停止，保留已完成阶段缓存）+ 预览框下方两行实时显示视频解码/字幕识别实际调用设备：视频解码按实际后端显示 `D3D12VA@<显卡名称>` / `D3D11VA@<显卡名称>`（回退）/ `CPU`，字幕识别显示 `DirectML@<显卡名称>` / `CPU`（协议名均取真实生效值，写死 D3D11VA 的情况已修复）+ 设置中心「缓存与维护」一键清除全部历史任务存储
- **视频解码加速**：配置 `decode.mode` / 设置中心「视频解码方式」可选 CPU（默认）或 GPU（**默认 D3D12VA，探测失败自动回退 D3D11VA，仍失败回退 CPU**；按显卡友好名称列出本机可用设备；支持 H.264/HEVC/VP9/MPEG-2/VC-1/WMV3）。GPU 路径在 GPU 侧完成 `fps` 降采样与字幕 ROI 裁剪（VPP 源矩形）后只回读 ROI 小帧到 CPU，时间轴与 CPU 解码一致（硬解与 CPU 解码的 NV12/P010 帧逐字节一致，回读后像素仅有极小缩放/取整差异）；主链需随包 FFmpeg 为 hse7+（含 `d3d12va`/`scale_d3d12`/`setparams` 与修正后的裁剪补丁），旧版 hse6/hse5 会自动回退 D3D11VA（`scale_d3d11` 裁剪链）。不支持的编码、显卡或硬解失败自动降级并记录告警。仅 M1 检测全片顺序解码生效，M0 探测帧与 GUI 预览的 seek 抽帧固定走 CPU（实测 8 次 4K seek CPU 8.5s vs D3D12VA 11.1s，每次新起进程初始化 GPU 设备反而更慢）
- **v0.3.1 质量修复**：修正 ffmpeg crop 色度取偶导致的中间产物图像斜切/截断交换、OCR 阅读顺序不确定、时间轴采样间隔脱钩等 7 项缺陷，以及水印误抹字幕首尾字、det 输入双轴拉伸、网格假笔画等 5 项次要问题（详见提交 `6622fdd`）
- **v0.6.1 D3D12VA 生效修复**：修正 v0.6.0 中 GPU 解码始终回退 D3D11VA 的两个 bug——`scale_d3d12` 尺寸选项名（`w`/`h` 而非 `width`/`height`）写错、FFmpeg 裁剪补丁漏改 `SourceSizeRange`/`InputSample`（锁死输入全帧尺寸导致非全帧 ROI 裁剪 E_INVALIDARG）；FFmpeg 配方升至 hse7，GPU 模式现在真正默认走 D3D12VA
- **v0.6.0 GPU 管线与交互增强**：GPU 解码默认走 D3D12VA、失败回退 D3D11VA（自建 FFmpeg 配方 hse6：启用 d3d12va hwaccel + `scale_d3d12`/`setparams` 与 ROI 裁剪补丁，GPU 侧裁剪只回读小帧）；识别批大小改为跨条带合并后分批、`rec_batch` 上限 1000（此前单条带单文本框导致批恒为 1）；新增「终止任务」（协作式停止、保留已完成阶段）与设置中心「缓存与维护」一键清除历史任务；主界面实时显示真实生效的解码/识别设备（`D3D12VA@`/`D3D11VA@`/`CPU`、`DirectML@`/`CPU`）；CI/Release 改为单次 tauri 构建并升级 action 至 Node 24
- **v0.5.1 GPU 硬解与 DirectML 推理修复**：新增全局 `decode.mode`（CPU / GPU D3D11VA，按显卡友好名称选择本机设备），自建 FFmpeg 配方 hse5（D3D11VA 硬解 + GPU 侧 `fps` 降采样与 ROI 裁剪 + `hwdownload`，只回读 ROI 小帧）；ONNX Runtime 改用 DirectML 版（NuGet `Microsoft.ML.OnnxRuntime.DirectML` 1.22.0，修复 GPU 推理静默回退 CPU 的假阳性）；PP-OCRv6 / ONNX Runtime / DirectML 由本仓库 `deps-v2` 镜像分发，仅首次从上游下载
- **v0.4.0 效率与体验**：默认内存模式不再落盘中间图像与任务日志（设置中心「调试」或 `--debug` 可恢复全量落盘）；字幕按源视频名输出；M1 中值/差分/滤波 rayon 并行、GUI 预检抽帧并行、短字幕检出阈值优化；新增 `default / adaptive / dense` 三档识别密度
- **许可干净**：ffmpeg 为**本仓库自建的精简 LGPL 构建**（按 HSE 实际调用做组件白名单，含 D3D12VA + D3D11VA 硬件解码与 GPU 侧裁剪滤镜，补丁源码见 `scripts/patches/`，约 23 MB，原第三方全量包 265.62MB，缩减约 91%）；ONNX Runtime DirectML 版 MIT；DirectML MIT；PP-OCRv6 Apache-2.0；GPLv2 的 VideoSubFinder 仅作可选外挂、不随包分发（见 `THIRD_PARTY_NOTICES.md`）

## 文档索引

- [技术路线](docs/Rust硬字幕提取工具-技术路线.md) — 目标、决策、里程碑、验收指标
- [外部资产准备清单](docs/外部资产准备清单.md) — 资产下载与发布包布局
- [未修复项与后续待办](docs/未修复项与后续待办.md) — 尚未闭环事项
- [CI-Release 操作备忘](docs/CI-Release操作备忘.md) — workflow 逻辑与发布约束

## 仓库结构

```
crates/
  hse-core/       契约 struct、配置、manifest 状态机、工作目录、错误码
  hse-video/      M0 预检（ffprobe）+ ffmpeg rawvideo 管道解码（CPU / GPU：D3D12VA 默认，D3D11VA 回退）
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
docs/             技术路线、资产清单、未修复项、CI-Release 备忘
.github/workflows CI（测试门禁 + 一次编译出便携包与安装器）
                  Release（优先复用同 commit 的 CI 产物；无产物才回退完整构建）
                  FFmpeg（精简 LGPL 构建：交叉编译 → Windows 冒烟 → 独立 tag）
                  External Dependencies Mirror（deps-v2：首次下载上游并打包回填，之后只走镜像）
```

## 外部资产（运行前必需）

仓库只含源码。快速档需要 4 类资产，**下载与放置详见 [`docs/外部资产准备清单.md`](docs/外部资产准备清单.md)**：

| 资产 | 放置目录 |
|---|---|
| ffmpeg.exe + ffprobe.exe（自建精简 LGPL 构建，静态链接无第三方 DLL） | `third_party/ffmpeg/` |
| onnxruntime.dll **1.22.0 DirectML 版**（含 DmlExecutionProvider，与 ort 2.0.0-rc.10 配套，版本红线） | `third_party/onnxruntime/` |
| DirectML.dll **1.15.x**（GPU 加速运行库，MIT，约 18MB；CPU 模式可缺省） | `third_party/directml/`（或 exe 同目录） |
| PP-OCRv6 **tiny / small / medium** det+rec 共 6 套（各含 inference.onnx + inference.yml） | `third_party/models/PP-OCRv6_<档位>_<det\|rec>_onnx/` |

一键准备（逐文件字节数 + SHA256 校验）：

```powershell
pwsh scripts/fetch-ffmpeg.ps1 -Dest third_party/ffmpeg           # 自建精简包（体积以清单为准）
pwsh scripts/fetch-models.ps1 -Dest third_party/models           # 三档全下，约 168MiB（deps-v2 镜像）
pwsh scripts/fetch-models.ps1 -Dest third_party/models -Tiers small
pwsh scripts/fetch-runtime.ps1 -Component ort -Dest third_party/onnxruntime
pwsh scripts/fetch-runtime.ps1 -Component directml -Dest third_party/onnxruntime
```

> PP-OCRv6 / ONNX Runtime / DirectML 与 FFmpeg 一样走自托管镜像：首次由 CI 的
> `deps.yml` 从原始链接下载一次并发布到本仓库 `deps-v2` Release，之后所有
> CI / Release / 本地只从镜像下载并校验，避免重复请求上游被限流或上游变更失败。

> FFmpeg 产物清单 `scripts/ffmpeg-asset.psd1` 的校验值由首次 CI **自动引导回填**：
> 检测到未回填时自动调用 `ffmpeg.yml` 构建+冒烟+发布，并把实测值以 `[skip ci]`
> 提交写回清单，无需人工步骤。未回填窗口内 fetch 脚本会拒绝下载（不放行未校验二进制）。
> 本地已有可用 ffmpeg 时，直接设 `HSE_FFMPEG` / `HSE_FFPROBE` 即可。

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
hse extract --video 视频.mp4                    # 默认内存模式 → work/output/视频.srt（--debug 保留中间文件与日志）
hse init-config --video 视频.mp4                # 生成 config.json 模板后按需修改
hse-server --port 8787                          # HTTP API
```

GUI：选择视频（**直接把文件拖进窗口**或点击右上角「选择视频」）→ 预检（可播放预览：空格播放/暂停、←/→逐帧、进度条跳转；暂停时拖动框选字幕带，不框选则自动定位）→ 选引擎档位（⚙设置中心可调设备/精度/速度参数）→ 开始提取 → 结果列表点击回跳画面核对 → 复制/导出字幕。

## CI / Release 测试门禁

- **ci.yml**（push/PR）：
  - `check`：manifest 自洽（硬）→ fmt/clippy（软）→ `cargo test --workspace`（硬）
    → 下载 ORT 1.22.0 + **三档模型** → **逐档** ONNX 真实推理冒烟（硬）
  - `package`：**一次编译**出 CLI + server + desktop → NSIS 打包复用同一批产物
    → 校验 zip 内 **29 项**必需资产齐全、模型与 FFmpeg 字节数一致
    → 上传便携包与安装器（retention 14 天）
- **release.yml**（tag `v*` / 手动）：
  - **主路径**：同 commit 的 CI 已成功且产物齐全 → **直接复用产物发布**，
    不重复构建、不重复测试（复用前仍过一遍完整性自检）
  - **回退路径**：无可用 CI 产物时，独立 **smoke job 前置**（全部单测 + **三档** ONNX 冒烟），
    任一档失败则不构建、不发布
- **ffmpeg.yml**（构建配方变更 / 手动）：交叉编译 → PE 静态自检 →
  Windows 功能冒烟（抽帧字节数精确匹配、软字幕内容往返、hwdownload/scale_d3d11/scale_d3d12/setparams 滤镜与 D3D12VA/D3D11VA GPU 滤镜链检查、许可与体积门禁）→ 独立 tag 发布

便携包与安装器同源同字节（同一 job、同一次编译），这是 Release 复用产物的前提。

三档必须逐档冒烟：det 后处理参数与 rec 字典长度各不相同
（tiny 6906 / small 18710 / medium 18710 类），只测默认档会漏掉换档失配。

## 许可

本项目源码 Apache-2.0（见 `LICENSE`）。随包第三方组件许可见 `THIRD_PARTY_NOTICES.md`、
发布包内 `licenses/`（FFmpeg LGPL 与 dav1d/zlib/bzip2）、`BUILD-INFO.txt`（源码 URL + SHA256
与完整 configure 行）、`ONNXRUNTIME_LICENSE`、`DIRECTML_LICENSE`。