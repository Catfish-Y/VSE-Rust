# HSE 专用精简 LGPL FFmpeg 产物清单 —— CI / Release / 本地准备的唯一事实来源。
#
# 与 scripts/models.psd1 同一套思路：URL + 字节数 + SHA256 集中锁定，避免多处漂移。
#
# 产物由 .github/workflows/ffmpeg.yml 交叉编译、在 Windows 上冒烟通过后发布，
# tag 形如 ffmpeg-9.1-hse7；构建配方见 scripts/build-ffmpeg.sh。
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
#         hse4：启用 hwdownload + scale_d3d11，并打 scripts/patches 的
#               scale_d3d11 补丁（单 slice 输出池修复 NV12 纹理数组失败 +
#               crop_x/crop_y/crop_w/crop_h 源矩形裁剪），让 GPU 侧完成
#               fps 降采样与字幕 ROI 裁剪后再回读，只传 ROI 小帧。
#         hse5：补丁增加输入视图 FourCC=0 回退（Intel 驱动拒绝 DXGI_FORMAT
#               值写入 FourCC，CreateVideoProcessorInputView 返回
#               DXGI_ERROR_UNSUPPORTED；NVIDIA 正常，回退对两者都安全）。
#         hse6：启用 D3D12VA 硬件解码（--enable-d3d12va + 6 个 *_d3d12va hwaccel）
#               与 scale_d3d12/setparams 滤镜，并打 scripts/patches 的
#               scale_d3d12 补丁（SourceRectangle 源矩形 ROI 裁剪 + 方形像素
#               宽高比）；HSE GPU 解码默认走 D3D12VA，探测/解码失败自动回退
#               D3D11VA（hse5 链），仍失败回退 CPU。
#         hse7：修正 scale_d3d12 补丁——D3D12 VPP 的 SourceSizeRange 与
#               InputSample 必须跟随裁剪区尺寸（此前锁死为输入全帧尺寸，导致
#               任何小于全帧的 ROI 裁剪在 ProcessFrames 时 E_INVALIDARG、
#               D3D12VA 探测失败并错误回退 D3D11VA）。
#
# ⚠️ 本文件必须保存为 **UTF-8 带 BOM**：含中文注释，而 Windows PowerShell 5.1
#    的 Import-PowerShellDataFile 无 BOM 时按系统 ANSI 解码，会直接报
#    "无法分析为 PowerShell 数据文件"。自动回填的 workflow 已用 utf-8-sig 写回。
# Size = 0 / Sha256 = '' 表示"尚未回填"。
# MaxTotalMB：两个 exe 合计体积上限，超过即视为白名单失效
#             （现状 BtbN 全量静态 265MB；精简目标 < 40MB，余量到 60MB）。
@{
    Recipe     = 'hse7'
    Upstream   = '9.1'
    Tag        = 'ffmpeg-9.1-hse7'
    BaseUrl    = 'https://github.com/Catfish-Y/VSE-Rust/releases/download/ffmpeg-9.1-hse7'
    Archive    = 'hse-ffmpeg-9.1-win64-lgpl.zip'
    MaxTotalMB = 60
    Files      = @(
        @{ Name = 'ffmpeg.exe';                       Size = 12271616; Sha256 = 'ee72b4bc26bc66fb707b1a7cf904823b7e0ec65eda9f30304a1c0d4cfeaf7322' }
        @{ Name = 'ffprobe.exe';                      Size = 12060672; Sha256 = 'e35196ddc4096a57d05aa92b8d9f2dcb54dc8d0d617bd3a7b28bc9f1dddbbdba' }
        @{ Name = 'BUILD-INFO.txt';                   Size = 2574; Sha256 = '1f0bbd0f4aa7886898e8784df5e9f34d4770c103a7e573bf8e6369729872264f' }
        @{ Name = 'licenses/FFmpeg-COPYING.LGPLv2.1'; Size = 26517; Sha256 = '246041b6ecf9bc32d718a62c57877c78b5eb397b6467e74ed7ae2626ab189c30' }
        @{ Name = 'licenses/FFmpeg-LICENSE.md';       Size = 4352; Sha256 = 'e6dc72d5665a1ebd6dcc841de59278dad4ca77ecc47b03f1064a55c3e9ea8bb8' }
        @{ Name = 'licenses/dav1d-COPYING';           Size = 1317; Sha256 = 'dd92c3c2247c5651606fc23a5e2d6a1ebc5ace9a3e49cbde0e12f05ad1cb1ee5' }
        @{ Name = 'licenses/zlib-LICENSE';            Size = 1002; Sha256 = '845efc77857d485d91fb3e0b884aaa929368c717ae8186b66fe1ed2495753243' }
        @{ Name = 'licenses/bzip2-LICENSE';           Size = 1896; Sha256 = 'c6dbbf828498be844a89eaa3b84adbab3199e342eb5cb2ed2f0d4ba7ec0f38a3' }
    )
}
