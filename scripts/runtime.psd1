# ONNX Runtime / DirectML 运行时清单 —— 外部依赖镜像的唯一事实来源。
#
# 自托管镜像（deps-v2）：CI / Release 默认只从本仓库 Release 下载归档，
# 不再每次直连 GitHub Releases / NuGet。UpstreamUrl 仅用于 deps.yml 首次引导。
#
# 归档内容（由 scripts/stage-deps.ps1 从上游原始包抽取，只保留运行时必需文件）：
#   Ort      : onnxruntime.dll + ONNXRUNTIME_LICENSE
#              取自 Microsoft.ML.OnnxRuntime.DirectML 1.22.0 NuGet 包
#              runtimes/win-x64/native/onnxruntime.dll（含 DirectML EP）。
#              注意：官方 onnxruntime-win-x64-*.zip 是 CPU-only 构建，不含
#              OrtSessionOptionsAppendExecutionProvider_DML，不可作为上游
#              （v0.5.0 实测 GPU 推理静默回退 CPU 的根因）。
#   DirectMl : DirectML.dll + DIRECTML_LICENSE（取自 Microsoft.AI.DirectML nupkg 的 x64-win）
#
# ZipSize / ZipSha256 / Files 由 deps.yml 首次打包后自动回填（0/'' 表示未回填）。
# 本文件含中文注释，必须保存为 UTF-8 with BOM（Windows PowerShell 5.1 要求）。
@{
    MirrorTag     = 'deps-v2'
    MirrorBaseUrl = 'https://github.com/Catfish-Y/VSE-Rust/releases/download/deps-v2'
    Ort           = @{
        Version     = '1.22.0'
        UpstreamUrl = 'https://www.nuget.org/api/v2/package/Microsoft.ML.OnnxRuntime.DirectML/1.22.0'
        Zip         = 'onnxruntime-1.22.0-win-x64-hse.zip'
        ZipSize     = 6175822
        ZipSha256   = 'faaaa2d97559fcfd5b2c2f8ba8ed2c89b0a7e65174f3f3a651e8fbca60e92656'
        Files       = @(
            @{ Name = 'onnxruntime.dll';     Size = 16471584; Sha256 = '95366724919f4e95ecc60010912ed538ad9804b6683fbd0aad389749102834b9' }
            @{ Name = 'ONNXRUNTIME_LICENSE'; Size = 1094; Sha256 = 'c250d6278f0b47a6439fb7592b08b58a55eb9f535aa49a1db63211c3f982b674' }
        )
    }
    DirectMl      = @{
        Version     = '1.15.2'
        UpstreamUrl = 'https://www.nuget.org/api/v2/package/Microsoft.AI.DirectML/1.15.2'
        Zip         = 'directml-1.15.2-win-x64-hse.zip'
        ZipSize     = 9386521
        ZipSha256   = '090cd0a972b3b445e5e99a401d34b505b804f9ca55563c17ddd9eb4aef4e9788'
        Files       = @(
            @{ Name = 'DirectML.dll';     Size = 18527264; Sha256 = '18c82a9c06141f7e96241adad1a35bebf4780a72d8eeeb107ec12f748391b3f5' }
            @{ Name = 'DIRECTML_LICENSE'; Size = 10439; Sha256 = 'a05138e3a085ff60a44881eedfa58dccb03ecc1d7b1f6ae888418e8c2fec4b8d' }
        )
    }
}
