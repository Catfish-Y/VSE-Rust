<script>
  import { invoke } from "@tauri-apps/api/core";
  import { SETTING_DEFS, GROUPS, defaultSettings, saveSettings } from "./settings.js";

  let { open = $bindable(false), settings = $bindable({}), onCacheCleared = null } = $props();

  let activeGroup = $state("hardware");
  let backendDefaults = $state(null);
  let savedTip = $state(false);
  // 清除应用缓存（历史任务存储）：二次确认 + 执行状态
  let clearing = $state(false);
  let confirmClear = $state(false);
  let cacheMsg = $state("");
  let cacheErr = $state("");
  // 显卡列表：null=未加载，[]=枚举失败或无可用显卡
  let gpus = $state(null);
  let gpuErr = $state("");

  $effect(() => {
    if (open && !backendDefaults) {
      invoke("default_settings")
        .then((d) => { backendDefaults = d; })
        .catch(() => { backendDefaults = {}; });
    }
  });

  // 打开设置时向后端枚举本机显卡（DXGI 顺序，与 DirectML device_id 同源）
  $effect(() => {
    if (open && gpus === null) {
      invoke("list_gpus")
        .then((list) => { gpus = Array.isArray(list) ? list : []; })
        .catch((e) => { gpus = []; gpuErr = String(e); });
    }
  });

  function gpuLabel(g) {
    // 只展示人类可读的名称 + 显存，不暴露 UID/LUID/设备编码
    const vram = g.vram_mb > 0 ? `（${Math.round(g.vram_mb / 1024 * 10) / 10} GB 显存）` : "";
    return `${g.name}${vram}${g.software ? "（软件适配器，很慢）" : ""}`;
  }

  // 已保存的显卡名在当前机器上不存在（换了机器/驱动改名）时给出提示
  let gpuMissing = $derived.by(() => {
    const cur = settings.onnxGpuName;
    if (!cur || !gpus || gpus.length === 0) return false;
    return !gpus.some((g) => g.name.toLowerCase() === String(cur).toLowerCase());
  });

  // 视频解码可用的 GPU：排除软件适配器（WARP/Microsoft Basic Render Driver）
  let hwGpus = $derived((gpus ?? []).filter((g) => !g.software));

  // 解码方式选中的 GPU 名称在本机不存在时提示（启动时会回退 CPU）
  let decodeMissing = $derived.by(() => {
    const cur = settings.decodeDevice;
    if (!cur || cur === "cpu" || cur === "gpu" || !gpus || gpus.length === 0) return false;
    return !hwGpus.some((g) => g.name.toLowerCase() === String(cur).toLowerCase());
  });

  function defValue(d) {
    // 后端默认值优先（与 Rust 同源），失败回退前端定义
    if (backendDefaults && d.key in backendDefaults) return backendDefaults[d.key];
    return d.default;
  }

  function isModified(d) {
    const cur = settings[d.key];
    const def = defValue(d);
    return cur !== def && !(cur == null && def == null);
  }

  function resetOne(d) { settings[d.key] = defValue(d); persist(); }

  function resetAll() {
    const defs = backendDefaults ? { ...defaultSettings(), ...backendDefaults } : defaultSettings();
    settings = { ...defs };
    persist();
  }

  function persist() {
    saveSettings(settings);
    savedTip = true;
    setTimeout(() => (savedTip = false), 1200);
  }

  function onNumber(d, ev) {
    const raw = ev.target.value;
    if (d.nullable && raw === "") { settings[d.key] = null; persist(); return; }
    const v = parseFloat(raw);
    if (isFinite(v)) { settings[d.key] = v; persist(); }
  }

  function close() { open = false; }

  // 清除应用缓存：删除 app_data_dir/tasks 下全部历史任务目录（后端拒绝运行中的任务）
  async function doClearCache() {
    confirmClear = false;
    clearing = true;
    cacheMsg = "";
    cacheErr = "";
    try {
      const res = await invoke("clear_cache");
      const n = res?.removedTasks ?? res?.removed_tasks ?? 0;
      cacheMsg = `已清除 ${n} 个历史任务`;
      onCacheCleared?.(n);
    } catch (e) {
      cacheErr = String(e);
    } finally {
      clearing = false;
    }
  }

  let modifiedCount = $derived(SETTING_DEFS.filter(isModified).length);
</script>

{#if open}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="backdrop" onclick={close} onkeydown={(e) => e.key === "Escape" && close()}>
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div class="modal" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.key === "Escape" && close()}>
      <div class="modal-head">
        <h3>设置</h3>
        <div class="head-actions">
          {#if savedTip}<span class="ok saved">已保存</span>{/if}
          <button class="secondary" onclick={resetAll}>全部恢复默认</button>
          <button class="secondary" onclick={close}>关闭</button>
        </div>
      </div>

      <div class="modal-body">
        <nav class="groups">
          {#each GROUPS as g}
            {@const n = SETTING_DEFS.filter((d) => d.group === g.id && isModified(d)).length}
            <button
              class="group-btn" class:active={activeGroup === g.id}
              onclick={() => (activeGroup = g.id)}
            >
              {g.label}
              {#if n > 0}<span class="badge">{n}</span>{/if}
            </button>
          {/each}
          <button
            class="group-btn" class:active={activeGroup === "__cache"}
            onclick={() => { activeGroup = "__cache"; cacheMsg = ""; cacheErr = ""; }}
          >
            缓存与维护
          </button>
          <div class="groups-foot muted">
            共 {modifiedCount} 项已修改<br/>改动即时保存，下次提取生效
          </div>
        </nav>

        <div class="fields">
          {#if activeGroup === "__cache"}
            <div class="field">
              <div class="field-head">
                <label for="hse-clear-cache">清除应用缓存</label>
              </div>
              <p class="help muted">
                清除所有历史任务存储（任务目录、配置快照、中间图像、调试日志与输出字幕）。
                此操作不可恢复；设置项不受影响。有任务正在运行时需先终止任务。
              </p>
              <div class="cache-row">
                <button id="hse-clear-cache" class="danger" disabled={clearing} onclick={() => (confirmClear = true)}>
                  {clearing ? "正在清除…" : "清除应用缓存"}
                </button>
                {#if cacheMsg}<span class="ok cache-msg">{cacheMsg}</span>{/if}
              </div>
              {#if cacheErr}<p class="help warn">{cacheErr}</p>{/if}
            </div>
          {:else}
          {#each SETTING_DEFS.filter((d) => d.group === activeGroup) as d (d.key)}
            <div class="field">
              <div class="field-head">
                <label for={`set-${d.key}`}>{d.label}</label>
                {#if isModified(d)}
                  <button class="link" onclick={() => resetOne(d)} title={`默认: ${defValue(d) ?? "模型自带"}`}>
                    恢复默认（{defValue(d) ?? "模型自带"}）
                  </button>
                {:else}
                  <span class="muted def-tag">默认</span>
                {/if}
              </div>

              {#if d.type === "decode"}
                {#if gpus === null}
                  <p class="muted gpu-hint">正在检测本机显卡…</p>
                {:else}
                  <select id={`set-${d.key}`} bind:value={settings[d.key]} onchange={persist}>
                    <option value="cpu">CPU（软件解码）</option>
                    {#if hwGpus.length > 0}
                      <option value="gpu">GPU（默认首个可用显卡）</option>
                      {#each hwGpus as g (g.id)}
                        <option value={g.name}>GPU · {gpuLabel(g)}</option>
                      {/each}
                    {/if}
                    {#if decodeMissing}
                      <option value={settings[d.key]}>{settings[d.key]}（本机未找到，将回退 CPU）</option>
                    {/if}
                  </select>
                  {#if hwGpus.length === 0}
                    <p class="help warn">
                      未检测到可用于 GPU 硬件解码（D3D12VA/D3D11VA）的显卡{gpuErr ? `（${gpuErr}）` : ""}，仅可使用 CPU 解码。
                    </p>
                  {/if}
                  {#if decodeMissing}
                    <p class="help warn">上次选择的显卡在本机不存在，启动时会回退到 CPU 并记录告警。</p>
                  {/if}
                {/if}
              {:else if d.type === "gpu"}
                {#if gpus === null}
                  <p class="muted gpu-hint">正在检测本机显卡…</p>
                {:else if gpus.length === 0}
                  <select id={`set-${d.key}`} disabled>
                    <option>未检测到可用显卡</option>
                  </select>
                  <p class="help warn">
                    未能枚举到显卡{gpuErr ? `（${gpuErr}）` : ""}。GPU 加速将不可用，
                    请把「推理设备」设为 CPU，或安装/更新显卡驱动后重开本窗口。
                  </p>
                {:else}
                  <select id={`set-${d.key}`} bind:value={settings[d.key]} onchange={persist}>
                    <option value="">自动选择（推荐）</option>
                    {#each gpus as g (g.name)}
                      <option value={g.name}>{gpuLabel(g)}</option>
                    {/each}
                    {#if gpuMissing}
                      <option value={settings[d.key]}>{settings[d.key]}（本机未找到，将自动回退）</option>
                    {/if}
                  </select>
                  {#if gpuMissing}
                    <p class="help warn">上次选择的显卡在本机不存在，运行时会自动回退到第一块可用显卡。</p>
                  {/if}
                {/if}
              {:else if d.type === "select"}
                <select id={`set-${d.key}`} bind:value={settings[d.key]} onchange={persist}>
                  {#each d.options as o}
                    <option value={o.value}>{o.label}</option>
                  {/each}
                </select>
              {:else if d.type === "bool"}
                <label class="bool-row">
                  <input
                    id={`set-${d.key}`} type="checkbox"
                    bind:checked={settings[d.key]} onchange={persist}
                  />
                  <span>{settings[d.key] ? "开启" : "关闭"}</span>
                </label>
              {:else}
                <input
                  id={`set-${d.key}`} type="number"
                  min={d.min} max={d.max} step={d.step}
                  value={settings[d.key] ?? ""}
                  placeholder={d.nullable ? "留空 = 模型自带值" : ""}
                  oninput={(e) => onNumber(d, e)}
                />
              {/if}
              <p class="help muted">{d.help}</p>
            </div>
          {/each}
          {/if}
        </div>
      </div>
    </div>
  </div>
  {#if confirmClear}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div class="confirm-backdrop" role="presentation" onclick={() => (confirmClear = false)} onkeydown={(e) => e.key === "Escape" && (confirmClear = false)}>
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div class="confirm-card" role="dialog" aria-modal="true" tabindex="-1" aria-label="清除应用缓存确认" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.stopPropagation()}>
        <h3>确认清除应用缓存？</h3>
        <p class="muted">将删除所有历史任务存储（含输出字幕、中间产物与日志），此操作不可恢复。</p>
        <div class="confirm-actions">
          <button class="secondary" onclick={() => (confirmClear = false)}>取消</button>
          <button class="danger" onclick={doClearCache}>确认清除</button>
        </div>
      </div>
    </div>
  {/if}
{/if}

<style>
  .backdrop {
    position: fixed; inset: 0; background: rgba(0, 0, 0, 0.55);
    display: flex; align-items: center; justify-content: center; z-index: 50;
  }
  .modal {
    background: var(--panel); border: 1px solid var(--border); border-radius: 12px;
    width: min(860px, 94vw); height: min(640px, 90vh);
    display: flex; flex-direction: column; overflow: hidden;
  }
  .modal-head {
    display: flex; justify-content: space-between; align-items: center;
    padding: 14px 18px; border-bottom: 1px solid var(--border);
  }
  h3 { font-size: 16px; font-weight: 600; }
  .head-actions { display: flex; gap: 8px; align-items: center; }
  .head-actions button { padding: 6px 12px; font-size: 13px; }
  .saved { font-size: 12px; }
  .modal-body { flex: 1; display: flex; overflow: hidden; }
  .groups {
    width: 170px; border-right: 1px solid var(--border); padding: 12px 8px;
    display: flex; flex-direction: column; gap: 4px;
  }
  .group-btn {
    background: none; color: var(--text); text-align: left;
    padding: 9px 12px; border-radius: 8px; font-size: 13px;
    display: flex; align-items: center; justify-content: space-between;
  }
  .group-btn:hover { background: var(--panel2); }
  .group-btn.active { background: var(--accent); color: #fff; }
  .badge {
    background: var(--warn); color: #000; border-radius: 8px;
    font-size: 11px; padding: 0 6px; min-width: 16px; text-align: center;
  }
  .groups-foot { margin-top: auto; font-size: 11px; padding: 8px 12px; line-height: 1.6; }
  .fields { flex: 1; overflow-y: auto; padding: 14px 18px; }
  .field { padding: 10px 0; border-bottom: 1px solid var(--border); }
  .field:last-child { border-bottom: none; }
  .field-head { display: flex; justify-content: space-between; align-items: center; }
  .field-head label { margin: 0; font-size: 13px; color: var(--text); }
  .link { background: none; color: var(--accent2); padding: 0; font-size: 12px; }
  .def-tag { font-size: 11px; }
  .field input[type="number"], .field select { margin-top: 6px; }
  .bool-row { display: flex; align-items: center; gap: 8px; margin-top: 6px; color: var(--text); font-size: 13px; }
  .bool-row input { width: auto; }
  .help { font-size: 12px; margin-top: 6px; line-height: 1.55; }
  .gpu-hint { font-size: 12px; margin-top: 8px; }
  .cache-row { display: flex; align-items: center; gap: 10px; margin-top: 10px; }
  .cache-row button { padding: 7px 14px; font-size: 13px; }
  .cache-msg { font-size: 12px; }
  button.danger { background: #dc2626; }
  button.danger:hover { background: #ef4444; }
  .confirm-backdrop {
    position: fixed; inset: 0; z-index: 70; background: rgba(0, 0, 0, 0.6);
    display: flex; align-items: center; justify-content: center;
  }
  .confirm-card {
    background: var(--panel); border: 1px solid var(--border); border-radius: 12px;
    width: min(420px, 92vw); padding: 18px 20px; box-shadow: 0 12px 32px rgba(0, 0, 0, 0.45);
  }
  .confirm-card h3 { font-size: 15px; font-weight: 600; margin-bottom: 8px; }
  .confirm-card p { font-size: 13px; line-height: 1.6; }
  .confirm-actions { display: flex; justify-content: flex-end; gap: 8px; margin-top: 16px; }
  .confirm-actions button { padding: 8px 16px; }
</style>
