#!/usr/bin/env python3
"""回填 scripts/models.psd1 与 scripts/runtime.psd1 的镜像归档校验值。

由 deps.yml 的 backfill job 调用（在已下载 deps-mirror-archives 的 dist/ 下运行）。
模型 12 个文件必须与既有清单逐字节一致，否则视为上游换版并终止。
"""
import hashlib
import os
import re
import sys
import zipfile


def zip_info(path):
    n = os.path.getsize(path)
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for chunk in iter(lambda: f.read(1 << 20), b''):
            h.update(chunk)
    files = {}
    with zipfile.ZipFile(path) as z:
        for info in z.infolist():
            if info.is_dir():
                continue
            data = z.read(info.filename)
            files[info.filename] = (len(data), hashlib.sha256(data).hexdigest())
    return n, h.hexdigest(), files


def main():
    models_path = 'scripts/models.psd1'
    runtime_path = 'scripts/runtime.psd1'
    models_orig = open(models_path, encoding='utf-8-sig').read()
    runtime_orig = open(runtime_path, encoding='utf-8-sig').read()

    # ---- models ----
    m_zip = re.search(r"ModelsArchive\s*=\s*'([^']+)'", models_orig).group(1)
    m_size, m_sha, m_files = zip_info(os.path.join('dist', m_zip))
    entries = re.findall(
        r"Repo\s*=\s*'([^']+)';\s*File\s*=\s*'([^']+)';\s*"
        r"Size\s*=\s*(\d+);\s*Sha256\s*=\s*'([0-9a-fA-F]+)'", models_orig)
    assert len(entries) == 12, f'models.psd1 条目数异常: {len(entries)}'
    for repo, name, size, sha in entries:
        key = f'{repo}/{name}'
        assert key in m_files, f'归档缺少模型文件: {key}'
        sz, h = m_files[key]
        assert sz == int(size) and h == sha.lower(), f'模型与清单不一致（上游可能换版）: {key}'
    new_models = re.sub(r"(ModelsArchiveSize\s*=\s*)\d+", lambda m: m.group(1) + str(m_size), models_orig)
    new_models = re.sub(r"(ModelsArchiveSha256\s*=\s*')[^']*(')", lambda m: m.group(1) + m_sha + m.group(2), new_models)

    # ---- runtime ----
    def update_component(src, block):
        pat = re.compile(r"(\b" + re.escape(block) + r"\s*=\s*@\{)(.*?)(\n\s*\})", re.S)
        bm = pat.search(src)
        assert bm, f'未找到 {block} 块'
        body = bm.group(2)
        zip_name = re.search(r"Zip\s*=\s*'([^']+)'", body).group(1)
        n, sha, files = zip_info(os.path.join('dist', zip_name))
        names = re.findall(r"Name\s*=\s*'([^']+)';", body)
        assert names, f'{block} 未找到 Files 条目'
        nb = re.sub(r"(ZipSize\s*=\s*)\d+", lambda m: m.group(1) + str(n), body)
        nb = re.sub(r"(ZipSha256\s*=\s*')[^']*(')", lambda m: m.group(1) + sha + m.group(2), nb)
        for name in names:
            assert name in files, f'{block} 归档缺少文件: {name}'
            sz, h = files[name]
            p = re.compile(r"(@\{\s*Name\s*=\s*'" + re.escape(name) + r"';\s*Size\s*=\s*)\d+(;\s*Sha256\s*=\s*')[^']*(')")
            nb, cnt = p.subn(lambda m: m.group(1) + str(sz) + m.group(2) + h + m.group(3), nb)
            assert cnt == 1, f'{block} 条目匹配异常: {name} (n={cnt})'
        return src[:bm.start(2)] + nb + src[bm.end(2):]

    new_runtime = update_component(runtime_orig, 'Ort')
    new_runtime = update_component(new_runtime, 'DirectMl')

    changed = False
    # 必须写回 UTF-8 **带 BOM**：psd1 含中文注释，Windows PowerShell 5.1 无 BOM
    # 会按系统 ANSI 解码导致解析失败（与 ffmpeg 清单同一坑）。
    if new_models != models_orig:
        open(models_path, 'w', encoding='utf-8-sig', newline='\n').write(new_models)
        changed = True
    if new_runtime != runtime_orig:
        open(runtime_path, 'w', encoding='utf-8-sig', newline='\n').write(new_runtime)
        changed = True
    print('回填完成' if changed else '清单已是最新，无需改动')
    return 0


if __name__ == '__main__':
    sys.exit(main())
