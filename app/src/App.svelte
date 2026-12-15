<script>
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { open } from "@tauri-apps/plugin-dialog";
  import VideoPreview from "./lib/VideoPreview.svelte";
  import ProgressPanel from "./lib/ProgressPanel.svelte";
  import ResultView from "./lib/ResultView.svelte";
  import SettingsModal from "./lib/SettingsModal.svelte";
  import { loadSettings, toSettingsArg } from "./lib/settings.js";

  let videoPath = $state("");
  let probe = $state(null);
  let probing = $state(false);
  let roi = $state(null);
  let runtime = $state("onnx");
  let endpoint = $state("http://127.0.0.1:8080/v1/chat/completions");
  let serverBin = $state("");
  let modelPath = $state("");
  let mmprojPath = $state("");
  let onnxModelDir = $state("");
  let onnxTier = $state("small");
  let taskId = $state("");
  let manifest = $state(null);
  let errorMsg = $state("");
  let busy = $state(false);

  let settings = $state(loadSettings());
  let settingsOpen = $state(false);
  let seekRequest = $state(null);

  const STAGES = ["M0", "M1", "M2", "M3", "M4", "M5", "M6"];
  const STAGE_NAMES = {
    M0: "预检", M1: "字幕检测", M2: "条带构建", M3: "网格编排",
    M4: "识别", M5: "后处理", M6: "输出",
  };

  $effect(() => {
    const un = listen("task-progress", (ev) => {
      if (ev.payload.task_id === taskId) {
        manifest = ev.payload.manifest;
        if (manifest.status === "done" || manifest.status === "failed") busy = false;
      }
    });
    return () => { un.then((f) => f()); };
  });

  async function pickVideo() {
    const sel = await open({
      multiple: false,
      filters: [{ name: "视频", extensions: ["mp4", "mkv", "avi", "mov", "flv", "ts", "webm"] }],
    });
    if (sel) {
      videoPath = sel;
      probe = null;
      roi = null;
      manifest = null;
      taskId = "";
      errorMsg = "";
      await doProbe();
    }
  }

  async function doProbe() {
    probing = true;
    errorMsg = "";
    try {
      probe = await invoke("probe_video", { video: videoPath });
      if (probe.roi_candidates.length > 0) roi = probe.roi_candidates[0];
    } catch (e) {
      errorMsg = String(e);
    } finally {
      probing = false;
    }
  }

  async function pickFile(target) {
    const sel = await open({ multiple: false });
    if (!sel) return;
    if (target === "server") serverBin = sel;
    if (target === "model") modelPath = sel;
    if (target === "mmproj") mmprojPath = sel;
  }

  async function startExtract() {
    busy = true;
    errorMsg = "";
    manifest = null;
    try {
      const id = await invoke("start_extract", {
        video: videoPath,
        roi: roi,
        runtime,
        endpoint: runtime === "openai" ? endpoint : null,
        serverBin: runtime === "llama-server" ? serverBin : null,
        modelPath: runtime === "llama-server" ? modelPath : null,
        mmprojPath: runtime === "llama-server" && mmprojPath ? mmprojPath : null,
        onnxModelDir: runtime === "onnx" && onnxModelDir ? onnxModelDir : null,
        onnxTier: runtime === "onnx" ? onnxTier : null,
        settings: runtime === "onnx" ? toSettingsArg(settings) : null,
      });
      taskId = id;
      // 立即拉一次状态，避免首个事件到达前界面空白
      try { manifest = await invoke("task_status", { taskId: id }); } catch { /* manifest 尚未生成 */ }
    } catch (e) {
      errorMsg = String(e);
      busy = false;
    }
  }

  // 显示显卡名称而非序号（序号对用户无意义，且换驱动会变）
  let deviceLabel = $derived(
    settings.onnxDevice === "cpu" ? "CPU"
      : settings.onnxDevice === "gpu"
        ? (settings.onnxGpuName ? `GPU · ${settings.onnxGpuName}` : "GPU（自动选卡）")
      : "自动 GPU"
  );

  let canStart = $derived(
    videoPath && probe && !busy &&
    (runtime === "onnx" ? true
      : runtime === "openai" ? endpoint.length > 0
      : serverBin.length > 0 && modelPath.length > 0)
  );
</script>

<header>
  <div class="brand">
    <span class="logo">HSE</span>
    <span>视频硬字幕提取</span>
    <span class="muted ver">v0.2.0 · Rust · 离线</span>
  </div>
  <div class="head-actions">
    <button class="secondary" onclick={() => (settingsOpen = true)}>⚙ 设置</button>
    <button onclick={pickVideo}>选择视频</button>
  </div>
</header>

<main>
  <section class="left">
    <VideoPreview
      {videoPath}
      {probe}
      previewSrc={probe ? `data:image/jpeg;base64,${probe.preview_jpeg}` : null}
      bind:roi
      {probing}
      {seekRequest}
      onSeekHandled={() => (seekRequest = null)}
    />
    {#if errorMsg}<div class="panel err-box">{errorMsg}</div>{/if}
    {#if probe?.has_soft_sub}
      <div class="panel warn">检测到软字幕轨，开始后将直接导出，不进入硬字幕流程。</div>
    {/if}
  </section>

  <aside class="right">
    <div class="panel">
      <h3>识别引擎</h3>
      <label>运行时</label>
      <select bind:value={runtime}>
        <option value="onnx">快速档（PP-OCRv6 本地 OCR，随包模型）</option>
        <option value="llama-server">质量档（本地 VLM，llama-server 常驻）</option>
        <option value="openai">OpenAI 兼容 API（vLLM / Ollama）</option>
      </select>
      {#if runtime === "onnx"}
        <label>模型档位</label>
        <select bind:value={onnxTier}>
          <option value="tiny">Tiny（极速，6MB，随包）</option>
          <option value="small">Small（均衡，30MB，随包·推荐）</option>
          <option value="medium">Medium（精准，132MB，随包）</option>
        </select>
        <div class="quick-row muted">
          <span>设备：{deviceLabel}</span>
          <button class="link" onclick={() => (settingsOpen = true)}>更多参数 → 设置</button>
        </div>
        <label>模型目录（可选，缺省用随包 models/）</label>
        <input bind:value={onnxModelDir} placeholder="留空使用程序目录 models/" />
        <p class="muted" style="font-size:12px;margin-top:6px">
          逐条带 OCR，无需外部服务。三档模型均已随包，开箱即用；
          档位越高越准但越慢，一般字幕用 Small 即可。
        </p>
      {:else if runtime === "llama-server"}
        <label>llama-server 可执行文件</label>
        <div class="row">
          <input bind:value={serverBin} placeholder="llama-server.exe 路径" />
          <button class="secondary" onclick={() => pickFile("server")}>浏览</button>
        </div>
        <label>GGUF 模型（GLM-OCR Q4）</label>
        <div class="row">
          <input bind:value={modelPath} placeholder="模型 .gguf 路径" />
          <button class="secondary" onclick={() => pickFile("model")}>浏览</button>
        </div>
        <label>mmproj 投影文件（可选）</label>
        <div class="row">
          <input bind:value={mmprojPath} placeholder="mmproj .gguf 路径" />
          <button class="secondary" onclick={() => pickFile("mmproj")}>浏览</button>
        </div>
      {:else}
        <label>API 端点</label>
        <input bind:value={endpoint} placeholder="http://127.0.0.1:8000/v1/chat/completions" />
      {/if}
      <div class="start-row">
        <button disabled={!canStart} onclick={startExtract}>
          {busy ? "处理中…" : "开始提取"}
        </button>
      </div>
    </div>

    <ProgressPanel {manifest} {STAGES} {STAGE_NAMES} />
    {#if manifest?.status === "done"}
      <ResultView {taskId} onSeek={(t) => (seekRequest = t)} />
    {/if}
  </aside>
</main>

<SettingsModal bind:open={settingsOpen} bind:settings />

<style>
  header {
    display: flex; align-items: center; justify-content: space-between;
    padding: 12px 18px; border-bottom: 1px solid var(--border);
    background: var(--panel);
  }
  .brand { display: flex; align-items: center; gap: 10px; font-size: 16px; }
  .logo {
    background: var(--accent); color: #fff; font-weight: 600;
    border-radius: 6px; padding: 3px 8px; font-size: 13px;
  }
  .ver { font-size: 12px; }
  .head-actions { display: flex; gap: 8px; }
  main { flex: 1; display: flex; gap: 14px; padding: 14px 18px; overflow: hidden; }
  .left { flex: 1.4; display: flex; flex-direction: column; gap: 12px; overflow-y: auto; }
  .right { flex: 1; display: flex; flex-direction: column; gap: 12px; overflow-y: auto; min-width: 360px; }
  h3 { font-size: 14px; font-weight: 500; margin-bottom: 4px; }
  .row { display: flex; gap: 8px; }
  .row input { flex: 1; }
  .quick-row {
    display: flex; justify-content: space-between; align-items: center;
    font-size: 12px; margin-top: 8px;
  }
  .link { background: none; color: var(--accent2); padding: 0; font-size: 12px; }
  .start-row { margin-top: 16px; }
  .start-row button { width: 100%; padding: 10px; }
  .err-box { color: var(--err); border-color: var(--err); }
</style>
