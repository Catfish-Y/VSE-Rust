# CI / Release 操作备忘

> 只记操作逻辑与踩坑约束。具体脚本以 `.github/workflows/` 与 `scripts/` 为准。

## 四条 workflow

| workflow | 触发 | 逻辑 |
|---|---|---|
| `ci.yml` | push/PR main | `check`：manifest 自洽（硬）→ fmt/clippy（软）→ 全 workspace 单测（硬）→ 引导/同步外部依赖镜像 → 下载 ORT 1.22.0 + 三档模型 → 逐档 ONNX 真实推理冒烟（硬）。`package`：一次编译 CLI/server/desktop → NSIS → 便携包 → 29 项资产校验 → 上传 artifact（retention 14 天）。 |
| `release.yml` | tag `v*` / 手动 | **路径 A（主）**：按 tag 指向的 commit 查同 SHA 成功 CI run，复用产物发布，不重编不重测，发布前仍做完整性自检。**路径 B（回退）**：`smoke`（全单测 + 三档冒烟）前置 → `build` → 发布；任一档失败不构建、不发布。 |
| `deps.yml` | 清单/打包脚本 push main / 手动 / CI 引导 | **首次一次性**：从上游下载 PP-OCRv6 / ONNX Runtime / DirectML → 打精简归档 → 回填 `models.psd1` / `runtime.psd1`（`[skip ci]`）→ 发布 `deps-v1`（`make_latest: false`）。之后 CI/Release 只从 `deps-v1` 下载。 |
| `ffmpeg.yml` | 配方变更 / 手动 | 交叉编译 → PE 静态自检（含 D3D11VA hwaccel）→ Windows 功能冒烟（字节数精确匹配 + `-hwaccels` 含 d3d11va；实机硬解尽力检查不构成门禁）→ backfill → 发布独立 tag；tag / URL 由 `scripts/ffmpeg-asset.psd1` 决定。 |

## 外部依赖镜像（deps-v1）

- **只下一次上游**：`fetch-models.ps1` / `fetch-runtime.ps1` 默认从 `https://github.com/Catfish-Y/VSE-Rust/releases/download/deps-v1/` 下载并校验；直连 ModelScope / GitHub Releases / NuGet 只存在于 `scripts/stage-deps.ps1`（`deps.yml` 专属）。
- **首次自动引导**：CI check / package 与 Release 回退路径在下载依赖前调用 `scripts/resolve-deps.ps1`。清单未回填或 `deps-v1` 资产缺失时：push/手动场景触发 `deps.yml` 并等待回填+发布；PR 只读等待主分支。若 push 同时触发了 `deps.yml`，resolve 复用同 commit 在途 run，不重复下载。
- **清单门禁**：`models.psd1` 的 `ModelsArchiveSize/Sha256` 与 `runtime.psd1` 的 `ZipSize/ZipSha256/Files` 由 backfill 自动写入；未回填时 fetch 脚本直接拒绝，不放行未校验二进制。`deps.yml` 打包用固定时间戳 zip，同输入可复现。
- **升级依赖**：改 `scripts/runtime.psd1`（版本 / 上游 URL / 归档名）或 `models.psd1`（模型条目），将对应校验字段清空/归零，再跑 `deps.yml` 回填发布（若换 tag 名需同步三处 `MirrorBaseUrl` 与 fetch/verify 逻辑）。
- **校验值防换版**：backfill 对模型 12 个文件与清单逐字节比对，不符直接失败；运行时文件值来自本次归档，此后 fetch 按清单锁定。

## 发布关键约束

1. **tag 必须打在自身 CI 全绿且产物齐全的 commit 上**：复用按 tag 指向的 commit 找 run，不能指望打 tag 时顺带跑该 commit 的 CI。回填提交（`[skip ci]`）不产生 CI run，若直接在其上打 tag 会回退路径 B（重编、无亮点正文）；此时先在 Actions 手动触发 `ci.yml`（已支持 `workflow_dispatch`），成功后再打 tag 仍走路径 A，或补一个普通提交等其 CI 全绿。
2. **发布正文**：路径 A 的 `Publish Release` 步骤带版本亮点 body；路径 B 的发布步骤只开 `generate_release_notes`。v0.3.1 走路径 B，发布页只有自动 changelog。若亮点缺失，手动补 Release Notes，或下次统一两处 body。
3. **复用前自检**：便携包与安装器同源同字节（同一 job、同一次 cargo 编译、同一 `dist/`）；29 项资产 = 17 基础 + 12 模型，逐项复核字节数。
4. **逐档冒烟**：三档 det 参数与 rec 字典互不相同（tiny 6906 / small 18710 / medium 18710），只测默认档会漏掉换档失配。
5. **版本红线**：ort crate `2.0.0-rc.10` ↔ ONNX Runtime DLL `1.22.0`；DirectML `1.15.x`。换任一方，同步 `scripts/runtime.psd1`（`deps.yml` 会据上游 URL 重新生成并回填）以及 README / NOTICES。
6. **Tauri 复用 cargo 产物**：target / feature / profile 必须一致；预编命令含 `--bins --features tauri/custom-protocol -p hse-cli -p hse-api -p hse-desktop`。根 workspace `resolver="2"` 是多 `-p` 下该 feature 合法的前提，不可降级。

## FFmpeg 构建与清单

- `scripts/ffmpeg-asset.psd1` 是 tag / URL / 字节数 / SHA256 的唯一事实来源，必须保留 **UTF-8 with BOM**；WinPS 5.1 无 BOM 会按 ANSI 解码中文注释而解析失败。
- 首次未回填全自动：CI 探测未回填 → 调用 `ffmpeg.yml` 构建+冒烟+发布 → backfill job 把实测值写回清单并推回分支；等待中的 CI 轮询取新清单。回填提交 message **任何位置都不得出现方括号形式的跳过标记字面量**，否则 GitHub 会跳过整次 push 的 workflow。
- strip 后跑 `scripts/normalize-pe.py`，归零 PE 的 COFF / debug TimeDateStamp，保证逐字节可复现；BUILD-INFO 用 `<BUILD>` 替代本机绝对路径。
- 配方变更需递增 Recipe（当前 hse3：启用 D3D11VA 硬件解码），清空 Files 校验值待自动回填；旧 Release 与缓存均按 tag 隔离，新 tag 缺失时 `resolve-ffmpeg.ps1` 会自动触发重编。

## 错误回写（annotations）

- GitHub job 日志下载 API 需 admin 权限，annotations 可公开读取。`scripts/ci-annotate.ps1`（`Invoke-Annotated`）与 `scripts/ci-annotate.sh`（`run_annotated`）在步骤失败时把末尾 40 行输出以 `::error::` 回写；ci / release / ffmpeg / deps 的依赖、构建、冒烟与完整性校验步骤均已接入。
- 回填逻辑已抽为 `scripts/backfill-deps.py` / `scripts/backfill-ffmpeg.py`；提交推送统一用 `scripts/commit-backfill.sh`（无变化跳过、推送失败 fetch+rebase 重试 3 次、冲突放弃退出 0）。

## 本机网络

环境注入的 `HTTP(S)_PROXY` 会导致 git/curl 访问 GitHub 出现 SSL EOF / 502 / 超时；用 `env -u HTTP_PROXY -u HTTPS_PROXY -u http_proxy -u https_proxy <cmd>` 直连。`api.github.com` 通常可用，本机无 `gh` CLI；匿名 API 取失败日志会 403，用 `git credential fill` 取凭据后 Bearer 拉取（不回显令牌）。
