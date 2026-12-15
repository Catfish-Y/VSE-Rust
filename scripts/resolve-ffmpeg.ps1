<#
.SYNOPSIS
确保 FFmpeg 产物清单已回填；未回填时自动引导 ffmpeg.yml 构建（CI 专用）。

.DESCRIPTION
解决"先有鸡还是先有蛋"：fetch-ffmpeg.ps1 要求清单已回填，而清单值来自
ffmpeg.yml 的首次构建。本脚本把首次引导自动化，日常 CI 零人工步骤：

  1. 清单已回填 → 立即返回（秒级，绝大多数 CI 运行走这条）；
  2. 未回填但产物 Release 已存在（回填提交还没落地/被跳过）→ 触发 ffmpeg.yml
     重跑，其 backfill job 会补上清单提交；
  3. 未回填且 Release 不存在（真正的首次）→ 触发 ffmpeg.yml（bootstrap 模式：
     构建 + Windows 冒烟 + 发布 + 自动回填提交）；
  4. 轮询分支 head：出现回填提交后 fetch 最新 psd1 覆写本地，返回成功。
     调用方随后执行 fetch-ffmpeg.ps1 即可下载已校验产物。

PR 场景（-AllowBootstrap:$false）：不触发任何构建，只等待 main 上的引导完成
（PR 的 GITHUB_TOKEN 无 actions:write，且不应从 PR 分支发布产物）。

依赖：gh CLI（GitHub runner 自带）+ GH_TOKEN 环境变量。

.PARAMETER TimeoutMinutes
等待引导完成的超时（分钟）。交叉编译 + 冒烟约 15~25 分钟，默认 45。

.PARAMETER AllowBootstrap
是否允许主动触发 ffmpeg.yml。push 场景 true；pull_request 场景 false。

.EXAMPLE
pwsh scripts/resolve-ffmpeg.ps1 -AllowBootstrap:$true
pwsh scripts/resolve-ffmpeg.ps1 -AllowBootstrap:$false   # PR：只读等待
#>
[CmdletBinding()]
param(
    [int]$TimeoutMinutes = 45,
    [bool]$AllowBootstrap = $true
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$manifestPath = Join-Path $PSScriptRoot 'ffmpeg-asset.psd1'
if (-not (Test-Path $manifestPath)) { throw "缺少 FFmpeg 产物清单: $manifestPath" }

function Test-ManifestFilled {
    param([string]$Path)
    $m = Import-PowerShellDataFile -Path $Path
    $unfilled = @($m.Files | Where-Object { $_.Size -le 0 -or [string]::IsNullOrWhiteSpace($_.Sha256) })
    return ($unfilled.Count -eq 0)
}

# ── 快路径：已回填，直接返回 ──────────────────────────────────────────────
if (Test-ManifestFilled -Path $manifestPath) {
    Write-Host "FFmpeg 清单已回填，无需引导"
    return
}

if (-not $env:GITHUB_ACTIONS) {
    throw "本地清单未回填：请先在 GitHub 上运行 ffmpeg.yml（push 配方文件或手动 dispatch），回填提交落地后 git pull 即可。"
}
if (-not $env:GH_TOKEN) { throw "缺少 GH_TOKEN（workflow 步骤需注入 github.token）" }

$repo = $env:GITHUB_REPOSITORY
# PR 的 GITHUB_REF_NAME 是 "<n>/merge"，引导一律盯主分支；push 场景即当前分支
$branch = if ($env:GITHUB_EVENT_NAME -eq 'pull_request') { $env:GITHUB_BASE_REF } else { $env:GITHUB_REF_NAME }
if (-not $branch) { $branch = 'main' }
$m = Import-PowerShellDataFile -Path $manifestPath
$tag = $m.Tag

function Get-BranchHead {
    $sha = gh api "repos/$repo/commits/$branch" --jq '.sha' 2>$null
    if ($LASTEXITCODE -ne 0) { return $null }
    return $sha
}

# 取指定 ref 上的 psd1 到临时文件；成功返回路径，失败返回 $null。
function Get-RemoteManifest {
    param([string]$Ref)
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) "ffmpeg-asset-$Ref.psd1"
    if (Test-Path $tmp) { Remove-Item $tmp -Force }
    $b64 = gh api "repos/$repo/contents/scripts/ffmpeg-asset.psd1?ref=$Ref" --jq '.content' 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $b64) { return $null }
    try {
        [System.IO.File]::WriteAllBytes($tmp, [Convert]::FromBase64String(($b64 -join '')))
    } catch { return $null }
    if (-not (Test-Path $tmp)) { return $null }
    return $tmp
}

# ── 远端已回填 → 直接取用（不等 head 变化）─────────────────────────────────
# 本地工作区是触发 commit 的快照，可能落后于分支 head：回填提交常常在本 job
# 启动**之前**就已落地（bootstrap job 与 package job 并行，前者先跑完）。
# 此时"等 head 前进"永远不成立——第五轮 CI 实测空等 45 分钟后超时失败。
# 所以先直接查远端当前内容，已回填就立刻用，与 head 是否变化无关。
$remoteNow = Get-RemoteManifest -Ref $branch
if ($remoteNow -and (Test-ManifestFilled -Path $remoteNow)) {
    Copy-Item $remoteNow $manifestPath -Force
    Write-Host "远端 $branch 上的清单已回填，直接取用（无需等待）"
    return
}

# ── 判断产物 Release 是否已存在（决定是否需要 bootstrap 发布）──────────────
$releaseExists = $false
gh release view $tag --repo $repo --json tagName 2>$null | Out-Null
if ($LASTEXITCODE -eq 0) { $releaseExists = $true }
Write-Host "清单未回填；产物 Release $tag 存在: $releaseExists；引导分支: $branch"

$startSha = Get-BranchHead
if (-not $startSha) { throw "无法读取分支 $branch 的 head" }

# ── 触发或复用 ffmpeg.yml 运行 ────────────────────────────────────────────
$runId = $null
# 只复用「本 commit 之后启动」的在途运行：更早启动的 run checkout 的是旧 psd1，
# 其 smoke 可能误判"未回填"而重复发布。宁可多等一轮新 run。
$startTime = (Get-Date).ToUniversalTime().AddMinutes(-2).ToString('yyyy-MM-ddTHH:mm:ssZ')
$inFlight = gh run list --repo $repo --workflow ffmpeg.yml --branch $branch --limit 10 `
    --created ">=$startTime" --json databaseId,status `
    --jq '[.[] | select(.status != "completed")] | .[0].databaseId // empty' 2>$null
if ($inFlight) {
    $runId = $inFlight
    Write-Host "复用已在途的 ffmpeg.yml 运行: $runId"
} elseif ($AllowBootstrap) {
    Write-Host "触发 ffmpeg.yml（ref=$branch, bootstrap=true）…"
    gh workflow run ffmpeg.yml --repo $repo --ref $branch -f bootstrap=true
    if ($LASTEXITCODE -ne 0) { throw "触发 ffmpeg.yml 失败" }
    # dispatch 后 run 注册有延迟，等它出现（同样只认刚才之后创建的）
    for ($i = 0; $i -lt 12; $i++) {
        Start-Sleep -Seconds 5
        $runId = gh run list --repo $repo --workflow ffmpeg.yml --branch $branch --event workflow_dispatch `
            --created ">=$startTime" --limit 1 --json databaseId --jq '.[0].databaseId // empty' 2>$null
        if ($runId) { break }
    }
    if (-not $runId) { throw "触发后 60s 内未找到 ffmpeg.yml 运行" }
    Write-Host "ffmpeg.yml 运行: $runId"
} else {
    Write-Host "PR 模式：不触发构建，等待主分支上的引导完成…"
}

# ── 轮询：回填提交落地 或 运行失败 ────────────────────────────────────────
$deadline = (Get-Date).AddMinutes($TimeoutMinutes)
while ((Get-Date) -lt $deadline) {
    Start-Sleep -Seconds 30

    # 每轮都直接查分支上的 psd1 内容，**不以 head 变化为前提**：
    # 回填可能在脚本启动前就落地（见上方远端快路径的说明），
    # 也可能是 rebase 后 head 恰好等于起始值的边缘情况。判据只看"是否已回填"。
    $head = Get-BranchHead
    if ($head) {
        $tmp = Get-RemoteManifest -Ref $head
        if ($tmp -and (Test-ManifestFilled -Path $tmp)) {
            Copy-Item $tmp $manifestPath -Force
            Write-Host "分支 $branch ($head) 上的清单已回填，已更新到本地工作区"
            return
        }
    }

    # 在途运行结束：失败即终止；成功但没等到回填提交（如并发跳过）再查一次 Release
    if ($runId) {
        $st = gh run view $runId --repo $repo --json status,conclusion --jq '.status + " " + .conclusion' 2>$null
        if ($st -match '^completed') {
            if ($st -notmatch 'success$') { throw "ffmpeg.yml 运行 $runId 失败（$st），引导终止" }
            # 成功：backfill 应已推送；给 API 一点传播时间后强制再查一轮 head
            Write-Host "ffmpeg.yml 运行成功，等待回填提交可见…"
            $runId = $null   # 不再重复判定，只等 head 变化
        }
    }
}
throw "等待 FFmpeg 引导超时（$TimeoutMinutes 分钟）。请检查 ffmpeg.yml 运行状态。"
