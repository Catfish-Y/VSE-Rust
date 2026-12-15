# 第三方组件许可声明

本软件（HSE）自身代码采用 Apache-2.0 许可。发行包中捆绑或依赖的第三方组件如下：

| 组件 | 用途 | 许可 | 分发方式 |
|---|---|---|---|
| FFmpeg / ffprobe（BtbN win64-lgpl 构建） | 视频解码/探测/软字幕导出 | LGPL-2.1+（该构建未启用 GPL 组件） | 随包携带独立可执行文件，经子进程调用，不构成链接 |
| llama.cpp / llama-server | 本地 VLM 推理（用户自备） | MIT | 不随包分发，用户自行下载 |
| GLM-OCR 模型权重 | 识别模型（用户自备） | MIT | 不随包分发 |
| VideoSubFinder（可选外挂） | 字幕帧检测加速（用户自备） | GPLv2 | 不随包分发；经子进程隔离调用 |
| ONNX Runtime 1.22.0（onnxruntime.dll，与 ort rc.10 配套） | PP-OCRv6 ONNX 推理（快速档） | MIT | 随包携带 DLL（load-dynamic 运行时加载），附 ONNXRUNTIME_LICENSE |
| DirectML 1.15.x（DirectML.dll，微软） | ONNX Runtime DirectML EP 的 GPU 推理后端（DirectX 12） | MIT（Microsoft.AI.DirectML） | 随包携带 DLL，附 DIRECTML_LICENSE；device=cpu 时不加载 |
| PP-OCRv6 tiny/small/medium det+rec ONNX 模型（6 套） | 文本检测 + 识别（快速档，合计约 168MiB） | Apache-2.0（PaddlePaddle 官方，ModelScope 仓库标注 apache-2.0） | 随包携带 models/ 目录（每套 inference.onnx + inference.yml 字典） |
| ort crate（ONNX Runtime Rust 绑定） | 推理会话管理 | MIT / Apache-2.0 | 静态链接 |
| Tauri / WebView2 | 桌面壳 | MIT / Apache-2.0；WebView2 为微软组件 | NSIS 安装器内置 evergreen bootstrapper |
| Rust crates（serde/axum/image 等） | 基础库 | MIT / Apache-2.0 双许可为主 | 静态链接 |

FFmpeg 源码获取：https://github.com/FFmpeg/FFmpeg ；
BtbN 构建脚本：https://github.com/BtbN/FFmpeg-Builds 。
如需替换为自行构建的 FFmpeg，设置环境变量 HSE_FFMPEG / HSE_FFPROBE 指向对应可执行文件即可。

ONNX Runtime：https://github.com/microsoft/onnxruntime （MIT，随包 DLL 附原始 LICENSE）。
PP-OCRv6 模型：https://github.com/PaddlePaddle/PaddleOCR （Apache-2.0）。
随包模型来自 PaddlePaddle 官方 ModelScope 仓库（Apache-2.0），共 6 套：
`https://www.modelscope.cn/models/PaddlePaddle/PP-OCRv6_{tiny,small,medium}_{det,rec}_onnx` 。
下载直链与 SHA256 清单见 `scripts/models.psd1`，说明见 `third_party/models/README.md`。
注意须使用带 `_onnx` 后缀的仓库；不带后缀的同名仓库为 Paddle 原生格式，本项目不使用。
模型替换/自定义目录：设置 recognition.onnx.model_dir 或环境变量 HSE_ONNX_MODEL_DIR；
ONNX Runtime DLL 位置可用 HSE_ORT_DYLIB_PATH 覆盖（缺省为 exe 同目录 onnxruntime.dll）。

DB 检测后处理 / CTC 解码 / 透视矫正算法移植自 PaddleX processor（Apache-2.0），
以纯 Rust 重新实现于 crates/hse-recognize/src/{geom,imgops,dict,onnx}.rs，
不含 OpenCV / pyclipper 代码或二进制。
