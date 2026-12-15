# ffmpeg / ffprobe（必需）

## 放什么

本目录放置两个文件：

```
third_party/ffmpeg/ffmpeg.exe
third_party/ffmpeg/ffprobe.exe
```

## 从哪获取（v0.3.0 起：本仓库自建精简 LGPL 构建）

```powershell
# 仓库根目录执行：下载 + 逐文件字节数/SHA256 校验 + 体积门禁
pwsh scripts/fetch-ffmpeg.ps1 -Dest third_party/ffmpeg
```

产物由本仓库 `.github/workflows/ffmpeg.yml` 交叉编译、在 Windows 上功能冒烟通过后，
发布为本仓库的独立 tag（形如 `ffmpeg-9.1-hse1`）。
清单（tag / URL / 字节数 / SHA256 / 体积上限）见 `scripts/ffmpeg-asset.psd1`。

> **首次引导全自动**：清单里 `Size = 0` / `Sha256 = ''` 表示尚未回填，
> 此时 fetch 脚本会**明确拒绝下载**（不放行未校验的二进制）。
> 首次 push 时 CI 自动调用 ffmpeg.yml 构建+冒烟+发布，backfill job 把实测
> 字节数与 SHA256 写回清单并 `[skip ci]` 提交推回 main——无需人工回填。
> 本地在回填提交落地后 `git pull` 即可正常 fetch。

### 为什么不用第三方现成包（2026-12-15 实测）

| 方案 | 两个 exe 合计 | 问题 |
|---|---|---|
| BtbN win64-lgpl 静态 | **265.62 MB** | 各自静态链接同一套全量库，体积过大 |
| BtbN win64-lgpl-shared | 约 228 MB | 只省约 14%，还要多带一堆 DLL |
| gyan 构建 | — | **GPLv3**，与本项目分发不兼容 |
| 社区精简包 | 约 23 MB | 白名单不匹配：缺 `rawvideo` muxer（抽帧失败）或字幕解码器（软字幕导出失败） |
| **本仓库自建** | 目标 < 40 MB | 白名单严格对齐 HSE 实际调用 |

## 构建配方

- `scripts/build-ffmpeg.sh` —— 组件白名单 + 完整 configure 行 + PE 静态自检
- `scripts/ffmpeg-versions.sh` —— 版本 / URL / SHA256 锁定（FFmpeg 另做 GPG 验签）
- `scripts/smoke-ffmpeg.ps1` —— Windows 功能冒烟（判据是**字节数精确匹配**，不是退出码 0）

只启用 HSE 实际用到的组件：常见容器 demuxer、视频与文字字幕解码器、
`fps`/`crop`/`scale`/`format` 滤镜、`rawvideo`/`srt` muxer；
关闭其余编码器、网络协议、设备与特效滤镜。静态链接 dav1d / zlib / bzip2，
产物只依赖 Windows 10+ 自带系统 DLL。

许可为 LGPL-2.1-or-later（未启用 GPL / version3 / nonfree），
发布包内附 `licenses/` 许可原文与 `BUILD-INFO.txt`（源码 URL + SHA256 + configure 行），
详见 `THIRD_PARTY_NOTICES.md`。

## 已有可用 ffmpeg 时

直接设环境变量指向它们，无需下载：

```powershell
$env:HSE_FFMPEG  = "C:\path\to\ffmpeg.exe"
$env:HSE_FFPROBE = "C:\path\to\ffprobe.exe"
```

需支持：`rawvideo` 管道输出、`fps`/`crop`/`scale` 滤镜、`-f srt` 软字幕导出、
`ffprobe -print_format json -show_streams -show_format`。