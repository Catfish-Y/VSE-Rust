<#
.SYNOPSIS
在 Windows 上对精简 FFmpeg 产物做功能冒烟（HSE 关键路径全覆盖）。

.DESCRIPTION
交叉编译在 Ubuntu 完成，产物是 Windows PE，无法在 Linux 上执行；
真正的功能验证必须在这里做。本脚本覆盖 crates/hse-video 的**全部**调用形态：

  1. ffprobe -print_format json -show_streams -show_format   → probe.rs:62
  2. ffmpeg -ss T -i V -frames:v 1 -vf scale=W:-2,format=rgb24 -f rawvideo pipe:1
                                                            → decode.rs:303（seek 单帧）
  3. ffmpeg -i V -vf fps=F,crop=...,scale=...,format=rgb24 -f rawvideo pipe:1
                                                            → decode.rs:109（顺序帧流）
  4. ffmpeg -i V -map 0:s:N -c:s srt out.srt                → probe.rs:123（软字幕导出）

判据不是"退出码 0"，而是**字节数精确等于理论值**与**SRT 内容往返一致**：
社区精简包正是靠"能跑起来"骗过粗检查，实际缺 rawvideo muxer / 字幕解码器。

样本由 -FfmpegForFixtures 指定的**完整版** ffmpeg 生成（精简包没有编码器，
不能自己造样本）。CI 里该参数指向单独下载的官方全量构建。

.PARAMETER Dir
待验证产物目录（含 ffmpeg.exe / ffprobe.exe）。

.PARAMETER FfmpegForFixtures
用于生成测试样本的完整版 ffmpeg.exe 路径。省略则用 -Dir 里的 ffmpeg.exe
（仅当它本身带编码器时可行，例如验证官方全量包）。

.PARAMETER WorkDir
样本与中间文件目录，默认临时目录下的 hse-ffmpeg-smoke。

.PARAMETER SkipSizeCheck
跳过体积上限检查。仅供拿官方全量包（约 265MB）做脚本自测时使用；
精简产物必须过这道门禁，否则白名单失效不会被发现。

.EXAMPLE
pwsh scripts/smoke-ffmpeg.ps1 -Dir dist/ffmpeg -FfmpegForFixtures ci-assets/ffmpeg-full.exe
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Dir,
    [string]$FfmpegForFixtures,
    [string]$WorkDir,
    [switch]$AllowVersion3,
    [switch]$SkipSizeCheck
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$ff  = Join-Path (Resolve-Path $Dir) 'ffmpeg.exe'
$fp  = Join-Path (Resolve-Path $Dir) 'ffprobe.exe'
foreach ($p in @($ff, $fp)) {
    if (-not (Test-Path $p)) { throw "缺少待验证产物: $p" }
}
$gen = if ($FfmpegForFixtures) { (Resolve-Path $FfmpegForFixtures).Path } else { $ff }
if (-not (Test-Path $gen)) { throw "缺少样本生成用 ffmpeg: $gen" }

if (-not $WorkDir) { $WorkDir = Join-Path ([System.IO.Path]::GetTempPath()) 'hse-ffmpeg-smoke' }
New-Item -ItemType Directory -Force $WorkDir | Out-Null
$WorkDir = (Resolve-Path $WorkDir).Path

$pass = 0
function Ok($msg)   { Write-Host "  [ok ] $msg"; $script:pass++ }
function Fail($msg) { throw "冒烟失败: $msg" }
function Head($msg) { Write-Host ""; Write-Host "===== $msg =====" }

# 原生命令统一走这里：stderr 单独收，退出码非 0 直接失败并回显 stderr。
# 注意 PowerShell 里 2>&1 会把 $LASTEXITCODE 语义搞乱，这里用文件重定向。
function Run {
    param([string]$Exe, [string[]]$Arguments, [string]$StdoutFile)
    $errFile = [System.IO.Path]::GetTempFileName()
    try {
        if ($StdoutFile) {
            $p = Start-Process -FilePath $Exe -ArgumentList $Arguments -NoNewWindow -Wait -PassThru `
                 -RedirectStandardOutput $StdoutFile -RedirectStandardError $errFile
        } else {
            $p = Start-Process -FilePath $Exe -ArgumentList $Arguments -NoNewWindow -Wait -PassThru `
                 -RedirectStandardError $errFile
        }
        $err = (Get-Content $errFile -Raw -ErrorAction SilentlyContinue)
        if ($p.ExitCode -ne 0) {
            throw "$([System.IO.Path]::GetFileName($Exe)) 退出码 $($p.ExitCode)`n$err"
        }
        return $err
    } finally { Remove-Item $errFile -Force -ErrorAction SilentlyContinue }
}

Head "0. 版本与组件清单"
$ver = & $ff -hide_banner -version 2>&1 | Out-String
Write-Host ($ver -split "`n")[0]
if ($ver -match '--enable-gpl|--enable-nonfree') {
    Fail "产物含 GPL/nonfree 配置，违反 LGPL 分发要求"
}
if ($ver -match '--enable-version3') {
    if (-not $AllowVersion3) { Fail "产物含 --enable-version3（LGPLv3），与本项目 LGPL-2.1+ 目标不符" }
    Write-Warning "产物含 --enable-version3，已按 -AllowVersion3 放行（仅自测用）"
}
Ok "许可配置检查通过"

# configure 对拼错的组件名只警告不报错，必须逐项回查实际清单。
# ⚠️ 这里必须用 **codec 显示名**（.p.name），不是 configure 的组件名：
#    movtext 组件 → 显示 mov_text；msmpeg4v3 组件 → 显示 msmpeg4。
#    （已从 FFmpeg 9.1 源码 libavcodec/movtextdec.c:595 / msmpeg4dec.c:907 核实）
$need = @{
    '-decoders' = @('h264','hevc','libdav1d','vp9','mpeg4','mpeg2video','subrip','mov_text','rawvideo')
    '-muxers'   = @('rawvideo','srt')
    '-filters'  = @('fps','crop','scale','format','hwdownload','scale_d3d11','scale_d3d12','setparams')
    '-demuxers' = @('mov','matroska','mpegts','avi')
    # srt 与 subrip 是独立编码器：probe.rs 用 -c:s srt，二者都必须在
    '-encoders' = @('rawvideo','subrip','srt')
}
foreach ($k in $need.Keys) {
    $list = & $ff -hide_banner $k 2>&1 | Out-String
    # 清单行形如 " VFS..D h264   H.264 ..."；demuxer 的名字字段是逗号别名列表
    # （"D   mov,mp4,m4a,3gp,3g2,mj2  QuickTime / MOV"），必须按逗号拆开比对，
    # 否则 mov 这类别名首项会被漏判。
    $names = New-Object 'System.Collections.Generic.HashSet[string]'
    foreach ($line in ($list -split "`n")) {
        # 标志位长度随子命令变化：decoders 是 6 位（VFS..D），
        # demuxers/muxers 只有 1~3 位（" D   mov,mp4,..."），故放宽到 1..8。
        # 表头 "D.. = Demuxing supported" 会被解析成 "=" 之类的伪名，无害。
        if ($line -match '^\s*[A-Z.]{1,8}\s+(\S+)') {
            foreach ($alias in ($Matches[1] -split ',')) { [void]$names.Add($alias) }
        }
    }
    foreach ($n in $need[$k]) {
        if (-not $names.Contains($n)) { Fail "$k 缺少必需组件 $n" }
    }
    Ok "$k 必需组件齐全（$($need[$k] -join ', ')）"
}

# D3D12VA（默认）+ D3D11VA（回退）编译门禁：依赖 --enable-d3d12va /
# --enable-d3d11va 与对应的 *_d3d12va / *_d3d11va(2) hwaccel。
# 只检查编译能力；实机硬解另见第 6 节（CI runner 可能无 GPU，不作发布门禁）。
$hwList = & $ff -hide_banner -hwaccels 2>&1 | Out-String
foreach ($hwName in @('d3d11va','d3d12va')) {
    if ($hwList -notmatch "(?m)^\s*$hwName\s*$") {
        Fail "产物缺少 $hwName 硬件加速支持（-hwaccels 未列出）"
    }
}
Ok "已编译 D3D12VA + D3D11VA 硬件解码（-hwaccels 含 d3d12va、d3d11va）"

Head "1. 生成测试样本（用完整版 ffmpeg）"
# 统一 320x240 / 25fps / 3s，便于精确推算抽帧字节数
$srcArgs = @('-hide_banner','-loglevel','error','-y','-f','lavfi',
             '-i','testsrc2=size=320x240:rate=25','-t','3')
$mp4 = Join-Path $WorkDir 'sample.mp4'
Run $gen ($srcArgs + @('-c:v','mpeg4','-q:v','5',$mp4)) | Out-Null
$mkv = Join-Path $WorkDir 'sample.mkv'
# MKV 用 vp9：白名单内的真实场景编码（webm/mkv 常见），且能覆盖 mkv demuxer。
# 不用 ffv1（无损归档编码，不在白名单，真实用户视频几乎不会遇到；
# 第三轮 CI 实测：精简版无 ffv1 解码器导致冒烟误报）。
Run $gen ($srcArgs + @('-c:v','libvpx-vp9','-b:v','200k',$mkv)) | Out-Null
$ts  = Join-Path $WorkDir 'sample.ts'
Run $gen ($srcArgs + @('-c:v','mpeg2video','-q:v','5','-f','mpegts',$ts)) | Out-Null
$avi = Join-Path $WorkDir 'sample.avi'
Run $gen ($srcArgs + @('-c:v','mpeg4','-q:v','5','-f','avi',$avi)) | Out-Null
Ok "已生成 mp4 / mkv / ts / avi 四种容器样本"

# 软字幕样本：mov_text（MP4）与 subrip（MKV）两种，覆盖两条解码路径
$srt = Join-Path $WorkDir 'in.srt'
@"
1
00:00:00,000 --> 00:00:01,000
Hello HSE

2
00:00:01,500 --> 00:00:02,500
第二句字幕

"@ | Set-Content -Path $srt -Encoding UTF8
$subMp4 = Join-Path $WorkDir 'sub.mp4'
Run $gen @('-hide_banner','-loglevel','error','-y','-i',$mp4,'-i',$srt,
           '-map','0:v','-map','1:0','-c:v','copy','-c:s','mov_text',$subMp4) | Out-Null
$subMkv = Join-Path $WorkDir 'sub.mkv'
Run $gen @('-hide_banner','-loglevel','error','-y','-i',$mp4,'-i',$srt,
           '-map','0:v','-map','1:0','-c:v','copy','-c:s','srt',$subMkv) | Out-Null
Ok "已生成 mov_text / subrip 两种软字幕样本"

Head "2. ffprobe 元数据（probe.rs:62）"
foreach ($f in @($mp4, $mkv, $ts, $avi, $subMp4, $subMkv)) {
    $jsonFile = Join-Path $WorkDir 'probe.json'
    Run $fp @('-v','error','-print_format','json','-show_streams','-show_format',$f) $jsonFile | Out-Null
    $j = Get-Content $jsonFile -Raw | ConvertFrom-Json
    $v = $j.streams | Where-Object { $_.codec_type -eq 'video' } | Select-Object -First 1
    if (-not $v) { Fail "$([System.IO.Path]::GetFileName($f)) 无视频流" }
    if ($v.width -ne 320 -or $v.height -ne 240) {
        Fail "$f 分辨率异常: $($v.width)x$($v.height)"
    }
    if (-not $v.avg_frame_rate -and -not $v.r_frame_rate) { Fail "$f 缺帧率字段" }
    # MKV（vp9 等）的 stream.duration 可能为空，probe.rs 会回落到 format.duration，
    # 这里同样要求二者至少有一个可用（与 Rust 侧逻辑一致）。
    $dur = if ($v.duration) { $v.duration } else { $j.format.duration }
    if (-not $dur -or [double]$dur -le 0) { Fail "$f 无法读取时长" }
    Ok "$([System.IO.Path]::GetFileName($f)) 元数据齐全（${dur}s）"
}
# 字幕轨识别：probe.rs 过滤图形字幕，这里确认文字轨可见
foreach ($f in @($subMp4, $subMkv)) {
    $jsonFile = Join-Path $WorkDir 'probe.json'
    Run $fp @('-v','error','-print_format','json','-show_streams',$f) $jsonFile | Out-Null
    $j = Get-Content $jsonFile -Raw | ConvertFrom-Json
    $s = $j.streams | Where-Object { $_.codec_type -eq 'subtitle' }
    if (-not $s) { Fail "$f 未识别到字幕轨" }
    Ok "$([System.IO.Path]::GetFileName($f)) 字幕轨可见（$($s.codec_name)）"
}

Head "3. seek 单帧（decode.rs:303）"
# scale=160:-2 → 160x120，rgb24 单帧 = 160*120*3 = 57600 B
foreach ($f in @($mp4, $mkv, $ts, $avi)) {
    $out = Join-Path $WorkDir 'seek.rgb'
    Run $ff @('-hide_banner','-loglevel','error','-ss','1.000','-i',$f,'-frames:v','1',
              '-vf','scale=160:-2,format=rgb24','-f','rawvideo','-pix_fmt','rgb24','pipe:1') $out | Out-Null
    $len = (Get-Item $out).Length
    if ($len -ne 57600) { Fail "$f seek 单帧字节数 $len ≠ 57600" }
    Ok "$([System.IO.Path]::GetFileName($f)) seek rgb24 = $len B"
}
# 灰度路径（M1 掩码链路仍在用）：160*120 = 19200 B
$out = Join-Path $WorkDir 'seek.gray'
Run $ff @('-hide_banner','-loglevel','error','-ss','1.000','-i',$mp4,'-frames:v','1',
          '-vf','scale=160:-2,format=gray','-f','rawvideo','-pix_fmt','gray','pipe:1') $out | Out-Null
if ((Get-Item $out).Length -ne 19200) { Fail "seek gray 字节数不符" }
Ok "seek gray = 19200 B"

Head "4. 顺序帧流 fps+crop+scale（decode.rs:109）"
# fps=5 × 3s = 15 帧；crop 200x60 → scale 160:-2 → 160x48；rgb24 = 23040 B/帧
# 合计 15 × 23040 = 345600 B。字节数精确匹配才能证明 rawvideo muxer 与滤镜链都在。
foreach ($f in @($mp4, $mkv, $ts, $avi)) {
    $out = Join-Path $WorkDir 'seq.rgb'
    Run $ff @('-hide_banner','-loglevel','error','-i',$f,
              '-vf','fps=5,crop=200:60:60:170,scale=160:-2,format=rgb24',
              '-an','-sn','-f','rawvideo','-pix_fmt','rgb24','pipe:1') $out | Out-Null
    $len = (Get-Item $out).Length
    if ($len -ne 345600) { Fail "$f 顺序帧流字节数 $len ≠ 345600（滤镜链或 rawvideo muxer 异常）" }
    Ok "$([System.IO.Path]::GetFileName($f)) fps+crop+scale rgb24 = $len B"
}
# 无 crop/scale 的灰度全帧：15 × 320×240 = 1152000 B
$out = Join-Path $WorkDir 'seq.gray'
Run $ff @('-hide_banner','-loglevel','error','-i',$mp4,'-vf','fps=5,format=gray',
          '-an','-sn','-f','rawvideo','-pix_fmt','gray','pipe:1') $out | Out-Null
if ((Get-Item $out).Length -ne 1152000) { Fail "顺序灰度帧流字节数不符" }
Ok "fps gray 全帧 = 1152000 B"
# -ss / -t 组合（M1 分段检测用）：从 1s 起取 1s，fps=5 → 5 帧
$out = Join-Path $WorkDir 'seg.rgb'
Run $ff @('-hide_banner','-loglevel','error','-ss','1.000','-i',$mp4,'-t','1.000',
          '-vf','fps=5,format=rgb24','-an','-sn','-f','rawvideo','-pix_fmt','rgb24','pipe:1') $out | Out-Null
$len = (Get-Item $out).Length
if ($len -ne (5 * 320 * 240 * 3)) { Fail "-ss/-t 分段抽帧字节数 $len 不符" }
Ok "-ss 1 -t 1 分段抽帧 = $len B"

Head "5. 软字幕导出（probe.rs:123）"
foreach ($pair in @(@($subMp4, 'mov_text'), @($subMkv, 'subrip'))) {
    $f = $pair[0]; $codec = $pair[1]
    $outSrt = Join-Path $WorkDir "out-$codec.srt"
    Run $ff @('-hide_banner','-loglevel','error','-y','-i',$f,'-map','0:s:0','-c:s','srt',$outSrt) | Out-Null
    if (-not (Test-Path $outSrt)) { Fail "$codec 导出未生成文件" }
    # SRT 一律 UTF-8。Windows PowerShell 5.1 的 Get-Content 默认按系统 ANSI
    # （中文系统上是 GB2312）解码，会把中文读成乱码导致误判，必须显式指定 UTF8。
    $txt = [System.IO.File]::ReadAllText($outSrt, [System.Text.Encoding]::UTF8)
    if ($txt -notmatch 'Hello HSE')      { Fail "$codec 导出丢失第一条字幕文本" }
    if ($txt -notmatch '第二句字幕')      { Fail "$codec 导出丢失中文字幕（编码问题）" }
    if ($txt -notmatch '00:00:01,500')   { Fail "$codec 导出时间戳异常" }
    Ok "$codec → srt 内容与时间戳往返一致"
}

Head "6. D3D12VA / D3D11VA 实机硬解链（GPU 侧 fps+裁剪+回读，尽力而为，不构成发布门禁）"
# mpeg2video 在白名单内；CI runner 可能无 GPU/驱动，失败时跳过。
# 与 hse-video 的 GPU 路径同构（ROI 200x60 → 1 帧 gray = 12000 B）：
#   D3D12VA（默认）：d3d12 输出 → GPU fps → scale_d3d12 裁剪 → hwdownload → setparams → gray
#   D3D11VA（回退）：d3d11 输出 → GPU fps → scale_d3d11 裁剪 → hwdownload → gray
$hwOut12 = Join-Path $WorkDir 'hw_decode_d3d12.gray'
$hwErr12 = Join-Path $WorkDir 'hw_decode_d3d12.err'
try {
    $hw12 = Start-Process -FilePath $ff -ArgumentList @(
        '-hide_banner','-loglevel','error','-y',
        '-hwaccel','d3d12va','-hwaccel_device','0','-hwaccel_output_format','d3d12',
        '-i',$ts,'-frames:v','1','-an','-sn',
        '-vf','fps=5,scale_d3d12=width=200:height=60:format=nv12:crop_x=60:crop_y=170:crop_w=200:crop_h=60,hwdownload,format=nv12,setparams=range=unknown:colorspace=unknown:color_primaries=unknown:color_trc=unknown,format=gray',
        '-f','rawvideo','-pix_fmt','gray','pipe:1'
    ) -NoNewWindow -Wait -PassThru -RedirectStandardOutput $hwOut12 -RedirectStandardError $hwErr12
    $len = if (Test-Path $hwOut12) { (Get-Item $hwOut12).Length } else { 0 }
    if ($hw12.ExitCode -eq 0 -and $len -eq 12000) {
        Ok "D3D12VA GPU 滤镜链一帧成功（mpeg2video → scale_d3d12 crop → hwdownload → 12000 B）"
    } else {
        $e12 = if (Test-Path $hwErr12) { (Get-Content $hwErr12 -Raw -ErrorAction SilentlyContinue) } else { '' }
        Write-Host "  [skip] 当前环境无可用 D3D12VA 设备或滤镜链（exit=$($hw12.ExitCode), bytes=$len）：$($e12 -replace '\r?\n',' ')"
    }
} catch {
    Write-Host "  [skip] D3D12VA 实机冒烟异常: $_"
}

$hwOut = Join-Path $WorkDir 'hw_decode_d3d11.gray'
$hwErr = Join-Path $WorkDir 'hw_decode_d3d11.err'
try {
    $hw = Start-Process -FilePath $ff -ArgumentList @(
        '-hide_banner','-loglevel','error','-y',
        '-hwaccel','d3d11va','-hwaccel_device','0','-hwaccel_output_format','d3d11',
        '-i',$ts,'-frames:v','1','-an','-sn',
        '-vf','fps=5,scale_d3d11=width=200:height=60:format=nv12:crop_x=60:crop_y=170:crop_w=200:crop_h=60,hwdownload,format=nv12,format=gray',
        '-f','rawvideo','-pix_fmt','gray','pipe:1'
    ) -NoNewWindow -Wait -PassThru -RedirectStandardOutput $hwOut -RedirectStandardError $hwErr
    $len = if (Test-Path $hwOut) { (Get-Item $hwOut).Length } else { 0 }
    if ($hw.ExitCode -eq 0 -and $len -eq 12000) {
        Ok "D3D11VA GPU 滤镜链一帧成功（mpeg2video → scale_d3d11 crop → hwdownload → 12000 B）"
    } else {
        Write-Host "  [skip] 当前环境无可用 D3D11VA 设备或滤镜链（exit=$($hw.ExitCode), bytes=$len），跳过实机硬解；HSE 运行时会自动回退 CPU"
    }
} catch {
    Write-Host "  [skip] D3D11VA 实机冒烟异常: $_"
}

Head "7. 体积与依赖"
$sizes = @{}
foreach ($n in @('ffmpeg.exe','ffprobe.exe')) {
    $sizes[$n] = (Get-Item (Join-Path $Dir $n)).Length
}
$totalMB = [math]::Round(($sizes['ffmpeg.exe'] + $sizes['ffprobe.exe']) / 1MB, 2)
Write-Host ("  ffmpeg.exe  {0:N2} MB" -f ($sizes['ffmpeg.exe'] / 1MB))
Write-Host ("  ffprobe.exe {0:N2} MB" -f ($sizes['ffprobe.exe'] / 1MB))
Write-Host "  合计 $totalMB MB"
$manifestPath = Join-Path $PSScriptRoot 'ffmpeg-asset.psd1'
if ($SkipSizeCheck) {
    Write-Warning "已按 -SkipSizeCheck 跳过体积门禁（仅自测用）"
} elseif (Test-Path $manifestPath) {
    $m = Import-PowerShellDataFile -Path $manifestPath
    if ($totalMB -gt $m.MaxTotalMB) {
        Fail "产物合计 $totalMB MB 超过上限 $($m.MaxTotalMB) MB（白名单可能失效）"
    }
    Ok "体积在上限 $($m.MaxTotalMB) MB 内"
}

Write-Host "`n冒烟全部通过：$pass 项检查"
