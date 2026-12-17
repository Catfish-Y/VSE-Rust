<#
.SYNOPSIS
下载并校验 PP-OCRv6 ONNX 模型（tiny / small / medium 三档）。

.DESCRIPTION
CI、Release 与本地资产准备共用此脚本，避免多处重复维护 URL 与校验和。
清单见 scripts/models.psd1（唯一事实来源）。

默认从本仓库自托管镜像 Release（deps-v2）下载单个模型归档，逐项校验归档
字节数 + SHA256，解压后再逐文件校验，**不再每次直连 ModelScope**：
  · 避免高频 CI/PR 重复请求上游被限流或封禁；
  · 避免上游链接/内容变化导致构建失败（归档哈希锁定）。
只有 deps.yml 首次引导才使用 -Upstream 从 ModelScope 下载并打包并发布镜像。

.PARAMETER Dest
模型根目录，脚本会在其下创建 PP-OCRv6_<tier>_<det|rec>_onnx/ 子目录。

.PARAMETER Tiers
要下载的档位，默认三档全下。例如 -Tiers small 只下 small。

.PARAMETER Mirror
可选本地镜像目录（已解压的模型树）：优先从该目录复制并校验，
缺失的文件再由自托管归档补齐。

.PARAMETER Upstream
仅首次引导使用：直接从 ModelScope 下载单个文件（deps.yml 调用）。
常规 CI / Release / 本地请勿使用。

.PARAMETER Force
已存在且校验通过也强制重新获取。

.EXAMPLE
pwsh scripts/fetch-models.ps1 -Dest ci-assets/models
pwsh scripts/fetch-models.ps1 -Dest third_party/models -Tiers small,medium
pwsh scripts/fetch-models.ps1 -Dest stage/models -Upstream
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Dest,
    [string[]]$Tiers = @('tiny', 'small', 'medium'),
    [string]$Mirror,
    [switch]$Upstream,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
# 关闭 Invoke-WebRequest 进度条：CI 日志里它会刷出数十万行，淹没有效信息，
# 且在非交互式宿主下显著拖慢下载。
$ProgressPreference = 'SilentlyContinue'
$manifestPath = Join-Path $PSScriptRoot 'models.psd1'
if (-not (Test-Path $manifestPath)) { throw "缺少模型清单: $manifestPath" }
$manifest = Import-PowerShellDataFile -Path $manifestPath

function Get-Sha256 {
    param([string]$Path)
    return (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLower()
}

function Test-ModelFile {
    param([string]$Path, [long]$Size, [string]$Sha256)
    if (-not (Test-Path $Path)) { return $false }
    if ((Get-Item $Path).Length -ne $Size) { return $false }
    return ((Get-Sha256 -Path $Path) -eq $Sha256.ToLower())
}

function Get-RemoteFile {
    param([string]$Url, [string]$OutFile, [string]$Label)
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        try {
            Write-Host "  [get ] $Label (attempt $attempt)"
            Invoke-WebRequest -Uri $Url -OutFile $OutFile -TimeoutSec 600 -UseBasicParsing
            return $true
        } catch {
            Write-Warning "下载失败: $($_.Exception.Message)"
        }
        if ($attempt -lt 3) { Start-Sleep -Seconds (5 * $attempt) }
    }
    return $false
}

$selected = @($manifest.Files | Where-Object {
    $tier = ($_.Repo -split '_')[1]   # PP-OCRv6_<tier>_<det|rec>_onnx
    $Tiers -contains $tier
})
if ($selected.Count -eq 0) { throw "没有任何模型被选中，检查 -Tiers 参数: $($Tiers -join ',')" }

New-Item -ItemType Directory -Force $Dest | Out-Null
$ok = 0; $skipped = 0; $downloaded = 0
$pending = @()

# 第一轮：复用 Dest 已有文件，其次复用本地 Mirror 树
foreach ($e in $selected) {
    $dir = Join-Path $Dest $e.Repo
    New-Item -ItemType Directory -Force $dir | Out-Null
    $out = Join-Path $dir $e.File
    $label = "$($e.Repo)/$($e.File)"

    if (-not $Force -and (Test-ModelFile -Path $out -Size $e.Size -Sha256 $e.Sha256)) {
        Write-Host "  [skip] $label (已存在且校验通过)"
        $skipped++; $ok++; continue
    }

    if ($Mirror) {
        $src = Join-Path (Join-Path $Mirror $e.Repo) $e.File
        if (Test-ModelFile -Path $src -Size $e.Size -Sha256 $e.Sha256) {
            Copy-Item $src $out -Force
            Write-Host "  [mirror] $label"
            $ok++; continue
        }
    }
    $pending += $e
}

if ($pending.Count -gt 0 -and $Upstream) {
    # 仅首次引导：直连 ModelScope 逐个下载（已验证的现有文件仍会跳过）
    foreach ($e in $pending) {
        $dir = Join-Path $Dest $e.Repo
        $out = Join-Path $dir $e.File
        $label = "$($e.Repo)/$($e.File)"
        $url = "$($manifest.BaseUrl)/$($e.Repo)/repo?Revision=master&FilePath=$($e.File)"
        $acquired = $false
        for ($attempt = 1; $attempt -le 3; $attempt++) {
            try {
                Write-Host "  [up ] $label (attempt $attempt)"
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
        if (-not $acquired) { throw "模型上游下载或校验失败: $label" }
        if (-not (Test-ModelFile -Path $out -Size $e.Size -Sha256 $e.Sha256)) {
            throw "最终校验失败: $label"
        }
        $ok++
    }
} elseif ($pending.Count -gt 0) {
    # 常规路径：只从自托管镜像下载一个归档，避免反复请求 ModelScope
    if ([long]$manifest.ModelsArchiveSize -le 0 -or [string]::IsNullOrWhiteSpace([string]$manifest.ModelsArchiveSha256)) {
        throw @"
模型镜像清单尚未回填（ModelsArchiveSize / ModelsArchiveSha256 为空）。
请先在 GitHub Actions 运行 External Dependencies Mirror（deps.yml）完成首次发布，
或等待 CI 自动引导回填后再执行。本地调试可临时加 -Upstream 直连 ModelScope。
"@
    }
    $stage = Join-Path ([System.IO.Path]::GetTempPath()) ("hse-models-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force $stage | Out-Null
    $archive = Join-Path $stage ([string]$manifest.ModelsArchive)
    $extract = Join-Path $stage 'x'
    $url = "$($manifest.MirrorBaseUrl)/$([string]$manifest.ModelsArchive)"
    if (-not (Get-RemoteFile -Url $url -OutFile $archive -Label ([string]$manifest.ModelsArchive))) {
        throw "模型镜像归档下载失败: $url（请确认 $($manifest.MirrorTag) Release 已发布）"
    }
    if (-not (Test-ModelFile -Path $archive -Size ([long]$manifest.ModelsArchiveSize) -Sha256 ([string]$manifest.ModelsArchiveSha256))) {
        $len = (Get-Item $archive).Length
        $got = Get-Sha256 -Path $archive
        throw "模型归档校验失败: 期望 $($manifest.ModelsArchiveSize) B / $($manifest.ModelsArchiveSha256)，实得 $len B / $got"
    }
    Write-Host "  [mirror] $($manifest.ModelsArchive)  $($manifest.ModelsArchiveSize) B"
    Expand-Archive -Path $archive -DestinationPath $extract -Force

    foreach ($e in $pending) {
        $src = Join-Path (Join-Path $extract $e.Repo) $e.File
        $label = "$($e.Repo)/$($e.File)"
        if (-not (Test-Path $src)) { throw "模型归档内缺少文件: $label" }
        if (-not (Test-ModelFile -Path $src -Size $e.Size -Sha256 $e.Sha256)) {
            $len = (Get-Item $src).Length
            $got = Get-Sha256 -Path $src
            throw "模型归档内文件校验失败: $label 期望 $($e.Size) B / $($e.Sha256)，实得 $len B / $got"
        }
        $out = Join-Path (Join-Path $Dest $e.Repo) $e.File
        Copy-Item $src $out -Force
        Write-Host "  [ok ] $label  $($e.Size) B"
        $downloaded++; $ok++
    }
    Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
}

if ($ok -eq 0) { throw "没有任何模型被处理，检查 -Tiers 参数: $($Tiers -join ',')" }
Write-Host "模型就绪：$ok 个文件（复用 $skipped，获取 $downloaded），档位: $($Tiers -join '/')"

# 逐项自检：onnx 与 yml 必须成对存在且校验通过，避免半套模型进入发布包
foreach ($e in $selected) {
    $p = Join-Path (Join-Path $Dest $e.Repo) $e.File
    if (-not (Test-ModelFile -Path $p -Size $e.Size -Sha256 $e.Sha256)) {
        throw "缺少或校验不符: $($e.Repo)/$($e.File)"
    }
}
