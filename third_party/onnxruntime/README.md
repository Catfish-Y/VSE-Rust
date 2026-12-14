# ONNX Runtime DLL（快速档必需）

## 放什么

```
third_party/onnxruntime/onnxruntime.dll
```

## 从哪下载

- 下载页：https://github.com/microsoft/onnxruntime/releases/tag/v1.22.0
- 直链：https://github.com/microsoft/onnxruntime/releases/download/v1.22.0/onnxruntime-win-x64-1.22.0.zip
- 解压后在 `onnxruntime-win-x64-1.22.0/lib/` 内取 `onnxruntime.dll`。
- 同包 `LICENSE` 建议一并留存（发布包 CI 会自动附带）。

## ⚠️ 版本必须配套

| ort crate | ONNX Runtime DLL |
|---|---|
| 2.0.0-rc.10（当前 workspace 锁定） | **1.22.x** |

版本不符时 ort 在加载期直接报错（"expected version >= 1.22.x"）。
升级 ort crate 时必须同步升级此 DLL 与两个 workflow 中的 `$ver`。

## 许可

MIT。随包分发时附原始 LICENSE（CI 已处理为 ONNXRUNTIME_LICENSE）。