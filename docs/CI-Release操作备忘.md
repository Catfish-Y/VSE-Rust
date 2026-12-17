# CI / Release 操作备忘

> 只记操作逻辑与踩坑约束。具体脚本以 `.github/workflows/` 与 `scripts/` 为准。

## 四条 workflow

| workflow | 触发 | 逻辑 |
|---|---|---|
| `ci.yml` | push/PR main | `check`：manifest 自洽（硬）→ fmt/clippy（软）→ 全 workspace 单测（硬）→ 引导/同步外部依赖镜像 → 下载 ORT 1.22.0 + 三档模型 → 逐档 ONNX 真实推理冒烟（硬）。`package`：`tauri build` 单次编译 CLI/server/desktop 并完成 NSIS 打包 → 便携包 → 29 项资产校验 → 上传 artifact（retention 14 天）。 |
| `release.yml` | tag `v*` / 手动 | **路径 A（主）**：按 tag 指向的 commit 查同 SHA 成功 CI run，复用产物发布，不重编不重测，发布前仍做完整性自检。**路径 B（回退）**：`smoke`（全单测 + 三档冒烟）前置 → `build`（同样由 `tauri build` 单次编译）→ 发布；任一档失败不构建、不发布。 |
| `deps.yml` | 清单/打包脚本 push main / 手动 / CI 引导 | **首次一次性**：从上游下载 PP-OCRv6 / ONNX Runtime（DirectML 版 NuGet）/ DirectML → 打精简归档 → 回填 `models.psd1` / `runtime.psd1`（`[skip ci]`）→ 发布 `deps-v2`（`make_latest: false`）。之后 CI/Release 只从 `deps-v2` 下载。 |
| `ffmpeg.yml` | 配方变更 / 手动 | 交叉编译 → PE 静态自检（含 D3D12VA + D3D11VA hwaccel）→ Windows 功能冒烟（字节数精确匹配 + `-hwaccels` 含 d3d12va、d3d11va；实机硬解尽力检查不构成门禁）→ backfill → 发布独立 tag；tag / URL 由 `scripts/ffmpeg-asset.psd1` 决定。 |

## 外部依赖镜像（deps-v2）

- **只下一次上游**：`fetch-models.ps1` / `fetch-runtime.ps1` 默认从 `https://github.com/Catfish-Y/VSE-Rust/releases/download/deps-v2/` 下载并校验；直连 ModelScope / GitHub Releases / NuGet 只存在于 `scripts/stage-deps.ps1`（`deps.yml` 专属）。`deps-v1` 已废弃（ORT 为 CPU-only，GPU 推理静默回退 CPU）。
- **ORT 必须是 DirectML 版**：`runtime.psd1` 的 `Ort.UpstreamUrl` 指向 NuGet `Microsoft.ML.OnnxRuntime.DirectML` 1.22.0（包内 `runtimes/win-x64/native/onnxruntime.dll` 含 `OrtSessionOptionsAppendExecutionProvider_DML`）。`stage-deps.ps1` 必须显式选 `win-x64`（包内还有 arm64/x86；`Sort FullName` 会误选 `win-arm64`），并在打包时校验 DLL 导出符号，缺失即失败。
- **首次自动引导**：CI check / package 与 Release 回退路径在下载依赖前调用 `scripts/resolve-deps.ps1`。清单未回填或 `deps-v2` 资产缺失时：push/手动场景触发 `deps.yml` 并等待回填+发布；PR 只读等待主分支。若 push 同时触发了 `deps.yml`，resolve 复用同 commit 在途 run，不重复下载。
- **清单门禁**：`models.psd1` 的 `ModelsArchiveSize/Sha256` 与 `runtime.psd1` 的 `ZipSize/ZipSha256/Files` 由 backfill 自动写入；未回填时 fetch 脚本直接拒绝，不放行未校验二进制。`deps.yml` 打包用固定时间戳 zip，同输入可复现。
- **升级依赖**：改 `scripts/runtime.psd1`（版本 / 上游 URL / 归档名）或 `models.psd1`（模型条目），将对应校验字段清空/归零，再跑 `deps.yml` 回填发布（若换 tag 名需同步三处 `MirrorBaseUrl` 与 fetch/verify 逻辑）。
- **校验值防换版**：backfill 对模型 12 个文件与清单逐字节比对，不符直接失败；运行时文件值来自本次归档，此后 fetch 按清单锁定。

## 发布关键约束

1. **tag 必须打在自身 CI 全绿且产物齐全的 commit 上**：复用按 tag 指向的 commit 找 run，不能指望打 tag 时顺带跑该 commit 的 CI。回填提交（`[skip ci]`）不产生 CI run，若直接在其上打 tag 会回退路径 B（重编、无亮点正文）；此时先在 Actions 手动触发 `ci.yml`（已支持 `workflow_dispatch`），成功后再打 tag 仍走路径 A，或补一个普通提交等其 CI 全绿。
2. **发布正文**：路径 A 的 `Publish Release` 步骤带版本亮点 body；路径 B 的发布步骤只开 `generate_release_notes`。v0.3.1 走路径 B，发布页只有自动 changelog。若亮点缺失，手动补 Release Notes，或下次统一两处 body。
3. **复用前自检**：便携包与安装器同源同字节（同一 job、同一次 cargo 编译、同一 `dist/`）；29 项资产 = 17 基础 + 12 模型，逐项复核字节数。
4. **逐档冒烟**：三档 det 参数与 rec 字典互不相同（tiny 6906 / small 18710 / medium 18710），只测默认档会漏掉换档失配。
5. **版本红线**：ort crate `2.0.0-rc.10` ↔ ONNX Runtime DLL `1.22.0`；DirectML `1.15.x`。换任一方，同步 `scripts/runtime.psd1`（`deps.yml` 会据上游 URL 重新生成并回填）以及 README / NOTICES。
6. **Rust 只编译一次（tauri build 单次编译）**：不要再「先 `cargo build` 再让 `tauri build` 复用」——实测 `tauri build` 会把进程工作目录切到 `app/src-tauri`，以单包选择 `-p hse-desktop` 重新调用 cargo（`--bins --features tauri/custom-protocol --release --target ...`），cargo 对本地 workspace crate 的指纹与工作区根目录多包编译不一致，会把全部本地 crate 重编一轮（CI 日志实测白耗 3m24s，第三方 crate 命中缓存不重编）。现由 `npx tauri build ... -- -p hse-cli -p hse-api -p hse-desktop` 一次编出三个 exe 并完成 NSIS 打包；`--features tauri/custom-protocol` 配多个 `-p` 合法依赖根 `resolver="2"`（不可降级）。前端构建由 tauri 的 `beforeBuildCommand` 完成，CI 里只需 `npm install`。

7. **Actions 运行时（Node 24）**：所有 action 固定到 Node 24 大版本——`actions/checkout@v7`、`actions/setup-node@v7`、`actions/upload-artifact@v7`、`actions/download-artifact@v8`、`actions/cache@v6`、`softprops/action-gh-release@v3`、`Swatinem/rust-cache@v2`（浮动 v2 已切 Node 24）。旧 `@v4` 会触发 Node 20 deprecation 警告并被强制跑在 Node 24。

## FFmpeg 构建与清单

- `scripts/ffmpeg-asset.psd1` 是 tag / URL / 字节数 / SHA256 的唯一事实来源，必须保留 **UTF-8 with BOM**；WinPS 5.1 无 BOM 会按 ANSI 解码中文注释而解析失败。
- 首次未回填全自动：CI 探测未回填 → 调用 `ffmpeg.yml` 构建+冒烟+发布 → backfill job 把实测值写回清单并推回分支；等待中的 CI 轮询取新清单。回填提交 message **任何位置都不得出现方括号形式的跳过标记字面量**，否则 GitHub 会跳过整次 push 的 workflow。
- strip 后跑 `scripts/normalize-pe.py`，归零 PE 的 COFF / debug TimeDateStamp，保证逐字节可复现；BUILD-INFO 用 `<BUILD>` 替代本机绝对路径。
- 配方变更需递增 Recipe（当前 **hse7**：在 hse5 的 `hwdownload` + `scale_d3d11` 补丁（单 slice 输出池修复 NV12 纹理数组 `E_INVALIDARG`、`crop_x/crop_y/crop_w/crop_h` 源矩形裁剪）基础上，启用 `--enable-d3d12va` + 6 个 `*_d3d12va` hwaccel 与 `scale_d3d12`/`setparams` 滤镜，并应用 `scripts/patches/ffmpeg-scale-d3d12-hse.patch`——`scale_d3d12` 用 `SourceRectangle` 做 ROI 裁剪并修正宽高比为方形像素；hse7 修正 `SourceSizeRange`/`InputSample` 随裁剪区尺寸变化，否则任何非全帧 ROI 均 E_INVALIDARG），清空 Files 校验值待自动回填；旧 Release 与缓存均按 tag 隔离，新 tag 缺失时 `resolve-ffmpeg.ps1` 会自动触发重编。
- GPU 解码主链依赖 hse7+：`accel.rs` 默认 `-hwaccel d3d12va -hwaccel_output_format d3d12` + `fps` + `scale_d3d12` 裁剪 + `hwdownload` + `setparams`（复位 scale_d3d12 的 bt709/tv 色彩元数据，避免 swscale 二次转换）；探测失败自动回退 D3D11VA（`d3d11va`/`d3d11` + `scale_d3d11` + `hwdownload`，兼容 hse5+），两者都失败才回退 CPU 并写 manifest 告警。`probe_hw_decode` 对两种后端都走与正式流水线同构的裁剪滤镜链，旧 FFmpeg 缺 d3d12va/scale_d3d12/补丁时探测失败自然回退 D3D11VA。`seek` 抽帧（M0/GUI 预览）固定 CPU：实测 8 次 4K seek CPU 8.5s vs D3D11VA 12.5s / D3D12VA 11.1s，避免每次新起进程初始化 GPU 设备。
- `ci.yml` 的 ONNX 冒烟只验证 CPU 推理；ORT DLL 是否含 DML 符号由 `stage-deps.ps1` 打包护栏保证，改依赖后需在真机用 `device=gpu` 任务回归一次（日志应出现 `DirectML GPU 会话已建立`，且不再有 `DML EP 注册失败`）。

## 错误回写（annotations）

- GitHub job 日志下载 API 需 admin 权限，annotations 可公开读取。`scripts/ci-annotate.ps1`（`Invoke-Annotated`）与 `scripts/ci-annotate.sh`（`run_annotated`）在步骤失败时把末尾 40 行输出以 `::error::` 回写；ci / release / ffmpeg / deps 的依赖、构建、冒烟与完整性校验步骤均已接入。
- 回填逻辑已抽为 `scripts/backfill-deps.py` / `scripts/backfill-ffmpeg.py`；提交推送统一用 `scripts/commit-backfill.sh`（无变化跳过、推送失败 fetch+rebase 重试 3 次、冲突放弃退出 0）。

## 本机网络

环境注入的 `HTTP(S)_PROXY` 会导致 git/curl 访问 GitHub 出现 SSL EOF / 502 / 超时；用 `env -u HTTP_PROXY -u HTTPS_PROXY -u http_proxy -u https_proxy <cmd>` 直连。`api.github.com` 通常可用，本机无 `gh` CLI；匿名 API 取失败日志会 403，用 `git credential fill` 取凭据后 Bearer 拉取（不回显令牌）。
