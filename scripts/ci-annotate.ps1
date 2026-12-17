# 供 workflow 的 pwsh 步骤在开头 dot-source：
#   . ./scripts/ci-annotate.ps1
#   Invoke-Annotated -Label "步骤名" -Script { ... }
#
# GitHub Actions 的 job 日志下载 API 需要 admin 权限，而 error annotation
# 可通过公开 API 读取。步骤失败时把末尾 TailLines 行输出（含异常定位）以
# ::error:: 注解回写，便于无 admin 令牌时仍能定位失败原因。
function Invoke-Annotated {
    param(
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $true)][scriptblock]$Script,
        [int]$TailLines = 40
    )
    $log = Join-Path ([System.IO.Path]::GetTempPath()) ("hse-ci-" + [Guid]::NewGuid().ToString('N') + ".log")
    $code = 0
    $ErrorActionPreference = 'Stop'
    $global:LASTEXITCODE = 0
    try {
        & $Script *>&1 | Tee-Object -FilePath $log | Out-Host
        if ($LASTEXITCODE -ne 0) { $code = $LASTEXITCODE }
    } catch {
        $code = 1
        $detail = ($_ | Out-String).Trim()
        if (-not $detail) { $detail = '未知错误' }
        Write-Host $detail
        Add-Content -Path $log -Value $detail -Encoding UTF8
    }
    if ($code -ne 0) {
        if (Test-Path $log) {
            foreach ($line in @(Get-Content -Path $log -ErrorAction SilentlyContinue | Select-Object -Last $TailLines)) {
                $text = ([string]$line) -replace '%', '%25' -replace "`r", '' -replace "`n", '%0A'
                if ($text.Trim()) { Write-Host "::error::$text" }
            }
        }
        Write-Host "::error::$Label 失败（退出码 $code）"
        Remove-Item $log -Force -ErrorAction SilentlyContinue
        exit $code
    }
    Remove-Item $log -Force -ErrorAction SilentlyContinue
}
