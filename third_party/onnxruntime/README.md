# ONNX Runtime DLL（快速档必需）

## 放什么

```
third_party/onnxruntime/onnxruntime.dll
```

## 从哪获取

- **推荐（自托管镜像）**：
  ```powershell
  pwsh scripts/fetch-runtime.ps1 -Component ort -Dest third_party/onnxruntime
  pwsh scripts/fetch-runtime.ps1 -Component directml -Dest third_party/onnxruntime
  ```
  脚本从本仓库 `deps-v1` Release 下载精简归档，校验字节数 + SHA256 后解出
  `onnxruntime.dll` / `ONNXRUNTIME_LICENSE`（或 `DirectML.dll` / `DIRECTML_LICENSE`）。
- 上游原始包仅由 `.github/workflows/deps.yml` 首次引导时下载，清单见
  `scripts/runtime.psd1`：
  - ONNX Runtime 1.22.0：`https://github.com/microsoft/onnxruntime/releases/download/v1.22.0/onnxruntime-win-x64-1.22.0.zip`
  - DirectML 1.15.2：`https://www.nuget.org/api/v2/package/Microsoft.AI.DirectML/1.15.2`（zip 格式，取 `bin/x64-win/DirectML.dll`）

## ⚠️ 版本必须配套

| ort crate | ONNX Runtime DLL |
|---|---|
| 2.0.0-rc.10（当前 workspace 锁定） | **1.22.x** |

版本不符时 ort 在加载期直接报错（"expected version >= 1.22.x"）。
升级 ort crate 时必须同步升级本 DLL 与 `scripts/runtime.psd1` 中的版本 / 上游 URL / 归档名，
运行 `deps.yml` 重新生成镜像并回填校验值。

## 许可

MIT。随包分发时附原始 LICENSE（CI 已处理为 ONNXRUNTIME_LICENSE）。

## GPU 加速（DirectML，可选但推荐）

`device=auto/gpu` 时 ONNX Runtime 经 DirectML EP 调用 GPU，需要 `DirectML.dll`
与 exe 同目录（或系统 System32 内已有可用版本）。CI/Release 从 `deps-v1`
镜像自动下载并随包分发（附 `DIRECTML_LICENSE`）；缺失或 GPU 不可用时自动回退 CPU，
仅记录告警，不影响运行。