# ONNX Runtime / DirectML 运行时清单 —— 外部依赖镜像的唯一事实来源。
#
# 自托管镜像（deps-v1）：CI / Release 默认只从本仓库 Release 下载归档，
# 不再每次直连 GitHub Releases / NuGet。UpstreamUrl 仅用于 deps.yml 首次引导。
#
# 归档内容（由 scripts/stage-deps.ps1 从上游原始包抽取，只保留运行时必需文件）：
#   Ort      : onnxruntime.dll + ONNXRUNTIME_LICENSE（取自 upstream win-x64 zip）
#   DirectMl : DirectML.dll + DIRECTML_LICENSE（取自 Microsoft.AI.DirectML nupkg 的 x64-win）
#
# ZipSize / ZipSha256 / Files 由 deps.yml 首次打包后自动回填（0/'' 表示未回填）。
# 本文件含中文注释，必须保存为 UTF-8 with BOM（Windows PowerShell 5.1 要求）。
@{
    MirrorTag     = 'deps-v1'
    MirrorBaseUrl = 'https://github.com/Catfish-Y/VSE-Rust/releases/download/deps-v1'
    Ort           = @{
        Version     = '1.22.0'
        UpstreamUrl = 'https://github.com/microsoft/onnxruntime/releases/download/v1.22.0/onnxruntime-win-x64-1.22.0.zip'
        Zip         = 'onnxruntime-1.22.0-win-x64-hse.zip'
        ZipSize     = 4849244
        ZipSha256   = 'ac9f7ddf16aad751a6e839c84ea5ef5db5ab684cfd9f72012af7ce4b337b4e6e'
        Files       = @(
            @{ Name = 'onnxruntime.dll';     Size = 12418080; Sha256 = '579b636403983254346a5c1d80bd28f1519cd1e284cd204f8d4ff41f8d711559' }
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
