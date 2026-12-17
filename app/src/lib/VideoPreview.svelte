<script>
  import { invoke, convertFileSrc } from "@tauri-apps/api/core";

  let {
    videoPath, probe, roi = $bindable(null), probing,
    previewSrc = null, seekRequest = null, onSeekHandled = null, decodeDevice = null,
  } = $props();

  // ---- 播放状态 ----
  let videoEl = $state(null);
  let imgEl = $state(null);
  let mode = $state("video");        // video = 原生播放；frames = ffmpeg 抽帧降级
  let playing = $state(false);
  let curT = $state(0);
  let duration = $derived(probe?.duration ?? 0);
  let frameSrc = $state(null);
  let frameTimer = null;
  let frameBusy = false;
  let loadErr = $state("");

  // 视频源变化：重置播放器
  $effect(() => {
    videoPath; probe;
    playing = false;
    curT = 0;
    frameSrc = previewSrc; // 探测首帧立即可见，无需等视频加载
    loadErr = "";
    mode = "video";
    videoReady = false;
    stopFrameLoop();
  });

  // 外部跳转请求（结果列表点击）
  $effect(() => {
    if (seekRequest != null) {
      seekTo(seekRequest);
      pause();
      onSeekHandled?.();
    }
  });

  const src = $derived(videoPath ? convertFileSrc(videoPath) : "");

  function fmt(t) {
    if (!isFinite(t)) return "00:00.0";
    const m = Math.floor(t / 60);
    const s = t - m * 60;
    return `${String(m).padStart(2, "0")}:${s.toFixed(1).padStart(4, "0")}`;
  }

  function pause() {
    playing = false;
    if (mode === "video") videoEl?.pause();
    stopFrameLoop();
  }

  // 原生播放真正开始时隐藏降级 img（由事件驱动，避免 effect 写状态的循环）
  let videoReady = $state(false);
  function onVideoPlaying() { videoReady = true; }

  async function play() {
    if (!probe) return;
    playing = true;
    if (mode === "video") {
      try {
        await videoEl.play();
        // play() 成功但 3s 内无画面推进（编码不支持的静默失败）→ 抽帧降级
        setTimeout(() => {
          if (playing && mode === "video" && !videoReady) fallbackToFrames();
        }, 3000);
      } catch { fallbackToFrames(); }
    } else {
      startFrameLoop();
    }
  }

  function togglePlay() { playing ? pause() : play(); }

  function onVideoError() {
    if (mode === "video") fallbackToFrames();
  }

  // WebView2 不支持该容器/编码 → ffmpeg 抽帧轮播（约 4fps，可暂停/跳转/逐帧）
  function fallbackToFrames() {
    mode = "frames";
    loadErr = "";
    refreshFrame(curT);
    if (playing) startFrameLoop();
  }

  function stopFrameLoop() {
    if (frameTimer) { clearInterval(frameTimer); frameTimer = null; }
  }

  function startFrameLoop() {
    stopFrameLoop();
    frameTimer = setInterval(() => {
      if (!playing || frameBusy) return;
      const next = curT + 0.25;
      if (next >= duration) { pause(); return; }
      curT = next;
      refreshFrame(next);
    }, 250);
  }

  async function refreshFrame(t) {
    if (frameBusy || !videoPath) return;
    frameBusy = true;
    try {
      const b64 = await invoke("video_frame", {
        video: videoPath, t, width: 960, decodeDevice,
      });
      frameSrc = `data:image/jpeg;base64,${b64}`;
    } catch (e) {
      loadErr = String(e);
    } finally {
      frameBusy = false;
    }
  }

  function seekTo(t) {
    curT = Math.max(0, Math.min(t, duration));
    if (mode === "video" && videoEl) {
      videoEl.currentTime = curT;
      // 视频尚未成功加载过（无画面）时同步抽一帧兜底
      if (!videoReady) refreshFrame(curT);
    } else {
      refreshFrame(curT);
    }
  }

  function onScrub(ev) { seekTo(parseFloat(ev.target.value)); }
  function step(delta) { pause(); seekTo(curT + delta); }
  function onTimeUpdate() { if (mode === "video" && videoEl) curT = videoEl.currentTime; }
  function onEnded() { playing = false; }

  function onKey(ev) {
    if (!probe) return;
    if (ev.code === "Space") { ev.preventDefault(); togglePlay(); }
    else if (ev.code === "ArrowLeft") { ev.preventDefault(); step(ev.shiftKey ? -5 : -1 / (probe.fps || 25)); }
    else if (ev.code === "ArrowRight") { ev.preventDefault(); step(ev.shiftKey ? 5 : 1 / (probe.fps || 25)); }
  }

  // ---- ROI 框选（暂停时可用；播放中禁止，避免误框） ----
  let dragging = $state(false);
  let dragStart = $state(null);

  function stageEl() {
    if (mode === "video" && videoReady && videoEl) return videoEl;
    return imgEl ?? videoEl;
  }

  function toVideo(clientX, clientY) {
    const el = stageEl();
    if (!el) return { x: 0, y: 0 };
    const rect = el.getBoundingClientRect();
    const sx = probe.width / rect.width;
    const sy = probe.height / rect.height;
    return {
      x: Math.max(0, Math.min(probe.width, Math.round((clientX - rect.left) * sx))),
      y: Math.max(0, Math.min(probe.height, Math.round((clientY - rect.top) * sy))),
    };
  }

  function onDown(ev) {
    if (!probe || playing) return;
    dragging = true;
    dragStart = toVideo(ev.clientX, ev.clientY);
    ev.currentTarget.setPointerCapture?.(ev.pointerId);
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

  let overlayStyle = $derived(
    roi && probe
      ? `left:${(roi.x / probe.width) * 100}%;top:${(roi.y / probe.height) * 100}%;width:${(roi.width / probe.width) * 100}%;height:${(roi.height / probe.height) * 100}%`
      : ""
  );

  function clearRoi() { roi = null; }
  function useCandidate(c) { pause(); roi = { ...c }; }
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_static_element_interactions -->
<div class="panel picker" role="group" aria-label="预览播放器" tabindex="0" onkeydown={onKey}>
  <div class="head">
    <h3>预览与字幕区域框选</h3>
    {#if roi}
      <span class="muted roi-info">
        x:{roi.x} y:{roi.y} {roi.width}×{roi.height}
        <button class="link" onclick={clearRoi}>清除</button>
      </span>
    {:else}
      <span class="muted hint">暂停后在画面上拖动框选字幕带；不框选则自动定位</span>
    {/if}
  </div>

  <div class="stage">
    {#if probing}
      <div class="placeholder">正在解析视频…</div>
    {:else if probe}
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div
        class="media-wrap"
        role="application"
        aria-label="视频预览与字幕区域框选"
        onpointerdown={onDown}
        onpointermove={onMove}
        onpointerup={onUp}
        onpointercancel={onUp}
      >
        {#if mode === "video"}
          <video
            bind:this={videoEl}
            {src}
            preload="auto"
            muted
            playsinline
            class:hidden={!videoReady && frameSrc}
            onplaying={onVideoPlaying}
            ontimeupdate={onTimeUpdate}
            onended={onEnded}
            onerror={onVideoError}
          ></video>
          {#if !videoReady && frameSrc}
            <img bind:this={imgEl} src={frameSrc} alt="视频预览帧" draggable="false" />
          {/if}
        {:else if frameSrc}
          <img bind:this={imgEl} src={frameSrc} alt="视频帧" draggable="false" />
        {:else}
          <div class="placeholder">加载帧…</div>
        {/if}
        {#if roi}<div class="roi-box" style={overlayStyle}></div>{/if}
        {#if playing}<div class="playing-tip">播放中 · 暂停后可框选</div>{/if}
      </div>
    {:else}
      <div class="placeholder">将视频文件拖到此处，或点击右上角「选择视频」</div>
    {/if}
  </div>

  {#if probe}
    <div class="controls">
      <button class="ctl" onclick={togglePlay} title="播放/暂停（空格）">
        {playing ? "⏸" : "▶"}
      </button>
      <button class="ctl" onclick={() => step(-1 / (probe.fps || 25))} title="上一帧（←）">⏮</button>
      <button class="ctl" onclick={() => step(1 / (probe.fps || 25))} title="下一帧（→）">⏭</button>
      <input
        class="seek" type="range" min="0" max={duration} step="0.05"
        value={curT} oninput={onScrub}
      />
      <span class="time muted">{fmt(curT)} / {fmt(duration)}</span>
    </div>
    <div class="meta muted">
      {probe.width}×{probe.height} · {probe.fps.toFixed(2)} fps
      {#if mode === "frames"}· 兼容抽帧模式（约4fps）{/if}
      {#if probe.roi_candidates.length > 0}
        · 自动候选：
        {#each probe.roi_candidates.slice(0, 3) as c, i}
          <button class="link" onclick={() => useCandidate(c)}>候选{i + 1}</button>
        {/each}
      {/if}
      <span class="kbd-hint">空格播放 · ←/→逐帧 · Shift+←/→±5s</span>
    </div>
    {#if loadErr}<div class="err small">{loadErr}</div>{/if}
  {/if}
</div>

<style>
  .picker { display: flex; flex-direction: column; gap: 10px; outline: none; }
  .picker:focus-visible { border-color: var(--accent); }
  .head { display: flex; justify-content: space-between; align-items: center; gap: 10px; }
  h3 { font-size: 14px; font-weight: 500; }
  .hint { font-size: 12px; }
  .roi-info { font-size: 12px; display: flex; gap: 8px; align-items: center; }
  .link { background: none; color: var(--accent2); padding: 0 4px; font-size: 12px; }
  .stage {
    background: #000; border-radius: 8px; min-height: 300px;
    display: flex; align-items: center; justify-content: center; overflow: hidden;
  }
  .placeholder { color: var(--muted); padding: 60px 0; }
  .media-wrap { position: relative; width: 100%; user-select: none; touch-action: none; }
  video, img { width: 100%; display: block; cursor: crosshair; }
  video.hidden { display: none; }
  .roi-box {
    position: absolute; border: 2px solid var(--accent2);
    background: rgba(59, 130, 246, 0.18); pointer-events: none;
  }
  .playing-tip {
    position: absolute; top: 8px; right: 8px; font-size: 11px;
    background: rgba(0,0,0,0.55); color: #fff; padding: 2px 8px; border-radius: 4px;
    pointer-events: none;
  }
  .controls { display: flex; align-items: center; gap: 8px; }
  .ctl {
    background: var(--panel2); border: 1px solid var(--border);
    padding: 4px 10px; font-size: 13px; line-height: 1;
  }
  .seek { flex: 1; accent-color: var(--accent); padding: 0; }
  .time { font-size: 12px; font-variant-numeric: tabular-nums; white-space: nowrap; }
  .meta { font-size: 12px; display: flex; align-items: center; gap: 4px; flex-wrap: wrap; }
  .kbd-hint { margin-left: auto; opacity: 0.7; }
  .small { font-size: 12px; }
</style>
