<script>
  import { invoke } from "@tauri-apps/api/core";

  let { taskId, onSeek = null } = $props();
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

  // 解析 SRT 为条目列表（点击跳转预览）
  let entries = $derived.by(() => {
    if (!srt.trim()) return [];
    const out = [];
    for (const block of srt.trim().split(/\n\s*\n/)) {
      const lines = block.split(/\r?\n/);
      if (lines.length < 2) continue;
      const m = lines[1].match(/(\d+):(\d+):(\d+)[,.](\d+)\s*-->\s*(\d+):(\d+):(\d+)[,.](\d+)/);
      if (!m) continue;
      const sec = (h, mi, s, ms) => +h * 3600 + +mi * 60 + +s + +ms / 1000;
      out.push({
        t: sec(m[1], m[2], m[3], m[4]),
        end: sec(m[5], m[6], m[7], m[8]),
        text: lines.slice(2).join(" "),
      });
    }
    return out;
  });

  function fmt(t) {
    const m = Math.floor(t / 60);
    const s = (t - m * 60).toFixed(1).padStart(4, "0");
    return `${String(m).padStart(2, "0")}:${s}`;
  }

  let lineCount = $derived(entries.length);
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
    {#if onSeek}
      <p class="muted tip">点击任意条目跳转到预览对应时间，可核对画面与字幕。</p>
      <div class="entries">
        {#each entries as e, i}
          <button class="entry" onclick={() => onSeek(e.t)} title="跳转到 {fmt(e.t)}">
            <span class="t muted">{fmt(e.t)}</span>
            <span class="txt">{e.text}</span>
          </button>
        {/each}
      </div>
    {/if}
    <details class="raw">
      <summary class="muted">查看原始 SRT</summary>
      <pre class="srt">{srt}</pre>
    </details>
  {/if}
</div>

<style>
  .head { display: flex; justify-content: space-between; align-items: center; margin-bottom: 8px; }
  h3 { font-size: 14px; font-weight: 500; }
  .actions { display: flex; gap: 8px; }
  .actions button { padding: 5px 10px; font-size: 12px; }
  .tip { font-size: 12px; margin-bottom: 6px; }
  .entries {
    display: flex; flex-direction: column; gap: 2px;
    max-height: 260px; overflow-y: auto;
  }
  .entry {
    display: flex; gap: 8px; align-items: baseline; text-align: left;
    background: none; color: var(--text); padding: 4px 6px; border-radius: 6px;
    font-size: 12px; line-height: 1.5;
  }
  .entry:hover { background: var(--panel2); }
  .t { font-variant-numeric: tabular-nums; white-space: nowrap; font-size: 11px; }
  .txt { word-break: break-all; }
  .raw { margin-top: 8px; font-size: 12px; }
  .srt {
    background: var(--panel2); border-radius: 8px; padding: 10px; margin-top: 6px;
    max-height: 300px; overflow-y: auto; font-size: 12px;
    font-family: Consolas, monospace; white-space: pre-wrap; word-break: break-all;
  }
</style>
