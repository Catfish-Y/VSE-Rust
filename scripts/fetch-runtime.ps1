<#
.SYNOPSIS
下载并校验 ONNX Runtime / DirectML 运行时文件（Windows x64）。

.DESCRIPTION
CI、Release 与本地资产准备共用此脚本。清单见 scripts/runtime.psd1（唯一事实来源）。
默认只从本仓库自托管镜像 Release（deps-v2）下载抽取后的精简归档并校验：
  · ort      : onnxruntime.dll + ONNXRUNTIME_LICENSE
  · directml : DirectML.dll + DIRECTML_LICENSE
不再每次请求 GitHub Releases / NuGet；上游原始包仅由 deps.yml 首次引导使用。

.PARAMETER Component
ort 或 directml。

.PARAMETER Dest
主目标目录：运行时文件落到这里（与 hse.exe 同级）。

.PARAMETER AlsoTo
可选的第二目标目录（Tauri resources 用 dist/ort、dist/dml），内容同 Dest。

.PARAMETER Mirror
可选本地目录：优先从该目录复制已检验的文件，缺失部分再从镜像归档补齐。

.PARAMETER Force
已存在且校验通过也强制重新获取。

.EXAMPLE
pwsh scripts/fetch-runtime.ps1 -Component ort -Dest ci-assets
pwsh scripts/fetch-runtime.ps1 -Component ort -Dest dist/hse -AlsoTo dist/ort
pwsh scripts/fetch-runtime.ps1 -Component directml -Dest dist/hse -AlsoTo dist/dml
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][ValidateSet('ort', 'directml')][string]$Component,
    [Parameter(Mandatory = $true)][string]$Dest,
    [string]$AlsoTo,
    [string]$Mirror,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$manifestPath = Join-Path $PSScriptRoot 'runtime.psd1'
if (-not (Test-Path $manifestPath)) { throw "缺少运行时清单: $manifestPath" }
$m = Import-PowerShellDataFile -Path $manifestPath

if ($Component -eq 'ort') {
    $entry = $m.Ort
    $label = 'ONNX Runtime'
} else {
    $entry = $m.DirectMl
    $label = 'DirectML'
}

# 清单必须已回填：未校验的二进制绝不进入发布包
$unfilled = @($entry.Files | Where-Object { $_.Size -le 0 -or [string]::IsNullOrWhiteSpace([string]$_.Sha256) })
if ([long]$entry.ZipSize -le 0 -or [string]::IsNullOrWhiteSpace([string]$entry.ZipSha256) -or $unfilled.Count -gt 0) {
    throw @"
$label 镜像清单尚未回填（ZipSize / ZipSha256 / Files 为空）。
请先在 GitHub Actions 运行 External Dependencies Mirror（deps.yml）完成首次发布，
或等待 CI 自动引导回填后再执行。
"@
}

function Get-Sha256 {
    param([string]$Path)
    return (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLower()
}

function Test-Asset {
    param([string]$Path, [long]$Size, [string]$Sha256)
    if (-not (Test-Path $Path)) { return $false }
    if ((Get-Item $Path).Length -ne $Size) { return $false }
    return ((Get-Sha256 -Path $Path) -eq $Sha256.ToLower())
}

function Get-RemoteFile {
    param([string]$Url, [string]$OutFile, [string]$Name)
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        try {
            Write-Host "  [get ] $Name (attempt $attempt)"
            Invoke-WebRequest -Uri $Url -OutFile $OutFile -TimeoutSec 600 -UseBasicParsing
            return $true
        } catch {
            Write-Warning "下载失败: $($_.Exception.Message)"
        }
        if ($attempt -lt 3) { Start-Sleep -Seconds (5 * $attempt) }
    }
    return $false
}

$targets = @($Dest)
if ($AlsoTo) { $targets += $AlsoTo }
foreach ($t in $targets) { New-Item -ItemType Directory -Force $t | Out-Null }

function Copy-ToAllTargets {
    param([string]$Source, [string]$Name)
    $srcFull = [System.IO.Path]::GetFullPath($Source)
    foreach ($t in $targets) {
        $dst = Join-Path $t $Name
        # 源与目标相同（Source 就在 Dest 内）时跳过，PS5.1 的 Copy-Item 会报"覆盖自身"
        if ([System.IO.Path]::GetFullPath($dst) -eq $srcFull) { continue }
        Copy-Item $Source $dst -Force
    }
}

# 全部文件已在主目标就位且校验通过 → 直接补齐副目标后返回（CI 缓存友好）
if (-not $Force) {
    $allOk = $true
    foreach ($e in $entry.Files) {
        if (-not (Test-Asset -Path (Join-Path $Dest $e.Name) -Size $e.Size -Sha256 $e.Sha256)) {
            $allOk = $false; break
        }
    }
    if ($allOk) {
        Write-Host "$label 已就位且校验通过（$($m.MirrorTag)），跳过下载"
        if ($AlsoTo) {
            foreach ($e in $entry.Files) { Copy-ToAllTargets -Source (Join-Path $Dest $e.Name) -Name $e.Name }
        }
        return
    }
}

# 第一轮：复用本地 Mirror 目录
$pending = @()
foreach ($e in $entry.Files) {
    $dst = Join-Path $Dest $e.Name
    if (-not $Force -and (Test-Asset -Path $dst -Size $e.Size -Sha256 $e.Sha256)) {
        Write-Host "  [skip] $($e.Name) (已存在且校验通过)"
        continue
    }
    if ($Mirror) {
        $src = Join-Path $Mirror $e.Name
        if (Test-Asset -Path $src -Size $e.Size -Sha256 $e.Sha256) {
            Copy-Item $src $dst -Force
            Write-Host "  [mirror] $($e.Name)"
            continue
        }
    }
    $pending += $e
}

if ($pending.Count -gt 0) {
    $stage = Join-Path ([System.IO.Path]::GetTempPath()) ("hse-" + $Component + "-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force $stage | Out-Null
    $zip = Join-Path $stage ([string]$entry.Zip)
    $extract = Join-Path $stage 'x'
    $url = "$($m.MirrorBaseUrl)/$([string]$entry.Zip)"
    if (-not (Get-RemoteFile -Url $url -OutFile $zip -Name ([string]$entry.Zip))) {
        throw "$label 镜像归档下载失败: $url（请确认 $($m.MirrorTag) Release 已发布）"
    }
    if (-not (Test-Asset -Path $zip -Size ([long]$entry.ZipSize) -Sha256 ([string]$entry.ZipSha256))) {
        $len = (Get-Item $zip).Length
        $got = Get-Sha256 -Path $zip
        throw "$label 镜像归档校验失败: 期望 $($entry.ZipSize) B / $($entry.ZipSha256)，实得 $len B / $got"
    }
    Write-Host "  [mirror] $($entry.Zip)  $($entry.ZipSize) B"
    Expand-Archive -Path $zip -DestinationPath $extract -Force

    foreach ($e in $pending) {
        $leaf = Split-Path $e.Name -Leaf
        $cand = Get-ChildItem -Recurse $extract -Filter $leaf -File | Select-Object -First 1
        if (-not $cand) { throw "$label 镜像归档内缺少文件: $($e.Name)" }
        if (-not (Test-Asset -Path $cand.FullName -Size $e.Size -Sha256 $e.Sha256)) {
            $len = (Get-Item $cand.FullName).Length
            $got = Get-Sha256 -Path $cand.FullName
            throw "$label 镜像内文件校验失败: $($e.Name) 期望 $($e.Size) B / $($e.Sha256)，实得 $len B / $got"
        }
        Copy-Item $cand.FullName (Join-Path $Dest $e.Name) -Force
        Write-Host "  [ok ] $($e.Name)  $($e.Size) B"
    }
    Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
}

# 补齐 AlsoTo 并做最终自检
foreach ($e in $entry.Files) {
    $p = Join-Path $Dest $e.Name
    if (-not (Test-Asset -Path $p -Size $e.Size -Sha256 $e.Sha256)) {
        throw "$label 最终校验失败: $($e.Name)"
    }
    if ($AlsoTo) { Copy-ToAllTargets -Source $p -Name $e.Name }
}
Write-Host "$label 就绪：$($entry.Files.Count) 个文件（$($m.MirrorTag)），主目标 $Dest"
