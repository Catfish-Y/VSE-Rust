# third_party 外部资产目录

本目录存放**不随 git 仓库提交**的第三方二进制与模型（已在 `.gitignore` 排除）。
CI 构建时会自动下载同等资产，本地开发/运行需手动放置。

```
third_party/
├── ffmpeg/                  # ffmpeg.exe + ffprobe.exe（必需，本仓库自建精简 LGPL 构建）
├── onnxruntime/             # onnxruntime.dll 1.22.0（快速档必需）
├── models/                  # PP-OCRv6 ONNX 模型（快速档必需，三档 6 套）
│   ├── PP-OCRv6_tiny_det_onnx/    # inference.onnx + inference.yml
│   ├── PP-OCRv6_tiny_rec_onnx/
│   ├── PP-OCRv6_small_det_onnx/
│   ├── PP-OCRv6_small_rec_onnx/
│   ├── PP-OCRv6_medium_det_onnx/
│   └── PP-OCRv6_medium_rec_onnx/
└── llama-server/            # llama-server.exe + GGUF（质量档可选）
```

详细下载清单见 `docs/外部资产准备清单.md`。各子目录内也有独立说明。

一键准备（逐文件字节数 + SHA256 校验；模型与运行时均从本仓库 `deps-v1` 镜像下载）：

```powershell
pwsh scripts/fetch-ffmpeg.ps1 -Dest third_party/ffmpeg
pwsh scripts/fetch-models.ps1 -Dest third_party/models
pwsh scripts/fetch-runtime.ps1 -Component ort -Dest third_party/onnxruntime
pwsh scripts/fetch-runtime.ps1 -Component directml -Dest third_party/onnxruntime
```

## 本地运行时的资产解析顺序

| 资产 | 解析顺序（先到先用） |
|---|---|
| ffmpeg/ffprobe | `HSE_FFMPEG`/`HSE_FFPROBE` 环境变量 → exe 同目录 → PATH |
| onnxruntime.dll | `HSE_ORT_DYLIB_PATH` → `ORT_DYLIB_PATH` → exe 同目录 → 系统搜索 |
| ONNX 模型目录 | `recognition.onnx.model_dir` 配置 → `HSE_ONNX_MODEL_DIR` → exe 同目录 `models/` |
| llama-server | `recognition.server_bin` 配置（必填） |

**本地开发最省事的方式**（PowerShell，仓库根目录执行）：

```powershell
$env:HSE_FFMPEG      = "$PWD\third_party\ffmpeg\ffmpeg.exe"
$env:HSE_FFPROBE     = "$PWD\third_party\ffmpeg\ffprobe.exe"
$env:ORT_DYLIB_PATH  = "$PWD\third_party\onnxruntime\onnxruntime.dll"
$env:HSE_ONNX_MODEL_DIR = "$PWD\third_party\models"
cargo run -p hse-cli -- extract --video 你的视频.mp4 --config config.json
```

运行 ONNX 冒烟测试（验证 DLL + 模型就位）：

```powershell
cargo test -p hse-recognize -- --ignored --nocapture
```