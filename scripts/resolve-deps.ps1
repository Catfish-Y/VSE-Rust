<#
.SYNOPSIS
确保外部依赖镜像（deps-v1）已就绪；未就绪时触发 deps.yml 首次引导并等待回填（CI 专用）。

.DESCRIPTION
解决"先有鸡还是先有蛋"：fetch-models.ps1 / fetch-runtime.ps1 要求清单已回填且
自托管 Release 已发布。本脚本把首次引导自动化，日常 CI / Release 零人工步骤：

  1. 远端清单已回填且 deps-v1 Release 资产齐全 → 同步清单到本地并立即返回；
  2. 未就绪且允许引导（push/手动）→ 复用已在途的 deps.yml 运行，或触发
     deps.yml（上游下载一次 → 打包 → 回填清单 → 发布镜像）；
  3. 轮询分支远端清单与 Release 资产，两者都就绪后写入本地工作区并返回；
  4. PR 场景（-AllowBootstrap:$false）：不触发任何发布，只等待主分支引导完成。

依赖：gh CLI（GitHub runner 自带）+ GH_TOKEN 环境变量。

.PARAMETER TimeoutMinutes
等待引导完成的超时（分钟），默认 30。

.PARAMETER AllowBootstrap
是否允许主动触发 deps.yml。push/手动场景 true；pull_request 场景 false。

.EXAMPLE
pwsh scripts/resolve-deps.ps1 -AllowBootstrap:$true
pwsh scripts/resolve-deps.ps1 -AllowBootstrap:$false   # PR：只读等待
#>
[CmdletBinding()]
param(
    [int]$TimeoutMinutes = 30,
    [bool]$AllowBootstrap = $true
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$modelsPath = Join-Path $PSScriptRoot 'models.psd1'
$runtimePath = Join-Path $PSScriptRoot 'runtime.psd1'
if (-not (Test-Path $modelsPath) -or -not (Test-Path $runtimePath)) {
    throw "缺少依赖清单: $modelsPath / $runtimePath"
}

function Test-ManifestsFilled {
    param([string]$ModelsFile, [string]$RuntimeFile)
    $m = Import-PowerShellDataFile -Path $ModelsFile
    $r = Import-PowerShellDataFile -Path $RuntimeFile
    if ([long]$m.ModelsArchiveSize -le 0 -or [string]::IsNullOrWhiteSpace([string]$m.ModelsArchiveSha256)) { return $false }
    foreach ($e in $m.Files) {
        if ($e.Size -le 0 -or [string]::IsNullOrWhiteSpace([string]$e.Sha256)) { return $false }
    }
    foreach ($c in @($r.Ort, $r.DirectMl)) {
        if ([long]$c.ZipSize -le 0 -or [string]::IsNullOrWhiteSpace([string]$c.ZipSha256)) { return $false }
        foreach ($e in $c.Files) {
            if ($e.Size -le 0 -or [string]::IsNullOrWhiteSpace([string]$e.Sha256)) { return $false }
        }
    }
    return $true
}

# 本地清单已就绪且无 GitHub 上下文（纯本地调用）→ 直接返回
if (-not $env:GITHUB_ACTIONS) {
    if (Test-ManifestsFilled -ModelsFile $modelsPath -RuntimeFile $runtimePath) {
        Write-Host "外部依赖清单已回填（本地模式），无需引导"
        return
    }
    throw "本地外部依赖清单尚未回填：请先在 GitHub Actions 运行 deps.yml（External Dependencies Mirror），回填提交与 deps-v1 Release 落地后 git pull 即可。"
}
if (-not $env:GH_TOKEN) { throw "缺少 GH_TOKEN（workflow 步骤需注入 github.token）" }

$repo = $env:GITHUB_REPOSITORY

# 目标分支：PR 盯基线分支；tag 触发回退路径盯默认分支；其余用当前分支
$branch = $env:GITHUB_REF_NAME
if ($env:GITHUB_EVENT_NAME -eq 'pull_request') {
    $branch = $env:GITHUB_BASE_REF
} elseif ($env:GITHUB_REF_TYPE -eq 'tag' -or $env:GITHUB_REF -like 'refs/tags/*') {
    $branch = gh api "repos/$repo" --jq '.default_branch' 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $branch) { $branch = 'main' }
}
if (-not $branch) { $branch = 'main' }

function Get-BranchHead {
    $sha = gh api "repos/$repo/commits/$branch" --jq '.sha' 2>$null
    if ($LASTEXITCODE -ne 0) { return $null }
    return $sha
}

# 取指定 ref 上的清单到临时文件；成功返回路径，失败返回 $null
function Get-RemoteManifest {
    param([string]$Ref, [string]$File)
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("deps-" + ($File -replace '[/\\]', '-') + "-$Ref.psd1")
    if (Test-Path $tmp) { Remove-Item $tmp -Force }
    $b64 = gh api "repos/$repo/contents/${File}?ref=$Ref" --jq '.content' 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $b64) { return $null }
    try {
        [System.IO.File]::WriteAllBytes($tmp, [Convert]::FromBase64String(($b64 -join '')))
    } catch { return $null }
    if (-not (Test-Path $tmp)) { return $null }
    return $tmp
}

function Test-ReleaseAssets {
    param([string]$Tag, [string[]]$Names)
    $json = gh api "repos/$repo/releases/tags/$Tag" 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $json) { return $false }
    try { $rel = $json | ConvertFrom-Json } catch { return $false }
    $have = @($rel.assets | ForEach-Object { $_.name })
    foreach ($n in $Names) {
        if ($have -notcontains $n) { return $false }
    }
    return $true
}

# 尝试从远端同步两份清单；返回是否均已回填
function Sync-RemoteManifests {
    $rm = Get-RemoteManifest -Ref $branch -File 'scripts/models.psd1'
    $rr = Get-RemoteManifest -Ref $branch -File 'scripts/runtime.psd1'
    if (-not $rm -or -not $rr) { return $false }
    if (-not (Test-ManifestsFilled -ModelsFile $rm -RuntimeFile $rr)) { return $false }
    Copy-Item $rm $modelsPath -Force
    Copy-Item $rr $runtimePath -Force
    return $true
}

# 用已同步到本地的清单判断 Release 资产是否齐全
function Test-MirrorReady {
    $m = Import-PowerShellDataFile -Path $modelsPath
    $r = Import-PowerShellDataFile -Path $runtimePath
    $tag = [string]$m.MirrorTag
    $names = @([string]$m.ModelsArchive, [string]$r.Ort.Zip, [string]$r.DirectMl.Zip)
    $script:mirrorTag = $tag
    return (Test-ReleaseAssets -Tag $tag -Names $names)
}

function Test-AllReady {
    if (-not (Sync-RemoteManifests)) { return $false }
    return (Test-MirrorReady)
}

# ── 快路径：远端清单已回填且镜像资产齐全 ────────────────────────────────────
if (Test-AllReady) {
    Write-Host "外部依赖镜像已就绪（$script:mirrorTag），清单已同步到本地工作区"
    return
}

Write-Host "外部依赖镜像未就绪；引导分支: $branch"

$startSha = Get-BranchHead
if (-not $startSha) { throw "无法读取分支 $branch 的 head" }

# ── 触发或复用 deps.yml 运行 ──────────────────────────────────────────────
$runId = $null
$startTime = (Get-Date).ToUniversalTime().AddMinutes(-2).ToString('yyyy-MM-ddTHH:mm:ssZ')
# 复用同 commit 的在途 deps.yml 运行（含 push paths 自动触发的），避免重复下载上游。
# 注意不能缩小时间窗：resolve 在单测之后才执行，push 触发的 deps.yml 可能已跑了数分钟。
$runsJson = gh run list --repo $repo --workflow deps.yml --branch $branch --limit 10 `
    --json databaseId,status,headSha 2>$null
if ($LASTEXITCODE -eq 0 -and $runsJson) {
    try {
        $runs = $runsJson | ConvertFrom-Json
        $cand = @($runs | Where-Object { $_.status -ne 'completed' -and $_.headSha -eq $env:GITHUB_SHA }) | Select-Object -First 1
        if ($cand) { $runId = $cand.databaseId }
    } catch { $runId = $null }
}
if ($runId) {
    Write-Host "复用已在途的 deps.yml 运行: $runId"
} elseif ($AllowBootstrap) {
    Write-Host "触发 deps.yml（ref=$branch）…"
    gh workflow run deps.yml --repo $repo --ref $branch
    if ($LASTEXITCODE -ne 0) { throw "触发 deps.yml 失败" }
    for ($i = 0; $i -lt 12; $i++) {
        Start-Sleep -Seconds 5
        $runId = gh run list --repo $repo --workflow deps.yml --branch $branch --event workflow_dispatch `
            --created ">=$startTime" --limit 1 --json databaseId --jq '.[0].databaseId // empty' 2>$null
        if ($runId) { break }
    }
    if (-not $runId) { throw "触发后 60s 内未找到 deps.yml 运行" }
    Write-Host "deps.yml 运行: $runId"
} else {
    Write-Host "PR 模式：不触发发布，等待基线分支上的引导完成…"
}

# ── 轮询：清单回填且 Release 资产就绪，或运行失败 ───────────────────────────
$deadline = (Get-Date).AddMinutes($TimeoutMinutes)
while ((Get-Date) -lt $deadline) {
    Start-Sleep -Seconds 20

    if (Test-AllReady) {
        Write-Host "外部依赖镜像已就绪（$script:mirrorTag），清单已更新到本地工作区"
        return
    }

    if ($runId) {
        $st = gh run view $runId --repo $repo --json status,conclusion --jq '.status + " " + .conclusion' 2>$null
        if ($st -match '^completed') {
            if ($st -notmatch 'success$') { throw "deps.yml 运行 $runId 失败（$st），引导终止" }
            Write-Host "deps.yml 运行成功，等待回填提交与 Release 资产可见…"
            $runId = $null
        }
    }
}
throw "等待外部依赖镜像引导超时（$TimeoutMinutes 分钟）。请检查 deps.yml 运行状态。"
