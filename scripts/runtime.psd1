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
        ZipSize     = 0
        ZipSha256   = ''
        Files       = @(
            @{ Name = 'onnxruntime.dll';     Size = 0; Sha256 = '' }
            @{ Name = 'ONNXRUNTIME_LICENSE'; Size = 0; Sha256 = '' }
        )
    }
    DirectMl      = @{
        Version     = '1.15.2'
        UpstreamUrl = 'https://www.nuget.org/api/v2/package/Microsoft.AI.DirectML/1.15.2'
        Zip         = 'directml-1.15.2-win-x64-hse.zip'
        ZipSize     = 0
        ZipSha256   = ''
        Files       = @(
            @{ Name = 'DirectML.dll';     Size = 0; Sha256 = '' }
            @{ Name = 'DIRECTML_LICENSE'; Size = 0; Sha256 = '' }
        )
    }
}
