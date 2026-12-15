# shellcheck shell=bash
# FFmpeg 精简构建的全部输入，逐项锁定版本 + SHA-256。
#
# 为什么自己编而不是下载现成包（2026-12-15 实测结论）：
#   ① BtbN win64-lgpl 静态包：ffmpeg.exe 132.91MB + ffprobe.exe 132.70MB
#      = 265.62MB（本机实测字节数），两个 exe 各自静态链接了同一套全量库，重复占体积。
#   ② BtbN/gyan 的 shared 包只省约 14%（DLL 总量本身就大），且 gyan 是 GPLv3，
#      与本项目 Apache-2.0 分发不兼容。
#   ③ 社区精简包（my-ffmpeg / dacsang97 等，约 23MB）虽小巧且 LGPL，但组件白名单
#      与本项目需求不匹配：前者缺 subrip/movtext 解码器（软字幕导出会失败），
#      后者缺 rawvideo muxer（抽帧管道直接报 "Requested output format 'rawvideo'
#      is not known"，已实测 exit 127）。
#   → 只有关键路径自己控制组件白名单，才能同时满足「小」「LGPL」「功能齐全」。
#
# 许可：全部输入均为 LGPL/BSD/zlib/Apache 兼容，configure 不带 --enable-gpl /
# --enable-version3 / --enable-nonfree，产物为 LGPL-2.1-or-later。
# 对应源码随发布包提供获取方式（见 THIRD_PARTY_NOTICES.md）。

# ── 目标产物 ────────────────────────────────────────────────────────────────
FFMPEG_VERSION=9.1
FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
# FFmpeg 官方发布签名公钥指纹（https://ffmpeg.org/ffmpeg-devel.asc）
# 源码 tarball 除 SHA-256 外再验一次 GPG 签名，双重防篡改。
FFMPEG_SIGNING_KEY_FPR=FCF986EA15E6E293A5644F10B4322F04D67658D8

# AV1 软解：FFmpeg 原生 av1 解码器只走硬解（hw_configs），CPU 场景必须 dav1d。
DAV1D_VERSION=1.5.4
DAV1D_SHA256=686616b7c69eb88d44459391ab25cac13b6647a3b288835c5784e71c1514a5c5

# zlib / bzip2：不是可选优化，而是**容器兼容硬需求**（源码实证）：
#   · libavformat/mov.c:6774  —— 压缩 moov（cmov）的 MP4 无 zlib 直接
#     报 "this file requires zlib support compiled in" 并返回 ENOSYS；
#     这类 MP4 常见于早期 QuickTime / 部分剪辑软件导出。
#   · libavformat/matroskadec.c:1741/1774 —— MKV 轨道头压缩
#     （ContentCompAlgo=0 zlib / 1 bzlib，mkvmerge 旧版默认开启）
#     无对应库时报 "Unsupported encoding type"，整条流不可读。
#   · libavcodec/svq3.c:1244 —— SVQ3 带水印流需要 zlib。
# 二者均为宽松许可（zlib License / BSD-4-like），静态链接不污染 LGPL。
# 体积代价合计约 200KB，换来上述容器可读性，必须启用。
ZLIB_VERSION=1.3.1
ZLIB_SHA256=9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23
BZIP2_VERSION=1.0.8
BZIP2_SHA256=ab5a03176ee106d3f0fa90e381da478ddae405918153cca248e682cd0c4a2269

# ── 构建工具（只在 CI 用，绝不随产物分发）──────────────────────────────────
# llvm-mingw：Ubuntu 上交叉编译 Windows x64，UCRT 目标（Win10+ 自带 UCRT）。
LLVM_MINGW_VERSION=20261104
LLVM_MINGW_SHA256=919380403de87dca3c581c2053230cd298af5e891286628ba0613b7fed370926

# meson 从 PyPI sdist 取（GitHub release 资产在本项目网络环境下多次下载失败，
# 且 PyPI 提供官方 digest 可比对）。dav1d 要求 meson >= 0.54。
MESON_VERSION=1.12.1
MESON_SHA256=ab0a6ca09f8ef70c564c8241fb5a23957886a0b53fb58412b5e07eaf07dba743
MESON_URL=https://files.pythonhosted.org/packages/f9/c9/8c9983f4f3d9c4e22fd76bcf8cd053e4472aefae45fd044669b6daa34b53/meson-1.12.1.tar.gz

# ninja / nasm 用 Ubuntu 系统包（apt: ninja-build nasm），不在此锁定：
#   · ninja 官方 win zip 在本网络环境三次续传均失败，且我们只需 Linux 版；
#   · nasm 缺失会让 dav1d / FFmpeg 的 x86 汇编退化为纯 C（慢数倍），
#     故 build-ffmpeg.sh 启动时硬性检查这两个命令存在。
# dav1d 要求 nasm >= 2.14（meson.build 显式报错），Ubuntu 22.04+ 自带 2.15+。
