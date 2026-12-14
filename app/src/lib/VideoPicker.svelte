<script>
  let { probe, previewSrc, roi = $bindable(null), probing } = $props();

  let imgEl = $state(null);
  let dragging = $state(false);
  let dragStart = $state(null);

  // 显示坐标 → 原始视频坐标
  function toVideo(clientX, clientY) {
    const rect = imgEl.getBoundingClientRect();
    const sx = probe.width / rect.width;
    const sy = probe.height / rect.height;
    return {
      x: Math.max(0, Math.round((clientX - rect.left) * sx)),
      y: Math.max(0, Math.round((clientY - rect.top) * sy)),
    };
  }

  function onDown(ev) {
    if (!probe) return;
    dragging = true;
    dragStart = toVideo(ev.clientX, ev.clientY);
    ev.preventDefault();
  }

  function onMove(ev) {
    if (!dragging || !dragStart) return;
    const cur = toVideo(ev.clientX, ev.clientY);
    const x = Math.min(dragStart.x, cur.x);
    const y = Math.min(dragStart.y, cur.y);
    roi = {
      x, y,
      width: Math.min(Math.abs(cur.x - dragStart.x), probe.width - x),
      height: Math.min(Math.abs(cur.y - dragStart.y), probe.height - y),
    };
  }

  function onUp() {
    dragging = false;
    dragStart = null;
    if (roi && (roi.width < 8 || roi.height < 8)) roi = null;
  }

  // ROI 覆盖层样式（百分比定位，随图片缩放）
  let overlayStyle = $derived(
    roi && probe
      ? `left:${(roi.x / probe.width) * 100}%;top:${(roi.y / probe.height) * 100}%;width:${(roi.width / probe.width) * 100}%;height:${(roi.height / probe.height) * 100}%`
      : ""
  );

  function clearRoi() { roi = null; }
</script>

<div class="panel picker">
  <div class="head">
    <h3>字幕区域框选</h3>
    {#if roi}
      <span class="muted roi-info">
        x:{roi.x} y:{roi.y} {roi.width}×{roi.height}
        <button class="link" onclick={clearRoi}>清除</button>
      </span>
    {:else}
      <span class="muted">在预览图上拖动鼠标框选字幕带；不框选则自动定位</span>
    {/if}
  </div>

  <div class="stage">
    {#if probing}
      <div class="placeholder">正在解析视频…</div>
    {:else if previewSrc}
      <div class="img-wrap">
        <img
          bind:this={imgEl}
          src={previewSrc}
          alt="视频预览帧"
          draggable="false"
          onpointerdown={onDown}
          onpointermove={onMove}
          onpointerup={onUp}
          onpointerleave={onUp}
        />
        {#if roi}<div class="roi-box" style={overlayStyle}></div>{/if}
      </div>
    {:else}
      <div class="placeholder">请先选择视频文件</div>
    {/if}
  </div>

  {#if probe}
    <div class="meta muted">
      {probe.width}×{probe.height} · {probe.fps.toFixed(2)} fps · {probe.duration.toFixed(1)} s
      {#if probe.roi_candidates.length > 0}
        · 自动候选 {probe.roi_candidates.length} 个
      {/if}
    </div>
  {/if}
</div>

<style>
  .picker { display: flex; flex-direction: column; gap: 10px; }
  .head { display: flex; justify-content: space-between; align-items: center; gap: 10px; }
  h3 { font-size: 14px; font-weight: 500; }
  .roi-info { font-size: 12px; display: flex; gap: 8px; align-items: center; }
  .link { background: none; color: var(--accent2); padding: 0; font-size: 12px; }
  .stage {
    background: #000; border-radius: 8px; min-height: 300px;
    display: flex; align-items: center; justify-content: center; overflow: hidden;
  }
  .placeholder { color: var(--muted); padding: 60px 0; }
  .img-wrap { position: relative; width: 100%; user-select: none; }
  img { width: 100%; display: block; cursor: crosshair; }
  .roi-box {
    position: absolute; border: 2px solid var(--accent2);
    background: rgba(59, 130, 246, 0.18); pointer-events: none;
  }
  .meta { font-size: 12px; }
</style>
