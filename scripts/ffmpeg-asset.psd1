# HSE 专用精简 LGPL FFmpeg 产物清单 —— CI / Release / 本地准备的唯一事实来源。
#
# 与 scripts/models.psd1 同一套思路：URL + 字节数 + SHA256 集中锁定，避免多处漂移。
#
# 产物由 .github/workflows/ffmpeg.yml 交叉编译、在 Windows 上冒烟通过后发布，
# tag 形如 ffmpeg-9.1-hse2；构建配方见 scripts/build-ffmpeg.sh。
#
# 注意：Import-PowerShellDataFile 只接受"纯数据"字面量，注释必须放在哈希表之外
# （表内注释在 Windows PowerShell 5.1 下会导致解析失败，已实测）。
#
# ⚠️ 首次构建后必须回填 Size / Sha256（workflow 会打印实测值）。
#    在回填之前 fetch-ffmpeg.ps1 会明确拒绝下载，而不是放行未校验的二进制。
#
# Recipe：构建配方版本，白名单或 configure 变更时递增（hse1 → hse2 …），
#         与上游 FFmpeg 版本号解耦，便于同一 FFmpeg 版本多次修订。
#         hse2：新增 PE 时间戳归一化（scripts/normalize-pe.py），使同配方
#               构建逐字节可复现；BUILD-INFO 的 configure 行去掉环境绝对路径。
#         hse3：启用 D3D11VA 硬件解码（--enable-d3d11va + 12 个 *_d3d11va(2)
#               hwaccel），支持 H.264/HEVC/VP9/MPEG-2/VC-1/WMV3 GPU 解码。
#
# ⚠️ 本文件必须保存为 **UTF-8 带 BOM**：含中文注释，而 Windows PowerShell 5.1
#    的 Import-PowerShellDataFile 无 BOM 时按系统 ANSI 解码，会直接报
#    "无法分析为 PowerShell 数据文件"。自动回填的 workflow 已用 utf-8-sig 写回。
# Size = 0 / Sha256 = '' 表示"尚未回填"。
# MaxTotalMB：两个 exe 合计体积上限，超过即视为白名单失效
#             （现状 BtbN 全量静态 265MB；精简目标 < 40MB，余量到 60MB）。
@{
    Recipe     = 'hse3'
    Upstream   = '9.1'
    Tag        = 'ffmpeg-9.1-hse3'
    BaseUrl    = 'https://github.com/Catfish-Y/VSE-Rust/releases/download/ffmpeg-9.1-hse3'
    Archive    = 'hse-ffmpeg-9.1-win64-lgpl.zip'
    MaxTotalMB = 60
    Files      = @(
        @{ Name = 'ffmpeg.exe';                       Size = 12226560; Sha256 = 'd92a25a4a088583bb7ff5e6637d7f7b92f7b96103e54f9686010b91a50e95b6d' }
        @{ Name = 'ffprobe.exe';                      Size = 12016128; Sha256 = '0ec0fb35b8925396e8e151eae63eee265d5789b761b57ceecaeeee5004fd07f3' }
        @{ Name = 'BUILD-INFO.txt';                   Size = 2192; Sha256 = '182019f939cb76682d1a2b05501e79e298f0597d76c1b3ed442295c784bc1407' }
        @{ Name = 'licenses/FFmpeg-COPYING.LGPLv2.1'; Size = 26517; Sha256 = '246041b6ecf9bc32d718a62c57877c78b5eb397b6467e74ed7ae2626ab189c30' }
        @{ Name = 'licenses/FFmpeg-LICENSE.md';       Size = 4352; Sha256 = 'e6dc72d5665a1ebd6dcc841de59278dad4ca77ecc47b03f1064a55c3e9ea8bb8' }
        @{ Name = 'licenses/dav1d-COPYING';           Size = 1317; Sha256 = 'dd92c3c2247c5651606fc23a5e2d6a1ebc5ace9a3e49cbde0e12f05ad1cb1ee5' }
        @{ Name = 'licenses/zlib-LICENSE';            Size = 1002; Sha256 = '845efc77857d485d91fb3e0b884aaa929368c717ae8186b66fe1ed2495753243' }
        @{ Name = 'licenses/bzip2-LICENSE';           Size = 1896; Sha256 = 'c6dbbf828498be844a89eaa3b84adbab3199e342eb5cb2ed2f0d4ba7ec0f38a3' }
    )
}
