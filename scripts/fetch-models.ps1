<#
.SYNOPSIS
下载并校验 PP-OCRv6 ONNX 模型（tiny / small / medium 三档）。

.DESCRIPTION
CI、Release 与本地资产准备共用此脚本，避免多处重复维护 URL 与校验和。
清单见 scripts/models.psd1（唯一事实来源）。

每个文件下载后强制校验字节数与 SHA256；任一不符即 throw，
防止上游静默换版导致 onnx 与 yml 失配（字典长度与模型类别数不一致）。

已存在且校验通过的文件默认跳过（CI 缓存友好）；用 -Force 强制重下。

.PARAMETER Dest
模型根目录，脚本会在其下创建 PP-OCRv6_<tier>_<det|rec>_onnx/ 子目录。

.PARAMETER Tiers
要下载的档位，默认三档全下。例如 -Tiers small 只下 small。

.PARAMETER Mirror
可选镜像目录：先尝试从该目录复制（本地已有副本时免下载），
校验失败再回落到网络下载。

.EXAMPLE
pwsh scripts/fetch-models.ps1 -Dest ci-assets/models
pwsh scripts/fetch-models.ps1 -Dest third_party/models -Tiers small,medium
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Dest,
    [string[]]$Tiers = @('tiny', 'small', 'medium'),
    [string]$Mirror,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
# 关闭 Invoke-WebRequest 进度条：CI 日志里它会刷出数十万行，淹没有效信息，
# 且在非交互式宿主下显著拖慢下载。
$ProgressPreference = 'SilentlyContinue'
$manifestPath = Join-Path $PSScriptRoot 'models.psd1'
if (-not (Test-Path $manifestPath)) { throw "缺少模型清单: $manifestPath" }
$manifest = Import-PowerShellDataFile -Path $manifestPath

function Test-ModelFile {
    param([string]$Path, [long]$Size, [string]$Sha256)
    if (-not (Test-Path $Path)) { return $false }
    if ((Get-Item $Path).Length -ne $Size) { return $false }
    return ((Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLower() -eq $Sha256.ToLower())
}

New-Item -ItemType Directory -Force $Dest | Out-Null
$ok = 0; $skipped = 0; $downloaded = 0

foreach ($e in $manifest.Files) {
    $tier = ($e.Repo -split '_')[1]   # PP-OCRv6_<tier>_<det|rec>_onnx
    if ($Tiers -notcontains $tier) { continue }

    $dir = Join-Path $Dest $e.Repo
    New-Item -ItemType Directory -Force $dir | Out-Null
    $out = Join-Path $dir $e.File
    $label = "$($e.Repo)/$($e.File)"

    if (-not $Force -and (Test-ModelFile -Path $out -Size $e.Size -Sha256 $e.Sha256)) {
        Write-Host "  [skip] $label (已存在且校验通过)"
        $skipped++; $ok++; continue
    }

    $acquired = $false
    if ($Mirror) {
        $src = Join-Path (Join-Path $Mirror $e.Repo) $e.File
        if (Test-ModelFile -Path $src -Size $e.Size -Sha256 $e.Sha256) {
            Copy-Item $src $out -Force
            Write-Host "  [mirror] $label"
            $acquired = $true
        }
    }

    if (-not $acquired) {
        $url = "$($manifest.BaseUrl)/$($e.Repo)/repo?Revision=master&FilePath=$($e.File)"
        # 大文件（medium rec 77MB）偶发网络抖动，重试 3 次
        for ($attempt = 1; $attempt -le 3; $attempt++) {
            try {
                Write-Host "  [get ] $label (attempt $attempt)"
                Invoke-WebRequest -Uri $url -OutFile $out -TimeoutSec 600 -UseBasicParsing
                if (Test-ModelFile -Path $out -Size $e.Size -Sha256 $e.Sha256) {
                    $acquired = $true; $downloaded++; break
                }
                $len = if (Test-Path $out) { (Get-Item $out).Length } else { 0 }
                Write-Warning "校验不符（期望 $($e.Size) B，实得 $len B），重试"
            } catch {
                Write-Warning "下载失败: $($_.Exception.Message)"
            }
            if ($attempt -lt 3) { Start-Sleep -Seconds (5 * $attempt) }
        }
    }

    if (-not $acquired) { throw "模型获取或校验失败: $label" }
    if (-not (Test-ModelFile -Path $out -Size $e.Size -Sha256 $e.Sha256)) {
        throw "最终校验失败: $label"
    }
    $ok++
}

if ($ok -eq 0) { throw "没有任何模型被处理，检查 -Tiers 参数: $($Tiers -join ',')" }
Write-Host "模型就绪：$ok 个文件（复用 $skipped，下载 $downloaded），档位: $($Tiers -join '/')"

# 逐档自检：onnx 与 yml 必须成对存在，避免半套模型进入发布包
foreach ($t in $Tiers) {
    foreach ($k in @('det', 'rec')) {
        $d = Join-Path $Dest "PP-OCRv6_${t}_${k}_onnx"
        foreach ($f in @('inference.onnx', 'inference.yml')) {
            if (-not (Test-Path (Join-Path $d $f))) { throw "缺少 $d/$f" }
        }
    }
}