#!/usr/bin/env python3
"""回填 scripts/ffmpeg-asset.psd1 的 Files 条目（Size/SHA256）。

用法: backfill-ffmpeg.py <ffmpeg 产物归档 zip>
仅改写清单中已列出的条目，保留对齐/注释与 UTF-8 BOM。
"""
import hashlib
import re
import sys
import zipfile


def main():
    if len(sys.argv) != 2:
        print('用法: backfill-ffmpeg.py <archive.zip>', file=sys.stderr)
        return 2
    archive = sys.argv[1]
    path = 'scripts/ffmpeg-asset.psd1'
    src = open(path, encoding='utf-8-sig').read()
    names = re.findall(r"Name\s*=\s*'([^']+)'", src)
    assert names, 'psd1 中未找到 Files 条目'
    with zipfile.ZipFile(archive) as z:
        infos = {i.filename: z.read(i.filename) for i in z.infolist() if not i.is_dir()}
    changed = False
    for name in names:
        assert name in infos, f'归档缺少文件: {name}'
        data = infos[name]
        size = len(data)
        sha = hashlib.sha256(data).hexdigest()
        # 只替换该条目行内的 Size/Sha256，保留对齐与其余内容
        pat = re.compile(
            r"(@\{\s*Name\s*=\s*'" + re.escape(name) + r"';\s*Size\s*=\s*)\d+(;\s*Sha256\s*=\s*')[^']*(')")
        new, n = pat.subn(lambda m: f"{m.group(1)}{size}{m.group(2)}{sha}{m.group(3)}", src)
        assert n == 1, f'条目匹配异常: {name} (n={n})'
        if new != src:
            changed = True
        src = new
    # 必须写回 UTF-8 **带 BOM**：psd1 含中文注释，Windows PowerShell 5.1 的
    # Import-PowerShellDataFile 在无 BOM 时按系统 ANSI 解码，中文乱码直接
    # 导致"无法分析为 PowerShell 数据文件"。
    open(path, 'w', encoding='utf-8-sig', newline='\n').write(src)
    print('回填完成' if changed else '清单已是最新，无需改动')
    return 0


if __name__ == '__main__':
    sys.exit(main())
