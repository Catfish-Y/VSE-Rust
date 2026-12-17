// 设置中心：字段定义（含默认值、含义与对识别的影响说明）。
// 默认值与 Rust 端 default_settings 命令同源；启动时以后端返回值覆盖。

// v3：GPU 由序号改为按名称选择（onnxGpuName），并新增图像增强项。
// 键名升版使旧存储自然失效，避免残留 onnxGpuId 与新字段语义冲突。
export const SETTINGS_KEY = "hse.settings.v3";

// group: hardware | recognition | detection | strip | post
export const SETTING_DEFS = [
  // ---- 硬件加速 ----
  {
    key: "onnxDevice", group: "hardware", label: "推理设备", type: "select",
    default: "auto",
    options: [
      { value: "auto", label: "自动（优先 GPU，失败回退 CPU）" },
      { value: "gpu", label: "GPU（DirectML）" },
      { value: "cpu", label: "CPU" },
    ],
    help: "GPU 经 DirectML 调用 DirectX 12 显卡（NVIDIA/AMD/Intel 均可），识别速度通常提升数倍到数十倍；无可用 GPU 时自动回退 CPU，不影响结果精度。",
  },
  {
    // v0.3.0：按**显卡名称**选择，选项由后端 list_gpus（DXGI 枚举）动态填充。
    // 名称比序号稳定：插拔显卡/驱动更新会改变 DXGI 序号，名称不变。
    key: "onnxGpuName", group: "hardware", label: "使用哪块显卡", type: "gpu",
    default: "",
    dynamic: true, // 选项运行时从 list_gpus 获取，不写死
    help: "列出本机可用显卡的名称供选择（多显卡机器可分别尝试，实际速度因显卡解码器/驱动而异）。留空=自动选第一块可用显卡。所选显卡不可用时自动回退，不影响结果精度。",
  },
  {
    key: "onnxIntraThreads", group: "hardware", label: "CPU 推理线程数", type: "number",
    default: 0, min: 0, max: 64, step: 1,
    help: "0=自动（逻辑核数一半，2~8）。CPU 模式下调大可提速但占满 CPU；GPU 模式只影响少量回退算子，保持默认即可。",
  },
  {
    // 全局生效：M0 探测帧、M1 检测、GUI 预览抽帧等所有视频解码场合。
    // 选项由后端 list_gpus（DXGI 枚举）动态填充；值：cpu | gpu（默认首卡）| GPU 名称。
    key: "decodeDevice", group: "hardware", label: "视频解码方式", type: "decode",
    default: "cpu",
    dynamic: true,
    help: "CPU：软件解码（默认，兼容性最好）。GPU：默认经 D3D12VA 硬件解码（失败自动回退 D3D11VA，仍失败回退 CPU；支持 H.264/HEVC/VP9/MPEG-2/VC-1/WMV3），在 GPU 侧完成检测抽帧与字幕区域裁剪后只回读小图，仅对 M1 检测生效（M0 探测帧与预览抽帧固定用 CPU，避免每次初始化 GPU 设备反而更慢）。不支持的编码、显卡或硬解失败会自动降级，时间轴与 CPU 解码一致（硬解与 CPU 解码帧逐字节一致，回读后像素可能有极小差异）。",
  },
  // ---- 识别精度/速度 ----
  {
    key: "onnxRecBatch", group: "recognition", label: "识别批大小", type: "number",
    default: 8, min: 1, max: 1000, step: 1,
    help: "跨条带合并后一次送入 rec 模型的文本行数量（批内按最长行补宽）。调大 GPU 吞吐更高、显存占用同步上升；过大可能爆显存或变慢，一般 8~64 足够，4K 大批量可试 128~500（上限 1000）。识别结果不受影响。",
  },
  {
    key: "onnxDetShortSide", group: "recognition", label: "检测输入短边(px)", type: "number",
    default: 48, min: 0, max: 512, step: 8,
    help: "字幕条带送入检测模型前按短边等比放大（只放大不缩小）。48 与识别模型训练尺度匹配，速度快精度稳；字幕特别小/模糊可试 64~96（更准但更慢）。0=沿用模型默认策略（极慢，不推荐）。",
  },
  {
    key: "onnxDetMaxPixels", group: "recognition", label: "检测输入像素上限", type: "number",
    default: 1500000, min: 100000, max: 8000000, step: 100000,
    help: "防止极端细长条带放大后爆内存/显存的安全阀。超限自动等比回缩。一般无需修改；4K 超宽字幕可调大。",
  },
  {
    key: "onnxDetThresh", group: "recognition", label: "检测二值化阈值", type: "number",
    default: null, min: 0.05, max: 0.9, step: 0.05, nullable: true,
    help: "留空=用模型自带值（推荐）。调低→召回更多淡色/描边字幕，但噪声框变多；调高→更干净但可能漏字。",
  },
  {
    key: "onnxDetBoxThresh", group: "recognition", label: "检测框得分阈值", type: "number",
    default: null, min: 0.1, max: 0.9, step: 0.05, nullable: true,
    help: "留空=用模型自带值（推荐）。文本框平均概率低于该值即丢弃。调低保留更多低置信文本（可能引入误检）。",
  },
  {
    key: "onnxRetryLowConfidence", group: "recognition", label: "低置信度自动重试", type: "bool",
    default: true,
    help: "整条置信度偏低时用更宽松阈值+更大输入再识别一次，取更优结果。只对低置信条带生效，可显著提升难例精度，速度开销小。",
  },
  {
    key: "reviewConfidenceThreshold", group: "recognition", label: "低置信度标记阈值", type: "number",
    default: 0.7, min: 0.1, max: 0.99, step: 0.05,
    help: "低于该置信度的字幕标记为待复核（并触发自动重试）。调高→更多条目被复核/重试，更稳但更慢。",
  },
  {
    key: "ocrDensity", group: "recognition", label: "识别密度模式", type: "select",
    default: "default",
    options: [
      { value: "default", label: "默认（去重后代表帧识别）" },
      { value: "adaptive", label: "自适应（短字幕/低置信句逐帧识别）" },
      { value: "dense", label: "密集识别（每帧都识别后合并去重）" },
    ],
    help: "默认：图像去重后每句只识别代表帧，速度最快。自适应：保留默认流程，短闪（<0.5s）句子逐帧识别后择优合并，短字幕更准。密集识别：所有字幕帧逐帧识别再合并，精度优先但耗时约为默认的 6~18 倍。",
  },
  // ---- 检测 ----
  {
    key: "searchFps", group: "detection", label: "检测采样帧率(fps)", type: "number",
    default: 3, min: 0.5, max: 15, step: 0.5,
    help: "每秒抽多少帧做字幕有无判定。调高→时间轴边界更精确、短句漏检更少，但解码/检测耗时线性增加。3 适合多数视频；快语速短视频可试 5。",
  },
  {
    key: "roiPadding", group: "detection", label: "字幕带外扩(px)", type: "number",
    default: 8, min: 0, max: 64, step: 2,
    help: "自动定位的字幕带四周外扩像素，防止字被裁掉。字幕贴近带边缘被截断时调大。",
  },
  {
    key: "minBandHeight", group: "detection", label: "最小字幕带高度(px)", type: "number",
    default: 24, min: 8, max: 200, step: 4,
    help: "自动定位时忽略低于该高度的候选带。小字号字幕被漏定位时调小；画面噪声被误判为字幕带时调大。",
  },
  // ---- 条带/去重 ----
  {
    key: "stripFps", group: "strip", label: "条带采样帧率(fps，兜底)", type: "number",
    default: 2, min: 0.5, max: 15, step: 0.5,
    help: "仅在检测帧记录缺失/异常时用作时间轴兜底。正常情况下字幕起止时间由「检测采样帧率」的实际抽帧间隔决定，本项不生效——要调时间轴精度请改上面的检测采样帧率。",
  },
  {
    key: "phashThreshold", group: "strip", label: "去重感知哈希阈值", type: "number",
    default: 10, min: 0, max: 32, step: 1,
    help: "相邻帧哈希汉明距离≤该值视为同一句。调大→更多帧被合并（少识别、快），但相邻相似句可能被并掉；调小→更敏感（多识别、慢）。只在字幕文字区域（前景掩码）比较，背景变化不干扰。",
  },
  {
    key: "ssimThreshold", group: "strip", label: "去重结构相似度阈值", type: "number",
    default: 0.88, min: 0.5, max: 0.99, step: 0.01,
    help: "结构相似度≥该值也视为同一句（哈希的兜底）。调低→合并更激进；调高→更保守。两句不同字幕被合并成一条时调高。只统计字幕文字区域，画面背景运动不影响判定。",
  },
  {
    key: "maxOcrImageWidth", group: "strip", label: "识别图最大宽度(px)", type: "number",
    default: 960, min: 320, max: 1920, step: 80,
    help: "送入识别前条带缩到的最大宽度。调大→小字更清晰（4K 视频建议 1280~1920），但更慢；调小更快但小字可能糊。",
  },
  // ---- 后处理 ----
  {
    key: "mergeSimilarity", group: "post", label: "跨条带合并相似度", type: "number",
    default: 0.85, min: 0.5, max: 1, step: 0.01,
    help: "相邻且文本相似度≥该值的条带合并为一条字幕。调低→合并更激进（可能把两句并成一句）；调高→更保守（同一句可能拆成多条）。",
  },
  {
    key: "minGapS", group: "post", label: "最小衔接间隔(s)", type: "number",
    default: 0.3, min: 0, max: 2, step: 0.05,
    help: "两条字幕间隔小于该值时前一条延长到下一条开始，避免闪烁。调大→字幕更连贯；调小→更贴近真实间隔。",
  },
  {
    key: "normalizePunctuation", group: "post", label: "标点规范化", type: "bool",
    default: true,
    help: "折叠重复标点（如 !!! → !）。不影响识别本身，仅清理输出。",
  },
  // ---- 调试 ----
  {
    key: "debugMode", group: "debug", label: "调试模式（保留中间文件与日志）", type: "bool",
    default: false,
    help: "关闭（默认）：不在硬盘产生中间图像和任务日志，仅保留 manifest 等几 KB 状态文件，任务结束后目录很小。开启：把每一帧原帧、掩码、条带、网格 PNG 和 run.log 等全部写入任务工作目录，便于排查问题，但会占用数百 MB 到数 GB 磁盘。",
  },
];

export const GROUPS = [
  { id: "hardware", label: "硬件加速" },
  { id: "recognition", label: "识别精度与速度" },
  { id: "detection", label: "字幕检测" },
  { id: "strip", label: "条带与去重" },
  { id: "post", label: "后处理" },
  { id: "debug", label: "调试" },
];

export function defaultSettings() {
  const s = {};
  for (const d of SETTING_DEFS) s[d.key] = d.default;
  return s;
}

export function loadSettings() {
  try {
    const raw = localStorage.getItem(SETTINGS_KEY);
    if (!raw) return defaultSettings();
    return { ...defaultSettings(), ...JSON.parse(raw) };
  } catch {
    return defaultSettings();
  }
}

export function saveSettings(s) {
  try { localStorage.setItem(SETTINGS_KEY, JSON.stringify(s)); } catch { /* 忽略存储失败 */ }
}

// 组装 start_extract 的 settings 参数：null（模型默认）项不传，
// 让后端用 inference.yml 自带值。
export function toSettingsArg(s) {
  const arg = {};
  for (const d of SETTING_DEFS) {
    const v = s[d.key];
    if (v === null || v === undefined) continue;
    if (d.key === "decodeDevice") {
      // 设置值 → 配置字段：cpu / gpu（默认首卡）/ GPU 名称
      const dev = String(v);
      if (dev === "cpu") { arg.decodeMode = "cpu"; arg.decodeGpuName = ""; }
      else if (dev === "gpu") { arg.decodeMode = "gpu"; arg.decodeGpuName = ""; }
      else { arg.decodeMode = "gpu"; arg.decodeGpuName = dev; }
      continue;
    }
    arg[d.key] = v;
  }
  return arg;
}
