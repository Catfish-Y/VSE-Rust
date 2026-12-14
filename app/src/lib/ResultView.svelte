<script>
  import { invoke } from "@tauri-apps/api/core";

  let { taskId } = $props();
  let srt = $state("");
  let loaded = $state(false);
  let loadErr = $state("");

  $effect(() => {
    if (!taskId) return;
    loaded = false;
    loadErr = "";
    invoke("read_output", { taskId, file: "subtitles.srt" })
      .then((t) => { srt = t; loaded = true; })
      .catch((e) => { loadErr = String(e); loaded = true; });
  });

  async function openDir() {
    try { await invoke("open_output_dir", { taskId }); } catch (e) { loadErr = String(e); }
  }

  async function copySrt() {
    try { await navigator.clipboard.writeText(srt); } catch (e) { loadErr = String(e); }
  }

  let lineCount = $derived(srt ? srt.trim().split(/\n\s*\n/).filter(Boolean).length : 0);
</script>

<div class="panel">
  <div class="head">
    <h3>结果 <span class="muted">{loaded && !loadErr ? `${lineCount} 条` : ""}</span></h3>
    <div class="actions">
      <button class="secondary" onclick={copySrt} disabled={!srt}>复制 SRT</button>
      <button class="secondary" onclick={openDir}>打开目录</button>
    </div>
  </div>
  {#if loadErr}
    <div class="err">{loadErr}</div>
  {:else if !loaded}
    <div class="muted">读取中…</div>
  {:else if !srt.trim()}
    <div class="warn">输出为空（未检测到字幕）</div>
  {:else}
    <pre class="srt">{srt}</pre>
  {/if}
</div>

<style>
  .head { display: flex; justify-content: space-between; align-items: center; margin-bottom: 8px; }
  h3 { font-size: 14px; font-weight: 500; }
  .actions { display: flex; gap: 8px; }
  .actions button { padding: 5px 10px; font-size: 12px; }
  .srt {
    background: var(--panel2); border-radius: 8px; padding: 10px;
    max-height: 300px; overflow-y: auto; font-size: 12px;
    font-family: Consolas, monospace; white-space: pre-wrap; word-break: break-all;
  }
</style>
