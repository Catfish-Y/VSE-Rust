# PP-OCRv6 ONNX 模型（快速档必需）

本项目**三档（tiny / small / medium）全部随包**，CI 与 Release 均自动下载，
用户无需手工准备。本文档同时作为手工下载与校验的依据。

## 默认下载源：本仓库自托管镜像 `deps-v1`（上游为 ModelScope 官方 ONNX 仓库）

CI / Release / 本地 `scripts/fetch-models.ps1` 默认只从本仓库 `deps-v1` Release
下载模型归档（校验归档 + 逐文件字节数与 SHA256），不再每次请求 ModelScope。
仅 `.github/workflows/deps.yml` 首次引导时用 `-Upstream` 从 ModelScope 下载并发布镜像；
下方 ModelScope 信息用于说明来源与首次引导校验。

> **上游已于 2026-12-14 逐个实测：12 个文件全部 HTTP 200，字节数与仓库声明精确一致。**

单文件直链模板（`{name}` 见下表，`{file}` 为 `inference.onnx` 或 `inference.yml`）：

```
https://modelscope.cn/api/v1/models/PaddlePaddle/PP-OCRv6_{name}/repo?Revision=master&FilePath={file}
```

模型卡（人类可读页面）：`https://www.modelscope.cn/models/PaddlePaddle/PP-OCRv6_{name}`

| 仓库名（`{name}`） | inference.onnx 字节数 | inference.yml 字节数 |
|---|---|---|
| `tiny_det_onnx` | 1,780,590 | 883 |
| `tiny_rec_onnx` | 4,462,639 | 55,571 |
| `small_det_onnx` | 9,880,512 | 885 |
| `small_rec_onnx` | 21,159,378 | 150,579 |
| `medium_det_onnx` | 62,032,837 | 886 |
| `medium_rec_onnx` | 76,554,979 | 150,580 |

合计 **176,230,319 B ≈ 168.1 MiB**（onnx 部分 167.7 MiB）。

### SHA256（CI 与本地校验均以此为准）

| 文件 | SHA256 |
|---|---|
| `tiny_det_onnx/inference.onnx` | `193bab7a04fca699a6c82e6abb5b81bdb28177f0abd4062552b04908dafb19f8` |
| `tiny_det_onnx/inference.yml` | `3ac018be6f97499a08faa3bbdeb33640968d9307f6736d152902747a9f259593` |
| `tiny_rec_onnx/inference.onnx` | `9ef676d6ed3c88256a2d92c640c44f25b0c40947e111b14b8be8f594091563e6` |
| `tiny_rec_onnx/inference.yml` | `66170210bad538e83fff3c4a3867e547d6bf20b50d64b20347c4b913f3034ea1` |
| `small_det_onnx/inference.onnx` | `d73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e` |
| `small_det_onnx/inference.yml` | `193f435274bf9f0b5f71a929bbfbcf148282df7e633b34e7c373e8f44741b516` |
| `small_rec_onnx/inference.onnx` | `5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634` |
| `small_rec_onnx/inference.yml` | `ab078671bb49f06228eadccd34f1bb501e157f7a047095ffb943ba81512c77d1` |
| `medium_det_onnx/inference.onnx` | `eb13b44b25bb36f89528b68720af8a61d9cf381176107f465db1757b65d086e1` |
| `medium_det_onnx/inference.yml` | `7298d5ead546584af2504d03355f881ac7a7bc0eb1e282d3e159277c1d0af871` |
| `medium_rec_onnx/inference.onnx` | `9c09abf0957f7968c7586464b7397b84ad2387a0497a351af40e9acc71b673ba` |
| `medium_rec_onnx/inference.yml` | `991b700facf5b50a7de193468207d5f4255b538dde0d312ae3b7c7a9b6873129` |

## ⚠️ 两个关键坑（均已实测确证）

### 1. `PP-OCRv6_medium_det` / `_rec`（不带 `_onnx`）不是我们要的格式

用户最初提供的两个模型卡：

- `https://www.modelscope.cn/models/PaddlePaddle/PP-OCRv6_medium_det`
- `https://www.modelscope.cn/models/PaddlePaddle/PP-OCRv6_medium_rec`

实测其仓库文件为 **Paddle 原生推理格式**：`inference.json` + `inference.pdiparams`，
**没有 `inference.onnx`**（直链实测 404）。本项目 ONNX 引擎无法加载。

必须使用带 **`_onnx` 后缀**的官方仓库（`PP-OCRv6_medium_det_onnx` /
`PP-OCRv6_medium_rec_onnx`），它们才含 `inference.onnx` + `inference.yml`。
其字节数与 VSE 项目 `models/` 下的 medium 副本**逐字节一致（SHA256 MATCH）**。

### 2. small 档在两个源之间是**不同版本**，严禁混用 onnx 与 yml

| 来源 | small_rec 输出类别数 | yml 字典长度（含 blank+空格） | det 后处理参数 |
|---|---|---|---|
| **ModelScope（本项目采用）** | **18710** | **18710** ✅ 自洽 | `0.2 / 0.45 / 1.4 / 3000` + `DetResizeForTest: null` |
| bcebos / VSE 本地副本 | 18385 | 18385 ✅ 自洽 | `0.3 / 0.6 / 1.5 / 1000` + `resize_long: 960` |

> 类别数由直接解析 ONNX 计算图输出维度得到（非推测）。

两源各自内部自洽，但**交叉混搭会导致字典长度与模型类别数失配**，
首次推理即报 `rec 输出类别数 ... 与字典长度 ... 不一致`。

**因此：`inference.onnx` 与 `inference.yml` 必须来自同一个仓库、同一次下载。**
不要把 VSE 项目 `models/` 里的 small 目录与本源的 onnx 混着用。
tiny / medium 两源完全一致，不受此限制。

## 目录布局（目录名必须严格一致，引擎按名查找）

```
third_party/models/
├── PP-OCRv6_tiny_det_onnx/     { inference.onnx, inference.yml }
├── PP-OCRv6_tiny_rec_onnx/     { inference.onnx, inference.yml }
├── PP-OCRv6_small_det_onnx/    { inference.onnx, inference.yml }
├── PP-OCRv6_small_rec_onnx/    { inference.onnx, inference.yml }
├── PP-OCRv6_medium_det_onnx/   { inference.onnx, inference.yml }
└── PP-OCRv6_medium_rec_onnx/   { inference.onnx, inference.yml }
```

只放这两个文件即可；仓库里的 `inference.json` / `configuration.json` /
`README.md` 本项目不需要。

## 各档位后处理参数（引擎自动读取，无需手工配置）

det 的 `thresh / box_thresh / unclip_ratio / max_candidates / resize_long`
由 `DetParams::load` 从模型目录的 `inference.yml` 自动读取。
**以 ModelScope 源为准**的实测值：

| 档位 | thresh | box_thresh | unclip | max_cand | DetResizeForTest |
|---|---|---|---|---|---|
| tiny | 0.2 | 0.4 | 1.4 | 3000 | `null`（默认 736/min 分支） |
| small | 0.2 | 0.45 | 1.4 | 3000 | `null`（默认 736/min 分支） |
| medium | 0.2 | 0.45 | 1.4 | 3000 | `null`（默认 736/min 分支） |

rec 字典长度（含 blank 与末尾空格）：tiny **6906**、small **18710**、medium **18710**。

> 采用 ModelScope 源后，三档 det 参数统一走 `null` 分支，
> 因此该分支的缩放规则（`limit_side_len=736 / limit_type=min` + 就近取 32 倍）
> 成为**主路径**，已纳入 CI 三档冒烟测试覆盖。
> 引擎另有 `DET_MAX_PIXELS = 4_200_000` 像素上限保护，防止细长条带被放大到千万像素级。

## 档位混搭

det 与 rec 可独立选档（`recognition.onnx.det_tier` / `rec_tier`），
例如 det=small + rec=medium。三档均已随包，任意组合开箱可用。

## 备用来源（仅在 ModelScope 不可达时）

- tiny / small：PaddleX 官方 tar
  `https://paddle-model-ecology.bj.bcebos.com/paddlex/official_inference_model/paddle3.0.0/PP-OCRv6_<档位>_<det|rec>_onnx.tar`
  （实测 200；**注意 small 为旧版本，见上文坑 2**）
- medium：上述 bcebos 路径**全部 404**，只能走 ModelScope 或从 VSE 项目
  `video-subtitle-extractor-main/models/PP-OCRv6_medium_{det,rec}_onnx/` 复制。