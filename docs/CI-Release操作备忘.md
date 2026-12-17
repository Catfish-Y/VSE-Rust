# CI / Release 操作备忘

> 只记操作逻辑与踩坑约束。具体脚本以 `.github/workflows/` 与 `scripts/` 为准。

## 三条 workflow

| workflow | 触发 | 逻辑 |
|---|---|---|
| `ci.yml` | push/PR main | `check`：manifest 自洽（硬）→ fmt/clippy（软）→ 全 workspace 单测（硬）→ 下载 ORT 1.22.0 + 三档模型 → 逐档 ONNX 真实推理冒烟（硬）。`package`：一次编译 CLI/server/desktop → NSIS → 便携包 → 29 项资产校验 → 上传 artifact（retention 14 天）。 |
| `release.yml` | tag `v*` / 手动 | **路径 A（主）**：按 tag 指向的 commit 查同 SHA 成功 CI run，复用产物发布，不重编不重测，发布前仍做完整性自检。**路径 B（回退）**：`smoke`（全单测 + 三档冒烟）前置 → `build` → 发布；任一档失败不构建、不发布。 |
| `ffmpeg.yml` | 配方变更 / 手动 | 交叉编译 → PE 静态自检 → Windows 功能冒烟（29 项，字节数精确匹配）→ backfill → 发布独立 tag；tag / URL 由 `scripts/ffmpeg-asset.psd1` 决定。 |

## 发布关键约束

1. **tag 必须打在自身 CI 全绿且产物齐全的 commit 上**：复用按 tag 指向的 commit 找 run，不能指望打 tag 时顺带跑该 commit 的 CI。
2. **发布正文**：路径 A 的 `Publish Release` 步骤带版本亮点 body；路径 B 的发布步骤只开 `generate_release_notes`。v0.3.1 走路径 B，发布页只有自动 changelog。若亮点缺失，手动补 Release Notes，或下次统一两处 body。
3. **复用前自检**：便携包与安装器同源同字节（同一 job、同一次 cargo 编译、同一 `dist/`）；29 项资产 = 17 基础 + 12 模型，逐项复核字节数。
4. **逐档冒烟**：三档 det 参数与 rec 字典互不相同（tiny 6906 / small 18710 / medium 18710），只测默认档会漏掉换档失配。
5. **版本红线**：ort crate `2.0.0-rc.10` ↔ ONNX Runtime DLL `1.22.0`；DirectML `1.15.x`。换任一方，`ci.yml` / `release.yml` / README / NOTICES 同步。
6. **Tauri 复用 cargo 产物**：target / feature / profile 必须一致；预编命令含 `--bins --features tauri/custom-protocol -p hse-cli -p hse-api -p hse-desktop`。根 workspace `resolver="2"` 是多 `-p` 下该 feature 合法的前提，不可降级。

## FFmpeg 构建与清单

- `scripts/ffmpeg-asset.psd1` 是 tag / URL / 字节数 / SHA256 的唯一事实来源，必须保留 **UTF-8 with BOM**；WinPS 5.1 无 BOM 会按 ANSI 解码中文注释而解析失败。
- 首次未回填全自动：CI 探测未回填 → 调用 `ffmpeg.yml` 构建+冒烟+发布 → backfill job 把实测值写回清单并推回分支；等待中的 CI 轮询取新清单。回填提交 message **任何位置都不得出现方括号形式的跳过标记字面量**，否则 GitHub 会跳过整次 push 的 workflow。
- strip 后跑 `scripts/normalize-pe.py`，归零 PE 的 COFF / debug TimeDateStamp，保证逐字节可复现；BUILD-INFO 用 `<BUILD>` 替代本机绝对路径。
- 配方变更需递增 Recipe（当前 hse2），清空 Files 校验值待自动回填。

## 本机网络

环境注入的 `HTTP(S)_PROXY` 会导致 git/curl 访问 GitHub 出现 SSL EOF / 502 / 超时；用 `env -u HTTP_PROXY -u HTTPS_PROXY -u http_proxy -u https_proxy <cmd>` 直连。`api.github.com` 通常可用，本机无 `gh` CLI；匿名 API 取失败日志会 403，用 `git credential fill` 取凭据后 Bearer 拉取（不回显令牌）。
