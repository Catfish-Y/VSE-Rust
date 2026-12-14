# ffmpeg / ffprobe（必需）

## 放什么

本目录放置两个文件：

```
third_party/ffmpeg/ffmpeg.exe
third_party/ffmpeg/ffprobe.exe
```

## 从哪下载

BtbN FFmpeg-Builds 的 **win64 LGPL 静态构建**（无外部 DLL 依赖，许可干净）：

- 下载页：https://github.com/BtbN/FFmpeg-Builds/releases/tag/latest
- 直链：https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-lgpl.zip
- 解压后在 `bin/` 内取 `ffmpeg.exe` 与 `ffprobe.exe` 放到本目录。

> 注意选 **lgpl** 后缀的包（不要 gpl / gpl-shared），与本项目的
> Apache-2.0 分发许可兼容（子进程调用隔离，见 THIRD_PARTY_NOTICES.md）。

## 版本要求

无严格版本要求，master-latest 即可（CI 用同一来源）。需支持
`rawvideo` 管道输出、`fps`/`crop`/`scale` 滤镜、`-f srt` 软字幕导出。