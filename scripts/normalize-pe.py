#!/usr/bin/env python3
"""把 Windows PE 可执行文件里的链接器时间戳归零，使同配方构建逐字节可复现。

为什么需要这一步（2026-12-15 实测取证）：
  同一份配方、同一套工具链、同一台 runner 型号，两次独立交叉编译产出的
  ffmpeg.exe / ffprobe.exe 字节数完全相同，但 SHA256 不同。逐字节 diff 显示
  **只有 4 个字节、2 处区间**不一样：

    · 0x00000080           COFF 文件头 TimeDateStamp
    · debug directory[0]   CODEVIEW 条目的 TimeDateStamp（同值）

  两次取值分别对应各自的链接时刻（相差 257 秒）。把这 2 处归零后，
  两次构建的 exe **SHA256 完全相同**（已用真实 CI 产物验证）。
  也就是说构建本身完全可复现，唯一的变量就是链接器写进 PE 的墙上时钟。

  这不是洁癖：ffmpeg.yml 的 smoke job 有一道硬门禁——「已回填清单必须与
  本次构建产物逐字节一致，否则判定构建不可复现/配方漂移并失败」。
  时间戳不固定时这道门禁必然误判，并发 run 会各自重复发布同一 tag。

为什么用后处理而不是链接器 flag：
  lld COFF 支持 /Brepro（用输出哈希当时间戳）、/timestamp:N 与 SOURCE_DATE_EPOCH，
  MinGW 前端也有 -Xlink= 透传。但那条链路要穿过 FFmpeg configure 的
  ldflags 过滤、clang 前端与 lld 三层，任一环不生效都要再烧一轮 CI 才能发现。
  后处理只依赖 PE 格式本身，且已用真实产物证明有效——零不确定性。
  归零而非写固定值：0 是「无时间戳」的标准表示，语义比伪造某个时刻更诚实。

安全性：
  · 只改时间戳字段，不动代码、重定位、导入表与资源；
  · lld 产出的 CheckSum 为 0（非驱动文件无需校验和），不存在连带失效；
  · 有 Authenticode 签名（security 目录非空）时**拒绝处理**——改字节会使签名失效；
  · 幂等：已归零的文件再跑一次不产生任何变化。

用法：scripts/normalize-pe.py FILE [FILE ...]
"""

import struct
import sys

# IMAGE_DIRECTORY_ENTRY_DEBUG / _SECURITY
DIR_DEBUG = 6
DIR_SECURITY = 4
DEBUG_ENTRY_SIZE = 28


def normalize(path: str) -> int:
    """就地把 PE 时间戳归零，返回改动的字段数。"""
    with open(path, "rb") as fh:
        data = bytearray(fh.read())

    if data[:2] != b"MZ":
        raise SystemExit(f"{path}: 不是 PE 文件（缺少 MZ 头）")
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe : pe + 4] != b"PE\0\0":
        raise SystemExit(f"{path}: PE 签名缺失")

    machine = struct.unpack_from("<H", data, pe + 4)[0]
    if machine != 0x8664:
        raise SystemExit(f"{path}: 架构不是 x86-64（machine=0x{machine:04x}）")

    nsec = struct.unpack_from("<H", data, pe + 6)[0]
    optsz = struct.unpack_from("<H", data, pe + 20)[0]
    opt = pe + 24
    magic = struct.unpack_from("<H", data, opt)[0]
    if magic != 0x20B:
        raise SystemExit(f"{path}: 不是 PE32+（magic=0x{magic:04x}）")

    # PE32+ 可选头：NumberOfRvaAndSizes @ +108，DataDirectory @ +112
    ndir = struct.unpack_from("<I", data, opt + 108)[0]
    dd = opt + 112

    if ndir > DIR_SECURITY:
        sec_rva, sec_sz = struct.unpack_from("<II", data, dd + DIR_SECURITY * 8)
        if sec_rva and sec_sz:
            raise SystemExit(f"{path}: 含 Authenticode 签名，改字节会使签名失效，拒绝处理")

    # RVA → 文件偏移（节表紧随可选头）
    sections = []
    sh = opt + optsz
    for i in range(nsec):
        o = sh + i * 40
        va = struct.unpack_from("<I", data, o + 12)[0]
        rawsz = struct.unpack_from("<I", data, o + 16)[0]
        praw = struct.unpack_from("<I", data, o + 20)[0]
        sections.append((va, rawsz, praw))

    def rva2off(rva: int):
        for va, rawsz, praw in sections:
            if va <= rva < va + max(rawsz, 1):
                return praw + (rva - va)
        return None

    changed = 0

    # 1) COFF 文件头 TimeDateStamp
    if struct.unpack_from("<I", data, pe + 8)[0] != 0:
        struct.pack_into("<I", data, pe + 8, 0)
        changed += 1

    # 2) debug directory 各条目的 TimeDateStamp
    #    strip 后通常只剩一条 CODEVIEW(type=2)，但按目录声明的条数全遍历，
    #    不假设条数——将来工具链多写一条也不会漏。
    if ndir > DIR_DEBUG:
        drva, dsz = struct.unpack_from("<II", data, dd + DIR_DEBUG * 8)
        if drva and dsz:
            base = rva2off(drva)
            if base is None:
                raise SystemExit(f"{path}: debug 目录 RVA 0x{drva:x} 不在任何节内")
            if dsz % DEBUG_ENTRY_SIZE:
                raise SystemExit(f"{path}: debug 目录大小 {dsz} 不是 {DEBUG_ENTRY_SIZE} 的整数倍")
            for k in range(dsz // DEBUG_ENTRY_SIZE):
                o = base + k * DEBUG_ENTRY_SIZE
                if struct.unpack_from("<I", data, o + 4)[0] != 0:
                    struct.pack_into("<I", data, o + 4, 0)
                    changed += 1

    if changed:
        with open(path, "wb") as fh:
            fh.write(data)
    return changed


def main(argv) -> int:
    if len(argv) < 2:
        print(__doc__)
        return 2
    for path in argv[1:]:
        n = normalize(path)
        name = path.replace("\\", "/").rsplit("/", 1)[-1]
        if n:
            print(f"  [repro] {name}: 归零 {n} 处时间戳字段")
        else:
            print(f"  [repro] {name}: 时间戳已为 0，无需改动")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
