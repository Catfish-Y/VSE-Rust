<#
.SYNOPSIS
下载并校验 HSE 专用精简 LGPL FFmpeg（ffmpeg.exe + ffprobe.exe，Windows x64）。

.DESCRIPTION
CI、Release 与本地资产准备共用此脚本，避免多处重复维护 URL 与校验和。
清单见 scripts/ffmpeg-asset.psd1（唯一事实来源）。

产物由本仓库 .github/workflows/ffmpeg.yml 交叉编译 + Windows 冒烟后发布，
不是第三方现成包。原因（2026-12-15 实测）：
  · BtbN win64-lgpl 静态包两个 exe 合计约 265MB（各自静态链接同一套全量库）；
  · shared 版只省约 14%，且 gyan 构建是 GPLv3，与本项目分发不兼容；
  · 社区精简包（约 23MB）组件白名单不匹配：有的缺 rawvideo muxer（抽帧直接失败），
    有的缺 subrip/movtext 解码器（软字幕导出失败）。

归档下载后逐项校验字节数 + SHA256；任一不符即 throw。
清单未回填（Size=0 / Sha256='')时**直接拒绝**，不放行未校验的二进制。

.PARAMETER Dest
主目标目录，ffmpeg.exe / ffprobe.exe 与 licenses/ 会落到这里（与 hse.exe 同级）。

.PARAMETER AlsoTo
可选的第二目标目录（Tauri resources 用 dist/ffmpeg），内容同 Dest。

.PARAMETER Mirror
可选镜像目录：先尝试从该目录取归档或已解出的文件（本地已有副本时免下载），
校验失败再回落到网络下载。

.PARAMETER Force
已存在且校验通过也强制重新获取。

.EXAMPLE
pwsh scripts/fetch-ffmpeg.ps1 -Dest dist/hse -AlsoTo dist/ffmpeg
pwsh scripts/fetch-ffmpeg.ps1 -Dest third_party/ffmpeg
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Dest,
    [string]$AlsoTo,
    [string]$Mirror,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$manifestPath = Join-Path $PSScriptRoot 'ffmpeg-asset.psd1'
if (-not (Test-Path $manifestPath)) { throw "缺少 FFmpeg 产物清单: $manifestPath" }
$m = Import-PowerShellDataFile -Path $manifestPath

# 清单必须已回填：未校验的二进制绝不进入发布包
$unfilled = @($m.Files | Where-Object { $_.Size -le 0 -or [string]::IsNullOrWhiteSpace($_.Sha256) })
if ($unfilled.Count -gt 0) {
    $names = ($unfilled | ForEach-Object { $_.Name }) -join ', '
    throw @"
FFmpeg 产物清单尚未回填校验值（$names）。
请先运行 .github/workflows/ffmpeg.yml 构建精简包，
把日志中打印的字节数与 SHA256 填入 scripts/ffmpeg-asset.psd1 后再执行本脚本。
本地开发若已有可用的 ffmpeg/ffprobe，可设置 HSE_FFMPEG / HSE_FFPROBE 指向它们。
"@
}

function Test-Asset {
    param([string]$Path, [long]$Size, [string]$Sha256)
    if (-not (Test-Path $Path)) { return $false }
    if ((Get-Item $Path).Length -ne $Size) { return $false }
    return ((Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLower() -eq $Sha256.ToLower())
}

$targets = @($Dest)
if ($AlsoTo) { $targets += $AlsoTo }
foreach ($t in $targets) { New-Item -ItemType Directory -Force $t | Out-Null }

# 全部文件已在主目标就位且校验通过 → 直接补齐副目标后返回（CI 缓存友好）
if (-not $Force) {
    $allOk = $true
    foreach ($e in $m.Files) {
        if (-not (Test-Asset -Path (Join-Path $Dest $e.Name) -Size $e.Size -Sha256 $e.Sha256)) {
            $allOk = $false; break
        }
    }
    if ($allOk) {
        Write-Host "FFmpeg 已就位且校验通过（$($m.Tag)），跳过下载"
        if ($AlsoTo) {
            foreach ($e in $m.Files) {
                $dst = Join-Path $AlsoTo $e.Name
                New-Item -ItemType Directory -Force (Split-Path $dst -Parent) | Out-Null
                Copy-Item (Join-Path $Dest $e.Name) $dst -Force
            }
        }
        return
    }
}

# 归档暂存目录（不放进 Dest，避免混入发布包）
$stage = Join-Path ([System.IO.Path]::GetTempPath()) ("hse-ffmpeg-" + $m.Recipe)
New-Item -ItemType Directory -Force $stage | Out-Null
$zip = Join-Path $stage $m.Archive
$extract = Join-Path $stage 'x'

$acquired = $false
if ($Mirror) {
    $srcZip = Join-Path $Mirror $m.Archive
    if (Test-Path $srcZip) {
        Copy-Item $srcZip $zip -Force
        Write-Host "  [mirror] $($m.Archive)"
        $acquired = $true
    }
}
if (-not $acquired) {
    $url = "$($m.BaseUrl)/$($m.Archive)"
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        try {
            Write-Host "  [get ] $($m.Archive) (attempt $attempt)"
            Invoke-WebRequest -Uri $url -OutFile $zip -TimeoutSec 600 -UseBasicParsing
            $acquired = $true; break
        } catch {
            Write-Warning "下载失败: $($_.Exception.Message)"
            if ($attempt -lt 3) { Start-Sleep -Seconds (5 * $attempt) }
        }
    }
}
if (-not $acquired) { throw "FFmpeg 归档下载失败: $($m.BaseUrl)/$($m.Archive)" }

if (Test-Path $extract) { Remove-Item $extract -Recurse -Force }
New-Item -ItemType Directory -Force $extract | Out-Null
Expand-Archive -Path $zip -DestinationPath $extract -Force

# 归档可能带一层顶层目录，统一按文件名递归定位
foreach ($e in $m.Files) {
    $leaf = Split-Path $e.Name -Leaf
    # 顶层文件的 -Parent 是空串，Split-Path '' 会抛参数绑定错误，必须先判空
    $parent = Split-Path $e.Name -Parent
    $parentLeaf = if ($parent) { Split-Path $parent -Leaf } else { '' }
    $cand = Get-ChildItem -Recurse $extract -Filter $leaf -File |
        Where-Object { -not $parentLeaf -or (Split-Path $_.DirectoryName -Leaf) -eq $parentLeaf } |
        Select-Object -First 1
    if (-not $cand) { throw "归档内缺少文件: $($e.Name)" }
    if (-not (Test-Asset -Path $cand.FullName -Size $e.Size -Sha256 $e.Sha256)) {
        $len = (Get-Item $cand.FullName).Length
        $got = (Get-FileHash -Path $cand.FullName -Algorithm SHA256).Hash.ToLower()
        throw "校验失败: $($e.Name) 期望 $($e.Size) B / $($e.Sha256)，实得 $len B / $got"
    }
    foreach ($t in $targets) {
        $dst = Join-Path $t $e.Name
        New-Item -ItemType Directory -Force (Split-Path $dst -Parent) | Out-Null
        Copy-Item $cand.FullName $dst -Force
    }
    Write-Host "  [ok ] $($e.Name)  $($e.Size) B"
}

# 体积门禁：白名单失效（例如误开 everything）会在这里暴露
$total = (Get-Item (Join-Path $Dest 'ffmpeg.exe')).Length + (Get-Item (Join-Path $Dest 'ffprobe.exe')).Length
$totalMB = [math]::Round($total / 1MB, 2)
if ($totalMB -gt $m.MaxTotalMB) {
    throw "FFmpeg 合计 $totalMB MB 超过上限 $($m.MaxTotalMB) MB，白名单可能失效"
}
Write-Host "FFmpeg 就绪：$($m.Tag)，两个 exe 合计 $totalMB MB（上限 $($m.MaxTotalMB) MB）"
