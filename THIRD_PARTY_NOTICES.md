# 第三方组件许可声明

本软件（HSE）自身代码采用 Apache-2.0 许可。发行包中捆绑或依赖的第三方组件如下：

| 组件 | 用途 | 许可 | 分发方式 |
|---|---|---|---|
| FFmpeg 9.1 / ffprobe（**本仓库自建精简 LGPL 构建**） | 视频解码/探测/软字幕导出 | LGPL-2.1-or-later（未启用 GPL / version3 / nonfree） | 随包携带独立可执行文件，经子进程调用，不构成链接 |
| dav1d 1.5.4 | AV1 软解码（FFmpeg 的 libdav1d 解码器） | BSD-2-Clause | **静态链接进 ffmpeg.exe**，附 `licenses/dav1d-COPYING` |
| zlib 1.3.1 | 压缩 moov（cmov）的 MP4 读取 | zlib License | **静态链接进 ffmpeg.exe**，附 `licenses/zlib-LICENSE` |
| bzip2 1.0.8 | bzlib 压缩轨道头的 MKV 读取 | BSD-like（bzip2 许可） | **静态链接进 ffmpeg.exe**，附 `licenses/bzip2-LICENSE` |
| llama.cpp / llama-server | 本地 VLM 推理（用户自备） | MIT | 不随包分发，用户自行下载 |
| GLM-OCR 模型权重 | 识别模型（用户自备） | MIT | 不随包分发 |
| VideoSubFinder（可选外挂） | 字幕帧检测加速（用户自备） | GPLv2 | 不随包分发；经子进程隔离调用 |
| ONNX Runtime 1.22.0 DirectML 版（onnxruntime.dll，取自 NuGet `Microsoft.ML.OnnxRuntime.DirectML`，与 ort rc.10 配套） | PP-OCRv6 ONNX 推理 + DirectML GPU 加速（快速档） | MIT | 随包携带 DLL（load-dynamic 运行时加载），附 ONNXRUNTIME_LICENSE |
| DirectML 1.15.x（DirectML.dll，微软） | ONNX Runtime DirectML EP 的 GPU 推理后端（DirectX 12） | MIT（Microsoft.AI.DirectML） | 随包携带 DLL，附 DIRECTML_LICENSE；device=cpu 时不加载 |
| PP-OCRv6 tiny/small/medium det+rec ONNX 模型（6 套） | 文本检测 + 识别（快速档，合计约 168MiB） | Apache-2.0（PaddlePaddle 官方，ModelScope 仓库标注 apache-2.0） | 随包携带 models/ 目录（每套 inference.onnx + inference.yml 字典） |
| ort crate（ONNX Runtime Rust 绑定） | 推理会话管理 | MIT / Apache-2.0 | 静态链接 |
| Tauri / WebView2 | 桌面壳 | MIT / Apache-2.0；WebView2 为微软组件 | NSIS 安装器内置 evergreen bootstrapper |
| Rust crates（serde/axum/image 等） | 基础库 | MIT / Apache-2.0 双许可为主 | 静态链接 |

## FFmpeg：为什么自建，以及如何取得对应源码

v0.3.0 起不再使用第三方现成包，改为**本仓库按组件白名单交叉编译**：

- 现成 LGPL 静态包（BtbN）两个 exe 合计约 **265MB**（各自静态链接同一套全量库）；
  shared 版只省约 14%，且部分社区构建是 GPLv3，与本项目分发不兼容。
- 社区精简包（约 23MB）白名单不匹配：有的缺 `rawvideo` muxer（抽帧直接失败），
  有的缺 `subrip`/`movtext` 解码器（软字幕导出失败）。
- 自建包只启用 HSE 实际调用的组件（容器 demuxer、视频/文字字幕解码器、
  `fps`/`crop`/`scale`/`format`/`hwdownload`/`scale_d3d11`/`scale_d3d12`/`setparams` 滤镜、
  `rawvideo`/`srt`/`webvtt` muxer，以及依赖 Windows 自带 d3d12/d3d11/dxgi 的
  D3D12VA（默认）+ D3D11VA（回退）硬件解码 hwaccel），
  关闭其余编码器（仅保留 rawvideo/subrip/srt/webvtt）、网络协议、设备与特效滤镜。
  两个 exe 合计约 **23MB**，相比上述全量包缩减约 **91%**。

HSE 对 FFmpeg 9.1 的改动（LGPL 允许修改，修改源码随仓库提供）：

- `scripts/patches/ffmpeg-scale-d3d11-hse.patch`（D3D11VA 回退链）：
  1. `scale_d3d11` 输出帧池改为单 slice 纹理——D3D11 对 NV12/P010 纹理数组
     （ArraySize>1）+ RENDER_TARGET 返回 `E_INVALIDARG`，上游滤镜初始化即失败；
  2. 新增 `crop_x` / `crop_y` / `crop_w` / `crop_h` 选项，通过
     `VideoProcessorSetStreamSourceRect` 在 GPU 侧裁剪字幕 ROI。
- `scripts/patches/ffmpeg-scale-d3d12-hse.patch`（D3D12VA 默认链）：
  1. `scale_d3d12` 新增 `crop_x` / `crop_y` / `crop_w` / `crop_h` 选项，在
     `D3D12_VIDEO_PROCESS_INPUT_STREAM_ARGUMENTS.Transform.SourceRectangle` 中设置
     源矩形，在 GPU 侧裁剪字幕 ROI；宽高比字段改为 1:1 方形像素，避免 ROI 与
     输出宽高比不一致时产生拉伸/留边。
  2. D3D12 路径在 `hwdownload` 后用 `setparams` 复位滤镜输出的 bt709/tv 色彩元数据，
     避免 swscale 二次转换造成亮度/色彩偏移（仅滤镜链配置，无需补丁）。
- 构建时由 `scripts/build-ffmpeg.sh` 自动应用上述补丁，`BUILD-INFO.txt` 记录补丁名。

构建配方与源码锁定（**唯一事实来源**）：

- `scripts/build-ffmpeg.sh` —— 完整 configure 行与组件白名单
- `scripts/ffmpeg-versions.sh` —— 各组件版本、下载 URL、SHA256（FFmpeg 另做 GPG 验签）
- `scripts/normalize-pe.py` —— 归零 PE 时间戳，使同配方构建逐字节可复现
- `scripts/patches/ffmpeg-scale-d3d11-hse.patch` / `ffmpeg-scale-d3d12-hse.patch` —— 对 FFmpeg 9.1 的修改（LGPL 修改源码）
- `.github/workflows/ffmpeg.yml` —— 交叉编译 + Windows 功能冒烟 + 发布为独立 tag
- 发布包内 `BUILD-INFO.txt` —— 随产物记录版本、源码 URL/SHA256 与完整 configure 行
- 发布包内 `licenses/` —— FFmpeg LGPL 原文、dav1d/zlib/bzip2 许可原文

上游源码：
FFmpeg <https://ffmpeg.org/releases/>（镜像 <https://github.com/FFmpeg/FFmpeg>）；
dav1d <https://code.videolan.org/videolan/dav1d>；
zlib <https://zlib.net/>；bzip2 <https://sourceware.org/bzip2/>。

LGPL 合规说明：FFmpeg 以**独立可执行文件**随包分发，HSE 经子进程调用，不与其链接；
静态链接进 ffmpeg.exe 的 dav1d/zlib/bzip2 均为宽松许可，许可原文随包提供，
对应源码可按上述 URL 与 SHA256 精确取得（`BUILD-INFO.txt` 内有完整记录）。

如需替换为其他 FFmpeg，设置环境变量 HSE_FFMPEG / HSE_FFPROBE 指向对应可执行文件即可。

ONNX Runtime：https://github.com/microsoft/onnxruntime （MIT，随包 DLL 附原始 LICENSE）。
PP-OCRv6 模型：https://github.com/PaddlePaddle/PaddleOCR （Apache-2.0）。
随包模型来自 PaddlePaddle 官方 ModelScope 仓库（Apache-2.0），共 6 套：
`https://www.modelscope.cn/models/PaddlePaddle/PP-OCRv6_{tiny,small,medium}_{det,rec}_onnx` 。
CI / Release 默认从本仓库自托管镜像 `deps-v2` 下载并逐项校验，不再重复请求上游；
来源直链与 SHA256 清单见 `scripts/models.psd1`、`scripts/runtime.psd1`，说明见 `third_party/models/README.md`。
注意须使用带 `_onnx` 后缀的仓库；不带后缀的同名仓库为 Paddle 原生格式，本项目不使用。
模型替换/自定义目录：设置 recognition.onnx.model_dir 或环境变量 HSE_ONNX_MODEL_DIR；
ONNX Runtime DLL 位置可用 HSE_ORT_DYLIB_PATH 覆盖（缺省为 exe 同目录 onnxruntime.dll）。

DB 检测后处理 / CTC 解码 / 透视矫正算法移植自 PaddleX processor（Apache-2.0），
以纯 Rust 重新实现于 crates/hse-recognize/src/{geom,imgops,dict,onnx}.rs，
不含 OpenCV / pyclipper 代码或二进制。
