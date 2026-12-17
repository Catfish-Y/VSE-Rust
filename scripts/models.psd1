# PP-OCRv6 ONNX 模型清单 —— CI / Release / 本地准备的唯一事实来源。
#
# 来源：ModelScope 官方 PaddlePaddle 仓库（Apache-2.0）。
# 全部 12 个文件已于 2026-12-14 实测 HTTP 200，字节数与 SHA256 均来自
# ModelScope 仓库 API 声明，并与本地副本交叉校验。
#
# 重要：必须使用带 _onnx 后缀的仓库。不带后缀的 PP-OCRv6_medium_det / _rec
# 只含 Paddle 原生格式（inference.json + inference.pdiparams），无 inference.onnx。
#
# 重要：small 档 ModelScope 版与 bcebos/VSE 旧版是不同模型
# （rec 类别数 18710 vs 18385），onnx 与 yml 必须同源，严禁混搭。
#
# 自托管镜像（deps-v2）：CI / Release 默认只从本仓库 Release 下载模型归档，
# 不再每次直连 ModelScope；BaseUrl 仅用于 deps.yml 首次引导（fetch-models -Upstream）。
# ModelsArchiveSize / ModelsArchiveSha256 由 deps.yml 首次打包后自动回填（0/'' = 未回填）。
@{
    BaseUrl             = 'https://modelscope.cn/api/v1/models/PaddlePaddle'
    MirrorTag           = 'deps-v2'
    MirrorBaseUrl       = 'https://github.com/Catfish-Y/VSE-Rust/releases/download/deps-v2'
    ModelsArchive       = 'hse-ppocrv6-models.zip'
    ModelsArchiveSize   = 132137808
    ModelsArchiveSha256 = '66fbcd95d550efc5c2e2a9624d23a3887645c117457ecdf557bdae371e0a0f9b'
    Files               = @(
        @{ Repo = 'PP-OCRv6_tiny_det_onnx';     File = 'inference.onnx'; Size = 1780590;  Sha256 = '193bab7a04fca699a6c82e6abb5b81bdb28177f0abd4062552b04908dafb19f8' }
        @{ Repo = 'PP-OCRv6_tiny_det_onnx';     File = 'inference.yml';  Size = 883;      Sha256 = '3ac018be6f97499a08faa3bbdeb33640968d9307f6736d152902747a9f259593' }
        @{ Repo = 'PP-OCRv6_tiny_rec_onnx';     File = 'inference.onnx'; Size = 4462639;  Sha256 = '9ef676d6ed3c88256a2d92c640c44f25b0c40947e111b14b8be8f594091563e6' }
        @{ Repo = 'PP-OCRv6_tiny_rec_onnx';     File = 'inference.yml';  Size = 55571;   Sha256 = '66170210bad538e83fff3c4a3867e547d6bf20b50d64b20347c4b913f3034ea1' }
        @{ Repo = 'PP-OCRv6_small_det_onnx';    File = 'inference.onnx'; Size = 9880512;  Sha256 = 'd73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e' }
        @{ Repo = 'PP-OCRv6_small_det_onnx';    File = 'inference.yml';  Size = 885;      Sha256 = '193f435274bf9f0b5f71a929bbfbcf148282df7e633b34e7c373e8f44741b516' }
        @{ Repo = 'PP-OCRv6_small_rec_onnx';    File = 'inference.onnx'; Size = 21159378; Sha256 = '5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634' }
        @{ Repo = 'PP-OCRv6_small_rec_onnx';    File = 'inference.yml';  Size = 150579;  Sha256 = 'ab078671bb49f06228eadccd34f1bb501e157f7a047095ffb943ba81512c77d1' }
        @{ Repo = 'PP-OCRv6_medium_det_onnx';   File = 'inference.onnx'; Size = 62032837; Sha256 = 'eb13b44b25bb36f89528b68720af8a61d9cf381176107f465db1757b65d086e1' }
        @{ Repo = 'PP-OCRv6_medium_det_onnx';   File = 'inference.yml';  Size = 886;      Sha256 = '7298d5ead546584af2504d03355f881ac7a7bc0eb1e282d3e159277c1d0af871' }
        @{ Repo = 'PP-OCRv6_medium_rec_onnx';   File = 'inference.onnx'; Size = 76554979; Sha256 = '9c09abf0957f7968c7586464b7397b84ad2387a0497a351af40e9acc71b673ba' }
        @{ Repo = 'PP-OCRv6_medium_rec_onnx';   File = 'inference.yml';  Size = 150580;  Sha256 = '991b700facf5b50a7de193468207d5f4255b538dde0d312ae3b7c7a9b6873129' }
    )
}