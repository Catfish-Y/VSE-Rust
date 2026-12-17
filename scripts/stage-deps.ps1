<#
.SYNOPSIS
首次引导专用：从上游下载 PP-OCRv6 / ONNX Runtime / DirectML，打包成自托管镜像归档。

.DESCRIPTION
仅由 .github/workflows/deps.yml 调用。CI / Release / 本地常规流程不再直连上游，
而是通过 fetch-models.ps1 / fetch-runtime.ps1 从 deps-v2 Release 下载并校验。

输出（到 -OutDir）：
  · hse-ppocrv6-models.zip                三档 6 个仓库 × (inference.onnx + inference.yml)
  · onnxruntime-1.22.0-win-x64-hse.zip     onnxruntime.dll + ONNXRUNTIME_LICENSE
  · directml-1.15.2-win-x64-hse.zip        DirectML.dll + DIRECTML_LICENSE

打包使用固定条目时间戳与排序，保证同输入产物逐字节可复现（便于并发引导/重跑）。
归档校验值与文件校验值由 deps.yml 的 backfill job 计算并写回清单。

.PARAMETER OutDir
输出目录（CI 传 dist）。
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$OutDir
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$models = Import-PowerShellDataFile -Path (Join-Path $PSScriptRoot 'models.psd1')
$runtime = Import-PowerShellDataFile -Path (Join-Path $PSScriptRoot 'runtime.psd1')

New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$work = Join-Path ([System.IO.Path]::GetTempPath()) ("hse-deps-stage-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $work | Out-Null

function Add-ZipAssembly {
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
}

function New-DeterministicZip {
    param([string]$Root, [string]$Destination)
    Add-ZipAssembly
    if (Test-Path $Destination) { Remove-Item $Destination -Force }
    $rootFull = (Resolve-Path $Root).Path.TrimEnd('\', '/')
    $files = Get-ChildItem -Path $rootFull -Recurse -File | Sort-Object FullName
    if ($files.Count -eq 0) { throw "打包目录为空: $Root" }
    $fs = [System.IO.File]::Open($Destination, [System.IO.FileMode]::Create)
    try {
        $zip = New-Object -TypeName System.IO.Compression.ZipArchive -ArgumentList $fs, ([System.IO.Compression.ZipArchiveMode]::Create)
        try {
            foreach ($f in $files) {
                $rel = $f.FullName.Substring($rootFull.Length + 1).Replace('\', '/')
                $entry = $zip.CreateEntry($rel, [System.IO.Compression.CompressionLevel]::Optimal)
                # 固定时间戳：同输入多次打包哈希一致，避免并发引导产物不一致
                $entry.LastWriteTime = [DateTimeOffset]::Parse('2000-01-01T00:00:00Z')
                $es = $entry.Open()
                try {
                    $bytes = [System.IO.File]::ReadAllBytes($f.FullName)
                    $es.Write($bytes, 0, $bytes.Length)
                } finally {
                    $es.Dispose()
                }
            }
        } finally {
            $zip.Dispose()
        }
    } finally {
        $fs.Dispose()
    }
    $len = (Get-Item $Destination).Length
    $sha = (Get-FileHash -Path $Destination -Algorithm SHA256).Hash.ToLower()
    Write-Host "  [zip] $(Split-Path $Destination -Leaf)  $len B  $sha"
}

function Get-UpstreamFile {
    param([string]$Url, [string]$OutFile, [string]$Label)
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        try {
            Write-Host "  [up ] $Label (attempt $attempt)"
            Invoke-WebRequest -Uri $Url -OutFile $OutFile -TimeoutSec 900 -UseBasicParsing
            return
        } catch {
            Write-Warning "上游下载失败: $($_.Exception.Message)"
        }
        if ($attempt -lt 3) { Start-Sleep -Seconds (5 * $attempt) }
    }
    throw "上游下载失败: $Label ($Url)"
}

try {
    # ── 1) PP-OCRv6 模型：直连 ModelScope 逐个下载（每个文件仍按已知 SHA256 校验）──
    Write-Host "===== Stage PP-OCRv6 models (upstream) ====="
    $modelsStage = Join-Path $work 'models'
    & (Join-Path $PSScriptRoot 'fetch-models.ps1') -Dest $modelsStage -Upstream
    New-DeterministicZip -Root $modelsStage -Destination (Join-Path $OutDir ([string]$models.ModelsArchive))

    # ── 2) ONNX Runtime：抽取 DLL + LICENSE ─────────────────────────────────
    Write-Host "===== Stage ONNX Runtime (upstream) ====="
    $ort = $runtime.Ort
    $ortStage = Join-Path $work 'ort-stage'
    New-Item -ItemType Directory -Force $ortStage | Out-Null
    $ortZip = Join-Path $work 'onnxruntime-upstream.zip'
    $ortTmp = Join-Path $work 'ort-x'
    Get-UpstreamFile -Url ([string]$ort.UpstreamUrl) -OutFile $ortZip -Label "ONNX Runtime $($ort.Version)"
    Expand-Archive -Path $ortZip -DestinationPath $ortTmp -Force
    # DirectML 版 NuGet 包内含 arm64/x64/x86 三个 DLL，必须显式限定 win-x64
    # （Sort-Object FullName 会把 win-arm64 排在最前，误选 ARM 产物）。
    $ortDll = Get-ChildItem -Recurse $ortTmp -Filter 'onnxruntime.dll' -File |
        Where-Object { $_.FullName -match 'win-x64' } | Sort-Object FullName | Select-Object -First 1
    if (-not $ortDll) { throw "ONNX Runtime 上游包内未找到 win-x64 onnxruntime.dll" }
    # 护栏：必须是含 DirectML EP 的构建（导出符号 OrtSessionOptionsAppendExecutionProvider_DML）。
    # 官方 onnxruntime-win-x64-*.zip 是 CPU-only，缺该符号时运行期会静默回退 CPU。
    $ortAscii = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($ortDll.FullName))
    if (-not $ortAscii.Contains('OrtSessionOptionsAppendExecutionProvider_DML')) {
        throw "onnxruntime.dll 缺少 DirectML EP 导出符号（OrtSessionOptionsAppendExecutionProvider_DML）：请确认上游为 Microsoft.ML.OnnxRuntime.DirectML 包"
    }
    $ortLic = Get-ChildItem -Recurse $ortTmp -Filter 'LICENSE' -File | Sort-Object FullName | Select-Object -First 1
    if (-not $ortLic) { throw "ONNX Runtime 上游包内未找到 LICENSE（发布合规要求）" }
    Copy-Item $ortDll.FullName (Join-Path $ortStage 'onnxruntime.dll')
    Copy-Item $ortLic.FullName (Join-Path $ortStage 'ONNXRUNTIME_LICENSE')
    New-DeterministicZip -Root $ortStage -Destination (Join-Path $OutDir ([string]$ort.Zip))

    # ── 3) DirectML：从 NuGet 包抽取 x64-win DLL + 许可 ─────────────────────
    Write-Host "===== Stage DirectML runtime (upstream) ====="
    $dml = $runtime.DirectMl
    $dmlStage = Join-Path $work 'dml-stage'
    New-Item -ItemType Directory -Force $dmlStage | Out-Null
    $dmlZip = Join-Path $work 'directml-upstream.zip'
    $dmlTmp = Join-Path $work 'dml-x'
    Get-UpstreamFile -Url ([string]$dml.UpstreamUrl) -OutFile $dmlZip -Label "DirectML $($dml.Version)"
    Expand-Archive -Path $dmlZip -DestinationPath $dmlTmp -Force
    $dmlDll = Get-ChildItem -Recurse $dmlTmp -Filter 'DirectML.dll' -File |
        Where-Object { $_.FullName -match 'x64-win' } | Sort-Object FullName | Select-Object -First 1
    if (-not $dmlDll) { throw "DirectML NuGet 包内未找到 x64-win DirectML.dll" }
    # 统一取 FileInfo（不能混用字符串路径与 FileInfo，否则 .FullName 可能为 $null）
    $dmlLicPath = Join-Path $dmlTmp 'LICENSE.txt'
    if (Test-Path $dmlLicPath) {
        $dmlLic = Get-Item $dmlLicPath
    } else {
        $dmlLic = Get-ChildItem -Recurse $dmlTmp -File |
            Where-Object { $_.Name -like '*LICENSE*' } | Sort-Object FullName | Select-Object -First 1
    }
    if (-not $dmlLic) { throw "DirectML NuGet 包内未找到 LICENSE（发布合规要求）" }
    Copy-Item $dmlDll.FullName (Join-Path $dmlStage 'DirectML.dll')
    Copy-Item $dmlLic.FullName (Join-Path $dmlStage 'DIRECTML_LICENSE')
    New-DeterministicZip -Root $dmlStage -Destination (Join-Path $OutDir ([string]$dml.Zip))

    Write-Host "外部依赖镜像归档已生成：$OutDir"
} finally {
    Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
}
