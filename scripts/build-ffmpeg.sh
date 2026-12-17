#!/usr/bin/env bash
# 构建 HSE 专用的精简 LGPL FFmpeg（ffmpeg.exe + ffprobe.exe，Windows x64）。
#
# 在 Ubuntu 上用 llvm-mingw 交叉编译。产物静态链接、无第三方 DLL 依赖，
# 只依赖 Windows 10+ 自带的 UCRT / kernel32 等系统库。
#
# 重要：本脚本产出的是 Windows PE 可执行文件，**不能在 Linux 上运行**。
# 因此这里只做「PE 静态自检」（魔数 / 架构 / 导入表无第三方 DLL /
# 组件名字符串存在性），真正的功能冒烟由 ffmpeg.yml 的 Windows job
# （scripts/smoke-ffmpeg.ps1）执行：抽帧字节数、软字幕导出、探测 JSON。
#
# 组件白名单严格对齐 HSE 实际调用（crates/hse-video）：
#   - ffprobe -print_format json -show_streams -show_format   → 常见容器 demuxer + parser
#   - ffmpeg -vf fps,crop,scale,format=rgb24|gray -f rawvideo pipe:1  → 视频解码 + swscale + rawvideo muxer
#   - ffmpeg -hwaccel d3d12va -hwaccel_device N -hwaccel_output_format d3d12
#            -vf fps=F,scale_d3d12=...:crop_x=..,hwdownload,format=nv12,setparams=...,format=...
#            （D3D11VA 回退链同构：d3d11va + scale_d3d11）
#                                                            → GPU 侧 fps/裁剪 + 回读 + CPU 滤镜（GPU 模式）
#   - ffmpeg -map 0:s:N -c:s srt out.srt                      → 文字字幕解码器 + subrip 编码器 + srt muxer
# 其余（编码器、网络协议、设备、滤镜特效、ffplay）全部关闭。
#
# 用法：scripts/build-ffmpeg.sh [输出目录]
# 依赖：curl tar xz make python3 pkg-config gnupg（CI 里由 workflow 安装）
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck disable=SC1091
source "$root/scripts/ffmpeg-versions.sh"

out="${1:-$root/dist/ffmpeg}"
work="$root/build/ffmpeg-cross"
jobs="$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)"
mkdir -p "$work/downloads" "$work/tools" "$out"

say() { printf '\n=== %s ===\n' "$*"; }

# 下载 + SHA-256 校验（已存在且校验通过则跳过，CI 缓存友好）
fetch() { # url filename sha256
  local url="$1" file="$work/downloads/$2" want="$3"
  if [ ! -f "$file" ] || [ "$(sha256sum "$file" | cut -d' ' -f1)" != "$want" ]; then
    echo "  [get] $2"
    curl -fL --retry 5 --retry-delay 3 --retry-all-errors -o "$file.part" "$url"
    mv "$file.part" "$file"
  fi
  local got
  got="$(sha256sum "$file" | cut -d' ' -f1)"
  if [ "$got" != "$want" ]; then
    echo "SHA-256 不符: $2 期望 $want 实得 $got" >&2
    exit 1
  fi
  echo "  [ok ] $2"
}

unpack() { # archive dir
  [ -d "$2" ] || { mkdir -p "$2"; tar -xf "$1" -C "$2" --strip-components=1; }
}

# ── 1. 源码 ─────────────────────────────────────────────────────────────────
say "获取并校验源码"
fetch "https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz" \
      "ffmpeg-${FFMPEG_VERSION}.tar.xz" "$FFMPEG_SHA256"
fetch "https://downloads.videolan.org/pub/videolan/dav1d/${DAV1D_VERSION}/dav1d-${DAV1D_VERSION}.tar.xz" \
      "dav1d-${DAV1D_VERSION}.tar.xz" "$DAV1D_SHA256"
# zlib / bzip2：容器兼容硬需求（压缩 moov 的 MP4、MKV 轨道头压缩），详见 ffmpeg-versions.sh
fetch "https://zlib.net/fossils/zlib-${ZLIB_VERSION}.tar.gz" \
      "zlib-${ZLIB_VERSION}.tar.gz" "$ZLIB_SHA256"
fetch "https://sourceware.org/pub/bzip2/bzip2-${BZIP2_VERSION}.tar.gz" \
      "bzip2-${BZIP2_VERSION}.tar.gz" "$BZIP2_SHA256"

# GPG 二次校验：SHA-256 防传输损坏，签名防上游被替换
if command -v gpg >/dev/null 2>&1; then
  curl -fL --retry 3 -o "$work/downloads/ffmpeg.asc" \
    "https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz.asc"
  curl -fL --retry 3 -o "$work/downloads/ffmpeg-devel.asc" "https://ffmpeg.org/ffmpeg-devel.asc"
  export GNUPGHOME="$work/gnupg"
  mkdir -p "$GNUPGHOME"; chmod 700 "$GNUPGHOME"
  gpg --batch --quiet --import "$work/downloads/ffmpeg-devel.asc"
  # 指纹必须与 pin 一致，否则视为密钥被替换
  if ! gpg --batch --list-keys --with-colons | grep -q "^fpr:::::::::${FFMPEG_SIGNING_KEY_FPR}:"; then
    echo "FFmpeg 签名公钥指纹不符，终止" >&2; exit 1
  fi
  gpg --batch --verify "$work/downloads/ffmpeg.asc" "$work/downloads/ffmpeg-${FFMPEG_VERSION}.tar.xz"
  echo "  [gpg] FFmpeg 源码签名验证通过"
else
  echo "  [warn] 无 gpg，跳过签名校验（SHA-256 已校验）"
fi

unpack "$work/downloads/ffmpeg-${FFMPEG_VERSION}.tar.xz" "$work/src/ffmpeg"
unpack "$work/downloads/dav1d-${DAV1D_VERSION}.tar.xz" "$work/src/dav1d"
unpack "$work/downloads/zlib-${ZLIB_VERSION}.tar.gz"   "$work/src/zlib"
unpack "$work/downloads/bzip2-${BZIP2_VERSION}.tar.gz" "$work/src/bzip2"

# ── 1b. HSE 补丁：scale_d3d11 / scale_d3d12 裁剪参数 ────────────────────────
# scale_d3d11（hse4/hse5，D3D11VA 回退链）：上游 9.1 输出池用 Texture2D 数组
# （ArraySize=10），而 D3D11 对 NV12/P010 数组 + RENDER_TARGET 一律返回
# E_INVALIDARG（Intel/NVIDIA 均失败），且它没有裁剪参数。补丁改为单 slice 纹理
# 并支持 crop_x/crop_y/crop_w/crop_h 源矩形裁剪（同时是 LGPL 要求的修改说明）。
# scale_d3d12（hse6 引入、hse7 修正，D3D12VA 默认链）：上游 9.1 只有缩放、无裁剪参数；补丁在
# VPP Transform 中用 SourceRectangle 裁剪 ROI，并修正宽高比字段为方形像素，
# 使 GPU 侧完成 1:1 ROI 裁剪后只回读 ROI 小帧（D3D12 输出池无需 D3D11 的
# 数组 workaround，也不存在 Intel FourCC 输入视图问题）。
say "应用 HSE FFmpeg 补丁"
for ffmpeg_patch in "$root"/scripts/patches/ffmpeg-scale-d3d11-hse.patch                    "$root"/scripts/patches/ffmpeg-scale-d3d12-hse.patch; do
  [ -f "$ffmpeg_patch" ] || continue
  if patch -p1 -d "$work/src/ffmpeg" --dry-run -R -sf < "$ffmpeg_patch" >/dev/null 2>&1; then
    echo "  [ok ] 补丁已应用: $(basename "$ffmpeg_patch")"
  else
    patch -p1 -d "$work/src/ffmpeg" < "$ffmpeg_patch"
  fi
done

# ── 2. 工具链 ───────────────────────────────────────────────────────────────
say "准备交叉工具链"
fetch "https://github.com/mstorsjo/llvm-mingw/releases/download/${LLVM_MINGW_VERSION}/llvm-mingw-${LLVM_MINGW_VERSION}-ucrt-ubuntu-22.04-x86_64.tar.xz" \
      "llvm-mingw.tar.xz" "$LLVM_MINGW_SHA256"
unpack "$work/downloads/llvm-mingw.tar.xz" "$work/tools/llvm-mingw"
export PATH="$work/tools/llvm-mingw/bin:$work/tools/bin:$PATH"

fetch "$MESON_URL" "meson.tar.gz" "$MESON_SHA256"
unpack "$work/downloads/meson.tar.gz" "$work/tools/meson"

# ninja / nasm 用系统包（apt: ninja-build / nasm）。
# 二者缺失都会静默劣化：无 ninja 则 meson 失败，无 nasm 则汇编退化为纯 C（慢数倍）。
for t in ninja nasm pkg-config; do
  command -v "$t" >/dev/null 2>&1 || { echo "缺少构建工具 $t（apt-get install ninja-build nasm pkg-config）" >&2; exit 1; }
done

cross_prefix=x86_64-w64-mingw32-
cc="${cross_prefix}clang"
command -v "$cc" >/dev/null 2>&1 || { echo "工具链未就位: $cc" >&2; exit 1; }

# meson 用 llvm-mingw 自带的 llvm-ar（比 binutils 兼容 wrapper 更稳），缺失时回落。
# ar 与 strip 必须分别探测：llvm-mingw 有 <triple>-llvm-ar 但**没有**
# <triple>-llvm-strip（只有不带前缀的 llvm-strip）；捆绑探测会让 strip_bin
# 指向不存在的命令，编译全部完成后才在收尾 strip 处 127 失败（第二轮 CI 实测）。
if command -v "${cross_prefix}llvm-ar" >/dev/null 2>&1; then
  ar_bin="${cross_prefix}llvm-ar"
else
  ar_bin="${cross_prefix}ar"
fi
if command -v "${cross_prefix}llvm-strip" >/dev/null 2>&1; then
  strip_bin="${cross_prefix}llvm-strip"
elif command -v llvm-strip >/dev/null 2>&1; then
  strip_bin=llvm-strip
else
  strip_bin="${cross_prefix}strip"
fi

# ── 3a. zlib（静态库）───────────────────────────────────────────────────────
# zlib 的 configure 认 CHOST 做交叉；--static 只产 libz.a，不产 DLL。
say "构建 zlib ${ZLIB_VERSION}（静态）"
zlib_prefix="$work/zlib-prefix"
if [ ! -f "$zlib_prefix/lib/libz.a" ]; then
  ( cd "$work/src/zlib" \
    && CHOST=x86_64-w64-mingw32 CC="$cc" AR="$ar_bin" RANLIB="${cross_prefix}ranlib" \
       CFLAGS="-O3" ./configure --static --prefix="$zlib_prefix" \
    && make -j"$jobs" libz.a \
    && make install ) || { tail -30 "$work/src/zlib/configure.log" 2>/dev/null; exit 1; }
fi

# ── 3b. bzip2（静态库）──────────────────────────────────────────────────────
# bzip2 无 configure，直接给 Makefile 传交叉变量；只建 libbz2.a，不建命令行工具。
# 上游不产 pkg-config 文件，这里手写一份保持三库布局一致；但 FFmpeg 9.1 的
# bzlib 探测不走 pkg-config（见下方 configure_args 前的说明），真正生效的是
# --extra-cflags/-L 显式路径。
say "构建 bzip2 ${BZIP2_VERSION}（静态）"
bz2_prefix="$work/bzip2-prefix"
if [ ! -f "$bz2_prefix/lib/libbz2.a" ]; then
  make -C "$work/src/bzip2" -j"$jobs" libbz2.a \
    CC="$cc" AR="$ar_bin" RANLIB="${cross_prefix}ranlib" CFLAGS="-O3 -Wall -Winline"
  mkdir -p "$bz2_prefix/lib/pkgconfig" "$bz2_prefix/include"
  cp "$work/src/bzip2/libbz2.a" "$bz2_prefix/lib/"
  cp "$work/src/bzip2/bzlib.h"  "$bz2_prefix/include/"
  cat > "$bz2_prefix/lib/pkgconfig/bzip2.pc" <<PC
prefix=$bz2_prefix
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: bzip2
Description: bzip2 compression library
Version: ${BZIP2_VERSION}
Libs: -L\${libdir} -lbz2
Cflags: -I\${includedir}
PC
fi

# ── 3c. dav1d（静态库）──────────────────────────────────────────────────────
say "构建 dav1d ${DAV1D_VERSION}（静态）"
dav1d_prefix="$work/dav1d-prefix"
if [ ! -f "$dav1d_prefix/lib/libdav1d.a" ]; then
  cat > "$work/dav1d.cross" <<CROSS
[binaries]
c = '${cc}'
ar = '${ar_bin}'
strip = '${strip_bin}'
windres = '${cross_prefix}windres'
nasm = 'nasm'
pkg-config = 'pkg-config'
[host_machine]
system = 'windows'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
CROSS
  python3 "$work/tools/meson/meson.py" setup "$work/build-dav1d" "$work/src/dav1d" \
    --cross-file "$work/dav1d.cross" --prefix "$dav1d_prefix" --libdir lib \
    --buildtype release --default-library static \
    -Denable_tools=false -Denable_tests=false -Denable_examples=false
  python3 "$work/tools/meson/meson.py" install -C "$work/build-dav1d"
fi
# PKG_CONFIG_LIBDIR 覆盖默认搜索路径（避免误用宿主 Ubuntu 的 .pc）；
# 三个自建库的 .pc 全部列入。zlib/libdav1d 走 check_pkg_config 主路径靠它们；
# bzlib 例外（不走 pkg-config），靠 configure_args 的显式 -I/-L。
export PKG_CONFIG_LIBDIR="$dav1d_prefix/lib/pkgconfig:$zlib_prefix/lib/pkgconfig:$bz2_prefix/lib/pkgconfig"
export PKG_CONFIG_PATH="$PKG_CONFIG_LIBDIR"
# 交叉编译时 pkg-config 默认拒绝非宿主前缀，必须显式放行
export PKG_CONFIG_SYSROOT_DIR=""
# 注意：FFmpeg 9.1 的 bzlib 探测不走 pkg-config（configure:
# `enabled bzlib && check_lib bzlib bzlib.h BZ2_bzlibVersion -lbz2`），
# 只认编译器/链接器默认搜索路径；zlib 有 check_pkg_config 主路径所以 .pc 够用。
# 因此 bzip2-prefix 必须显式进 --extra-cflags/-L（下方 configure_args），
# 否则 CI 交叉编译报 "bzlib requested but not found"（首轮 CI 实测踩坑）。

# ── 4. FFmpeg 组件白名单 ────────────────────────────────────────────────────
# 容器：mp4/mov/m4v、mkv/webm、avi、ts/mts/m2ts、flv、wmv/asf、mpg、rm/rmvb
demuxers=(mov matroska avi asf mpegts mpegps flv rm)
# 视频解码：H.264/HEVC/AV1(dav1d)/VP8/VP9/MPEG-1,2,4/WMV/VC-1/MJPEG/ProRes/DV/DNxHD/RealVideo
decoders=(libdav1d h264 hevc vp8 vp9 mpeg1video mpeg2video mpeg4 h263 flv
          vc1 wmv1 wmv2 wmv3 msmpeg4v3 theora mjpeg prores dvvideo dnxhd rv40 svq3 rawvideo)
# 文字字幕解码（图形字幕 PGS/DVD 不转 SRT，故不启用）
decoders+=(subrip ass movtext webvtt text realtext)
# D3D12VA（默认）+ D3D11VA（回退）硬件解码（Windows 自带 d3d12/d3d11/dxgi，
# 不增第三方依赖）：仅覆盖白名单内实际可硬解的编码；其余编码由 HSE 在运行时
# 直接走 CPU。d3d11va2 是同一解码器的更新接口变体，一并启用避免新版驱动/
# 编码组合缺省回退；d3d12va 无 2 变体。
hwaccels=(h264_d3d12va hevc_d3d12va mpeg2_d3d12va vc1_d3d12va wmv3_d3d12va vp9_d3d12va
          h264_d3d11va h264_d3d11va2
          hevc_d3d11va hevc_d3d11va2
          mpeg2_d3d11va mpeg2_d3d11va2
          vc1_d3d11va vc1_d3d11va2
          wmv3_d3d11va wmv3_d3d11va2
          vp9_d3d11va vp9_d3d11va2)
parsers=(h264 hevc av1 vp8 vp9 mpegvideo mpeg4video mjpeg dnxhd h263 vc1)
# 只有两种输出：rawvideo 管道抽帧、SRT/WebVTT 软字幕导出。
# PNG 落盘由 Rust image crate 完成（decode.rs / native.rs），不走 ffmpeg，
# 故不需要 png 编码器与 image2 muxer——白名单越窄，体积与攻击面越小。
# srt 与 subrip 是两个独立注册的编码器（输出逐字节一致，本机已实测）：
# probe.rs 的 export_soft_sub 用 `-c:s srt`，只启用 subrip 会 Unknown encoder 'srt'
# （第四轮 CI 冒烟实测）。两个都启用，体积增量可忽略。
# webvtt 编码器配合 webvtt muxer（输入侧已解 webvtt 字幕，输出侧保持对称）。
encoders=(rawvideo subrip srt webvtt)
muxers=(rawvideo srt webvtt)
bsfs=(h264_mp4toannexb hevc_mp4toannexb extract_extradata vp9_superframe_split)
# ffmpeg 程序在 configure 里有 ffmpeg_select，强制拉入下列滤镜之外的
# alphamerge（不给也能编，但显式列出便于审计）。
# 注意：buffer / abuffer / buffersink **不是可配置组件**——它们无条件注册
# （libavfilter/Makefile 的 OBJS + configure print_enabled_components 硬编码），
# 写进 --enable-filter 会被 filter 掉并触发 "did not match anything" 告警。
filters=(fps crop scale format null aformat anull atrim trim
         hflip vflip rotate transpose alphamerge
         hwdownload scale_d3d11 scale_d3d12 setparams)
protocols=(file pipe)

join() { local IFS=,; echo "$*"; }

# 注意：bash 数组字面量里 '#' 不是注释而是普通元素，会被当成 configure 参数传入
# 并触发 die_unknown。所有说明必须写在数组之外。
#
# zlib/bzlib 属 EXTERNAL_AUTODETECT_LIBRARY_LIST，--disable-autodetect 会
# disable_weak 它们；必须显式 --enable-zlib/--enable-bzlib（request）才保留。
configure_args=(
  --enable-cross-compile --arch=x86_64 --target-os=mingw32
  --cross-prefix="$cross_prefix" --cc="$cc"
  --pkg-config=pkg-config --pkg-config-flags=--static
  --extra-cflags="-I$bz2_prefix/include"
  --extra-ldflags="-L$bz2_prefix/lib -static"
  --disable-everything --disable-autodetect --disable-network --disable-doc
  --disable-debug --disable-ffplay --disable-avdevice --disable-shared --enable-static
  --disable-gpl --disable-nonfree
  --enable-swscale --enable-avfilter --enable-libdav1d
  --enable-zlib --enable-bzlib
  --enable-d3d11va --enable-d3d12va
  --enable-w32threads
  --enable-hwaccel="$(join "${hwaccels[@]}")"
  --enable-protocol="$(join "${protocols[@]}")"
  --enable-demuxer="$(join "${demuxers[@]}")"
  --enable-decoder="$(join "${decoders[@]}")"
  --enable-parser="$(join "${parsers[@]}")"
  --enable-encoder="$(join "${encoders[@]}")"
  --enable-muxer="$(join "${muxers[@]}")"
  --enable-bsf="$(join "${bsfs[@]}")"
  --enable-filter="$(join "${filters[@]}")"
  --prefix="$work/prefix"
)

say "配置 FFmpeg ${FFMPEG_VERSION}"
mkdir -p "$work/build-ffmpeg"
( cd "$work/build-ffmpeg" && "$work/src/ffmpeg/configure" "${configure_args[@]}" ) \
  || { tail -40 "$work/build-ffmpeg/ffbuild/config.log"; exit 1; }

say "编译（-j$jobs）"
make -C "$work/build-ffmpeg" -j"$jobs" ffmpeg.exe ffprobe.exe
"$strip_bin" "$work/build-ffmpeg/ffmpeg.exe" "$work/build-ffmpeg/ffprobe.exe"

# 可复现性：把链接器写进 PE 的墙上时钟归零。
# 实测（两次独立 CI 构建逐字节 diff）：产物只差 4 个字节、2 处区间——
# COFF 头 TimeDateStamp 与 debug directory 的 TimeDateStamp。归零后两次
# 构建的 exe SHA256 完全相同。不做这一步，ffmpeg.yml 的「已回填清单必须
# 与本次产物逐字节一致」门禁必然误判为"构建不可复现"。
# 必须在 strip 之后、拷入 $out 之前做：strip 会重写 debug directory。
say "归一化 PE 时间戳（可复现构建）"
python3 "$root/scripts/normalize-pe.py" \
  "$work/build-ffmpeg/ffmpeg.exe" "$work/build-ffmpeg/ffprobe.exe"

cp "$work/build-ffmpeg/ffmpeg.exe" "$work/build-ffmpeg/ffprobe.exe" "$out/"

# ── 5. Linux 侧自检 ────────────────────────────────────────────────────────
# 交叉产物是 Windows PE，Linux 上无法执行，所以这里做静态检查；
# 功能冒烟在 ffmpeg.yml 的 Windows job 里跑（见 scripts/smoke-ffmpeg.ps1）。
say "PE 静态自检"

# 5.1 configure 结果核对：configure 对拼错的组件名只警告不报错，
#     必须回查生成的 ffbuild/config.mak，确认每个白名单项真的被启用。
cfg="$work/build-ffmpeg/ffbuild/config.mak"
[ -f "$cfg" ] || { echo "缺少 $cfg" >&2; exit 1; }
want_enabled() { # CONFIG_XXX=yes 必须存在
  grep -qx "CONFIG_$1=yes" "$cfg" || { echo "组件未启用: $1（configure 只警告不报错）" >&2; exit 1; }
}
for d in "${decoders[@]}"; do want_enabled "$(echo "${d}_decoder" | tr '[:lower:]' '[:upper:]')"; done
for e in "${encoders[@]}"; do want_enabled "$(echo "${e}_encoder" | tr '[:lower:]' '[:upper:]')"; done
for m in "${muxers[@]}";   do want_enabled "$(echo "${m}_muxer"   | tr '[:lower:]' '[:upper:]')"; done
for d in "${demuxers[@]}"; do want_enabled "$(echo "${d}_demuxer" | tr '[:lower:]' '[:upper:]')"; done
for f in "${filters[@]}";  do want_enabled "$(echo "${f}_filter"  | tr '[:lower:]' '[:upper:]')"; done
for p in "${parsers[@]}";  do want_enabled "$(echo "${p}_parser"  | tr '[:lower:]' '[:upper:]')"; done
for b in "${bsfs[@]}";     do want_enabled "$(echo "${b}_bsf"     | tr '[:lower:]' '[:upper:]')"; done
for p in "${protocols[@]}"; do want_enabled "$(echo "${p}_protocol" | tr '[:lower:]' '[:upper:]')"; done
want_enabled D3D11VA
want_enabled D3D12VA
for h in "${hwaccels[@]}"; do want_enabled "$(echo "${h}_hwaccel" | tr '[:lower:]' '[:upper:]')"; done
echo "  [ok ] 白名单组件全部启用"

# 5.1b 组件名核对：直接回查 configure 的「Unknown option / 未知组件」告警。
#      白名单里若有一个名字拼错，configure 只打印警告并继续，
#      上面的 CONFIG_ 检查会因该项根本不存在而失败——这里给出更直白的定位。
if [ -f "$work/build-ffmpeg/ffbuild/config.log" ]; then
  if grep -nE 'Unknown (decoder|encoder|muxer|demuxer|filter|parser|bsf|protocol|hwaccel)|WARNING:.*(not found|disabled)' \
       "$work/build-ffmpeg/ffbuild/config.log" | head -20; then
    echo "  [note] 上方为 configure 告警，请确认不涉及白名单组件"
  fi
fi

# 5.2 许可自检：不得出现 GPL / version3 / nonfree（LGPL 分发红线）
if grep -qE '^CONFIG_(GPL|VERSION3|NONFREE)=yes' "$cfg"; then
  echo "产物包含 GPL/nonfree 配置，违反 LGPL 分发要求" >&2; exit 1
fi
grep -qx 'CONFIG_LIBDAV1D=yes' "$cfg" || { echo "libdav1d 未启用（AV1 将无法软解）" >&2; exit 1; }
# 压缩库必须真的链进去，否则压缩 moov 的 MP4 / 压缩轨 MKV 会直接读不了
grep -qx 'CONFIG_ZLIB=yes'  "$cfg" || { echo "zlib 未启用（压缩 moov 的 MP4 不可读）" >&2; exit 1; }
grep -qx 'CONFIG_BZLIB=yes' "$cfg" || { echo "bzlib 未启用（bzlib 压缩轨 MKV 不可读）" >&2; exit 1; }
echo "  [ok ] 许可配置为纯 LGPL，压缩库就位"

# 5.3 PE 头与架构：必须是 x86-64 Windows 可执行文件
for f in ffmpeg.exe ffprobe.exe; do
  python3 - "$out/$f" <<'PY'
import struct, sys
p = sys.argv[1]
with open(p, "rb") as fh:
    data = fh.read(1024)
if data[:2] != b"MZ":
    sys.exit(f"{p}: 不是 PE 文件（缺少 MZ 头）")
off = struct.unpack_from("<I", data, 0x3C)[0]
if data[off:off+4] != b"PE\0\0":
    sys.exit(f"{p}: PE 签名缺失")
machine = struct.unpack_from("<H", data, off+4)[0]
if machine != 0x8664:
    sys.exit(f"{p}: 架构不是 x86-64（machine=0x{machine:04x}）")
print(f"  [ok ] {p.rsplit('/',1)[-1]} PE32+ x86-64")
PY
done

# 5.4 无第三方 DLL 依赖：只允许 Windows 系统库。
#     若 configure 意外启用了外部库（zlib/iconv/bzlib…），这里会立刻暴露。
objdump_bin=""
for cand in "${cross_prefix}objdump" "${cross_prefix}llvm-objdump" llvm-objdump objdump; do
  command -v "$cand" >/dev/null 2>&1 && { objdump_bin="$cand"; break; }
done
if [ -n "$objdump_bin" ]; then
  # 全部为 Windows 自带系统库（含 UCRT 的 api-ms-win-* 转发 DLL）。
  # 出现 zlib1.dll / libdav1d.dll / iconv.dll 之类即说明静态链接失败。
  allowed='^(kernel32|user32|gdi32|advapi32|shell32|ole32|oleaut32|rpcrt4|uuid|msvcrt|ucrtbase|api-ms-win-[a-z0-9-]+|ext-ms-win-[a-z0-9-]+|bcrypt|bcryptprimitives|ncrypt|ws2_32|secur32|crypt32|shlwapi|version|winmm|psapi|dbghelp|ntdll|userenv|iphlpapi|dnsapi|setupapi|cfgmgr32|d3d11|dxgi|d3d12|d2d1|dwrite|usp10|msimg32|normaliz|avrt|strmiids|avicap32|msvfw32|vfw32)\.dll$'
  for f in ffmpeg.exe ffprobe.exe; do
    imports="$("$objdump_bin" -p "$out/$f" | grep -oE 'DLL Name: [^ ]+' | sed 's/DLL Name: //' | tr '[:upper:]' '[:lower:]' | sort -u)"
    echo "  $f 导入: $(echo "$imports" | tr '\n' ' ')"
    while IFS= read -r dll; do
      [ -z "$dll" ] && continue
      echo "$dll" | grep -qE "$allowed" || { echo "非系统 DLL 依赖: $f → $dll（产物不满足零依赖要求）" >&2; exit 1; }
    done <<< "$imports"
  done
  echo "  [ok ] 仅依赖 Windows 系统 DLL"
else
  echo "  [warn] 无 objdump，跳过导入表检查"
fi

# ── 6. 许可与构建信息随产物走 ───────────────────────────────────────────────
mkdir -p "$out/licenses"
cp "$work/src/ffmpeg/COPYING.LGPLv2.1" "$out/licenses/FFmpeg-COPYING.LGPLv2.1"
cp "$work/src/ffmpeg/LICENSE.md"       "$out/licenses/FFmpeg-LICENSE.md"
cp "$work/src/dav1d/COPYING"           "$out/licenses/dav1d-COPYING"
cp "$work/src/zlib/LICENSE"            "$out/licenses/zlib-LICENSE"
cp "$work/src/bzip2/LICENSE"           "$out/licenses/bzip2-LICENSE"
{
  echo "FFmpeg ${FFMPEG_VERSION} (LGPL-2.1-or-later), HSE 精简构建"
  echo "dav1d ${DAV1D_VERSION} (BSD-2-Clause), 静态链接"
  echo "zlib ${ZLIB_VERSION} (zlib License), 静态链接"
  echo "bzip2 ${BZIP2_VERSION} (BSD-like), 静态链接"
  echo "Source: https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz sha256 ${FFMPEG_SHA256}"
  echo "        https://downloads.videolan.org/pub/videolan/dav1d/${DAV1D_VERSION}/dav1d-${DAV1D_VERSION}.tar.xz sha256 ${DAV1D_SHA256}"
  echo "        https://zlib.net/fossils/zlib-${ZLIB_VERSION}.tar.gz sha256 ${ZLIB_SHA256}"
  echo "        https://sourceware.org/pub/bzip2/bzip2-${BZIP2_VERSION}.tar.gz sha256 ${BZIP2_SHA256}"
  echo "Recipe: scripts/build-ffmpeg.sh (Catfish-Y/VSE-Rust)"
  echo "Patch: scripts/patches/ffmpeg-scale-d3d11-hse.patch (scale_d3d11: single-slice pool for NV12/P010 + crop_x/crop_y/crop_w/crop_h)"
  echo "Patch: scripts/patches/ffmpeg-scale-d3d12-hse.patch (scale_d3d12: SourceRectangle ROI crop + square pixel aspect)"
  # Configure 行里的绝对路径（$work = 仓库内 build/ffmpeg-cross）随构建环境变化：
  # CI 是 /home/runner/work/...，本机是各自的工作区路径。写进产物会让
  # BUILD-INFO.txt 的 SHA256 因环境而异，破坏"同配方逐字节可复现"。
  # 统一替换为占位符 <BUILD>，保留配方语义又与环境解耦。
  echo "Configure: ${configure_args[*]//$work/<BUILD>}"
} > "$out/BUILD-INFO.txt"

# ── 7. 产出校验清单（供 scripts/ffmpeg-asset.psd1 回填）─────────────────────
say "SHA256 清单"
# 显式列出待校验文件而非 find -exec / xargs：后两者在环境变量较大的环境
# （如 Git Bash）会报 "environment is too large for exec"。
# 用 shell 循环 + 重定向喂给单个 sha256sum 进程，无 exec 规模问题。
(
  cd "$out"
  for f in ffmpeg.exe ffprobe.exe BUILD-INFO.txt licenses/*; do
    [ -f "$f" ] && printf '%s\n' "$f"
  done | LC_ALL=C sort | while IFS= read -r f; do sha256sum "$f"; done
) | tee "$out/SHA256SUMS.txt"

total=$(( $(stat -c%s "$out/ffmpeg.exe") + $(stat -c%s "$out/ffprobe.exe") ))
say "完成"
ls -l "$out/ffmpeg.exe" "$out/ffprobe.exe"
awk -v t="$total" 'BEGIN { printf "两个 exe 合计 %.2f MB\n", t/1048576 }'
# 体积红线：白名单失效（例如误开 everything）会立刻在这里暴露
if [ "$total" -gt $((60 * 1048576)) ]; then
  echo "产物体积超过 60MB 上限，白名单可能失效" >&2; exit 1
fi
echo "回填 scripts/ffmpeg-asset.psd1 时请使用上方 SHA256 与字节数。"
