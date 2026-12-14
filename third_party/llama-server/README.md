# llama-server + VLM 模型（质量档，可选）

快速档（ONNX）不需要本目录。只有 `runtime=llama-server`（质量档）才需要。

## 放什么

```
third_party/llama-server/
├── llama-server.exe        # llama.cpp 官方 Windows 构建
├── glm-ocr-q4.gguf         # GLM-OCR Q4 量化模型（文件名以实际为准）
└── mmproj-glm-ocr.gguf     # 多模态投影文件（VLM 必需）
```

## 从哪下载

1. **llama-server**：https://github.com/ggml-org/llama.cpp/releases
   取 `llama-*-bin-win-cpu-x64.zip`（或 CUDA 版），解压取
   `llama-server.exe`（连同其依赖 DLL 一起放本目录）。
2. **GLM-OCR GGUF + mmproj**：Hugging Face 搜索 `GLM-OCR GGUF`
   （官方或社区量化，Q4_K_M 推荐）。mmproj 文件通常在同一仓库，
   文件名含 `mmproj`。**两者必须配套同一模型版本**。

> M-C2 spike 尚未验证 GLM-OCR 的 llama.cpp 支持度；若不可用，
> 按 FR-M4-02 备选 HyOCR-1.5 / PaddleOCR-VL 的 GGUF。

## 配置指向

```json
"recognition": {
  "runtime": "llama-server",
  "server_bin": "third_party/llama-server/llama-server.exe",
  "model_path": "third_party/llama-server/glm-ocr-q4.gguf",
  "mmproj_path": "third_party/llama-server/mmproj-glm-ocr.gguf"
}
```

许可：llama.cpp MIT；模型权重许可以各模型仓库为准（不随包分发）。