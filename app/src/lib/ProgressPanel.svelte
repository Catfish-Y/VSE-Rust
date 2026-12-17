<script>
  let { manifest, STAGES, STAGE_NAMES } = $props();

  function stageState(s) {
    return manifest?.stages?.[s] ?? { status: "pending" };
  }

  let overall = $derived.by(() => {
    if (!manifest?.stages) return 0;
    let sum = 0;
    for (const s of STAGES) {
      const st = manifest.stages[s];
      if (!st) continue;
      if (st.status === "done" || st.status === "skipped") sum += 1;
      else if (st.status === "running") sum += st.progress ?? 0;
      else if (st.status === "failed") sum += st.progress ?? 0;
    }
    return sum / STAGES.length;
  });
</script>

<div class="panel">
  <h3>进度</h3>
  {#if !manifest}
    <div class="muted empty">尚未开始</div>
  {:else}
    <div class="bar"><div class="fill" style="width:{(overall * 100).toFixed(1)}%"></div></div>
    <div class="stages">
      {#each STAGES as s}
        {@const st = stageState(s)}
        <div class="stage-row">
          <span class="dot {st.status}"></span>
          <span class="name">{s} {STAGE_NAMES[s]}</span>
          <span class="status muted">
            {#if st.status === "running"}
              {((st.progress ?? 0) * 100).toFixed(0)}%
            {:else if st.status === "done"}
              {st.elapsed_ms != null ? `${(st.elapsed_ms / 1000).toFixed(1)}s` : "完成"}
            {:else if st.status === "skipped"}
              跳过
            {:else if st.status === "failed"}
              <span class="err">{st.error && st.error.includes("终止") ? "已终止" : "失败"}</span>
            {:else}
              等待
            {/if}
          </span>
        </div>
      {/each}
    </div>
    {#if manifest.warnings?.length}
      <details class="warnings">
        <summary class="warn">告警 {manifest.warnings.length} 条</summary>
        <ul>
          {#each manifest.warnings as w}<li>{w}</li>{/each}
        </ul>
      </details>
    {/if}
    {#if manifest.status === "failed"}
      <div class="err failed-box">任务失败，详见工作目录 logs/run.log</div>
    {:else if manifest.status === "cancelled"}
      <div class="warn failed-box">任务已终止；已完成阶段的缓存已保留</div>
    {/if}
  {/if}
</div>

<style>
  h3 { font-size: 14px; font-weight: 500; margin-bottom: 8px; }
  .empty { font-size: 13px; }
  .bar { height: 8px; background: var(--panel2); border-radius: 4px; overflow: hidden; margin-bottom: 10px; }
  .fill { height: 100%; background: var(--accent); transition: width 0.4s; }
  .stages { display: flex; flex-direction: column; gap: 6px; }
  .stage-row { display: flex; align-items: center; gap: 8px; font-size: 13px; }
  .name { flex: 1; }
  .status { font-size: 12px; }
  .dot { width: 9px; height: 9px; border-radius: 50%; background: var(--border); }
  .dot.running { background: var(--accent2); }
  .dot.done { background: var(--ok); }
  .dot.failed { background: var(--err); }
  .dot.skipped { background: var(--muted); }
  .warnings { margin-top: 10px; font-size: 12px; }
  .warnings ul { margin: 6px 0 0 18px; color: var(--muted); }
  .failed-box { margin-top: 10px; font-size: 13px; }
</style>
