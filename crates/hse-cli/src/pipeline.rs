//! M0→M6 编排状态机：内存/调试双模式、断点续跑、软字幕短路、无字幕告警、异常降级。
//! 默认内存模式：图像中间产物与日志不落盘，仅保留 manifest 等小 JSON；
//! 调试模式（artifacts.mode=debug / --debug / GUI 开关）：全量落盘便于排查。
//!
//! 取消：GUI「终止任务」通过 `CancelToken` 协作式终止（帧循环/识别批次/阶段边界
//! 检查），manifest 标记为 `cancelled`，已完成阶段保留。

use std::collections::HashMap;
use std::path::Path;

use hse_core::cancel::CancelToken;
use hse_core::config::{Config, RecognitionConfig, Roi};
use hse_core::contract::{FinalSubtitles, FrameRecord, GridSet, RecognitionResult, StripSet, VideoMeta};
use hse_core::error::{HseError, Result};
use hse_core::manifest::{Manifest, Stage};
use hse_core::timeutil;
use hse_core::workdir::WorkDir;
use image::{GrayImage, RgbImage};

/// 阶段结果统一处理：普通失败写入 `manifest.fail(stage)`；取消不写失败，
/// 由外层 `run_with_cancel` 统一标记为 `cancelled`。
fn stage<T>(mf: &mut Manifest, st: Stage, r: Result<T>) -> Result<T> {
    if let Err(e) = &r {
        if !matches!(e, HseError::Cancelled) {
            let _ = mf.fail(st, &e.to_string());
        }
    }
    r
}

/// 视频解码设备显示标签：`D3D12VA@<GPU 友好名称>` / `D3D11VA@<GPU 友好名称>` 或 `CPU`。
/// 协议名取实际探测到的后端（HwApi），D3D12VA 探测失败回退 D3D11VA 时按实际后端显示，
/// 绝不固定为某一协议；两者都不可用时显示 CPU。
fn decode_label(plan: &hse_video::DecodePlan) -> String {
    match (plan.hw_api, &plan.hw_adapter, &plan.adapter_name) {
        (Some(api), Some(_), Some(name)) => format!("{}@{name}", api.label()),
        (Some(api), Some(_), None) => api.label().into(),
        _ => "CPU".into(),
    }
}

/// ONNX 识别设备标签：`DirectML@<GPU 友好名称>` / `CPU`。
/// 抽成纯函数便于单测；GPU 名取 DXGI 友好名称，与设置中心选项一致。
fn onnx_device_label(gpu_name: Option<&str>) -> String {
    match gpu_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => format!("DirectML@{n}"),
        None => "CPU".into(),
    }
}

/// OCR 设备标签（任务开始时的目标值；M4 建立会话后写入实际值，回退时为 `CPU`）。
/// GPU 时格式为 `DirectML@<GPU 友好名称>`；非 ONNX 运行时（llama-server / OpenAI）按各自标签显示。
fn predict_ocr_label(cfg: &RecognitionConfig) -> String {
    match cfg.runtime.as_str() {
        "onnx" => {
            let o = &cfg.onnx;
            if !(o.wants_gpu() || o.use_dml) {
                return "CPU".into();
            }
            let (_, name) = hse_recognize::gpu::resolve_device_id(o.gpu_id, o.gpu_name.as_deref());
            onnx_device_label(name.as_deref())
        }
        "llama-server" => "llama-server（本地 VLM）".into(),
        "openai" => "OpenAI 兼容 API".into(),
        other => other.to_string(),
    }
}

/// 兼容入口：不可取消（CLI / HTTP API 使用）。
pub fn run(cfg: &Config, wd: &WorkDir) -> Result<String> {
    run_with_cancel(cfg, wd, &CancelToken::new())
}

/// 可取消入口（GUI「终止任务」使用）：取消时把 manifest 标记为 `cancelled`。
pub fn run_with_cancel(cfg: &Config, wd: &WorkDir, cancel: &CancelToken) -> Result<String> {
    let r = run_inner(cfg, wd, cancel);
    if matches!(&r, Err(HseError::Cancelled)) {
        let _ = Manifest::mark_file_cancelled(&wd.manifest());
    }
    r
}

fn run_inner(cfg: &Config, wd: &WorkDir, cancel: &CancelToken) -> Result<String> {
    // runtime=onnx：OCR 逐条带识别，强制关闭网格拼图（已确认决策）。
    // 网格拼图对 VLM 有收益，对 det+rec OCR 无收益且切分引入误差。
    let mut cfg = cfg.clone();
    if cfg.recognition.runtime == "onnx" {
        if cfg.grid.enabled {
            tracing::info!("runtime=onnx：自动切换为逐条带模式（grid.enabled=false）");
            cfg.grid.enabled = false;
        }
        // det+rec 逐条带识别：多帧拼进一条条带会把不同帧文字混入同一条字幕，
        // 强制单代表帧（时间轴仍覆盖整句区间）。
        if cfg.strip.max_frames_per_strip != 1 {
            tracing::info!("runtime=onnx：条带代表帧强制为 1（防多帧文字混杂）");
            cfg.strip.max_frames_per_strip = 1;
        }
    }
    let cfg = &cfg;
    let debug = cfg.debug_mode();

    let video = Path::new(&cfg.video);
    let task_id = format!("hse-{}", timeutil::now_iso8601().replace([':', '-'], "").replace('T', "-").replace('Z', ""));
    let mut mf = Manifest::load_or_create(&wd.manifest(), &task_id, &cfg.video)?;
    cancel.check()?;

    // 配置指纹：检测/条带参数影响 M1+/M2+，识别/网格/后处理参数影响 M3+。
    // imgsrc=rgb-v5 标识当前图像链路（彩色原帧 + 前景加权去重）；旧工作目录
    // 缺 source_frames 或含旧启发式产物，必须重跑 M1+。
    let det_hash = format!(
        "imgsrc=rgb-v5;roi={:?};sfps={};pad={};minh={};pw={}",
        cfg.detection.roi, cfg.detection.search_fps, cfg.detection.roi_padding,
        cfg.detection.min_band_height, cfg.detection.probe_frame_width,
    );
    // 识别密度影响条带切片方式，纳入 strip_hash。
    let strip_hash = format!(
        "dedup=fg-masked-v5;timing=measured-v1;density={};ph={};ssim={};cells={};mw={};mf={}",
        cfg.recognition.ocr_density,
        cfg.strip.phash_threshold, cfg.strip.ssim_threshold,
        cfg.strip.cells_per_row, cfg.strip.max_ocr_image_width, cfg.strip.max_frames_per_strip,
    );
    let hash = format!(
        "{det_hash}|{strip_hash}|grid={};rt={};rows={};cols={};size={};tier={}/{};dev={}/{};thr={};batch={};ds={};dpx={};dt={:?};dbt={:?};retry={};msim={};gap={};norm={}",
        cfg.grid.enabled, cfg.recognition.runtime,
        cfg.grid.max_rows, cfg.grid.max_cols, cfg.grid.target_size,
        cfg.recognition.onnx.det_tier, cfg.recognition.onnx.rec_tier,
        cfg.recognition.onnx.device, cfg.recognition.onnx.gpu_id,
        cfg.recognition.onnx.intra_threads, cfg.recognition.onnx.rec_batch,
        cfg.recognition.onnx.det_short_side, cfg.recognition.onnx.det_max_pixels,
        cfg.recognition.onnx.det_thresh, cfg.recognition.onnx.det_box_thresh,
        cfg.recognition.onnx.retry_low_confidence,
        cfg.post.merge_similarity, cfg.post.min_gap_s, cfg.post.normalize_punctuation,
    );
    let hash_changed = mf.check_config_hash(&hash, &det_hash, &strip_hash)?;
    if hash_changed {
        mf.warn("配置变化，已重置受影响阶段的缓存重新执行")?;
    }

    // 内存模式不保留中间图像：未完成或配置变化时强制从 M1 重跑（保留 M0 小 JSON）。
    if !debug {
        let mid_done = [Stage::M1, Stage::M2, Stage::M3, Stage::M4, Stage::M5]
            .iter()
            .any(|s| mf.is_done(*s));
        if mid_done && (hash_changed || !mf.is_done(Stage::M6)) {
            mf.invalidate_from(Stage::M1);
            mf.warn("内存模式不保留中间图像，已重置 M1–M6 重新提取")?;
        }
    }

    // detect_hash 失配只重置 M1–M6，不含 M0。预检版本推进时显式失效 M0。
    const PREFLIGHT_VER: &str = "rgb-v4";
    if mf.preflight_ver.is_none() && mf.is_done(Stage::M0) {
        mf.invalidate_from(Stage::M0);
        mf.warn("预检版本推进（ROI 换算/色度对齐修复），已重置 M0+ 重算候选与图像")?;
    }
    if mf.preflight_ver.as_deref() != Some(PREFLIGHT_VER) {
        mf.preflight_ver = Some(PREFLIGHT_VER.to_string());
        mf.save()?;
    }

    // 运行设备展示（GUI 预览下方两行）：解码计划在 M1 前解析一次（CPU 零开销；
    // GPU 做编码/单帧硬解探测），OCR 先写按配置解析的目标设备，M4 会话建立后写实际值。
    let decode_plan = hse_video::resolve_decode_plan(video, &cfg.decode);
    mf.set_runtime_decode(&decode_label(&decode_plan))?;
    mf.set_runtime_ocr(&predict_ocr_label(&cfg.recognition))?;

    // ---- M0 预检 ----
    let meta: VideoMeta = if mf.is_done(Stage::M0) && wd.video_meta().is_file() {
        wd.load_json(&wd.video_meta())?
    } else {
        cancel.check()?;
        mf.start(Stage::M0)?;
        let m = stage(&mut mf, Stage::M0, hse_video::probe_video(video))?;
        wd.save_json(&wd.video_meta(), &m)?;
        // 探测帧 + ROI 候选：调试模式落盘 PNG，内存模式只保留灰度图
        let gray: Vec<GrayImage> = if debug {
            let probes = stage(
                &mut mf,
                Stage::M0,
                hse_video::decode::extract_probe_frames_sized(
                    video, m.duration, 16, cfg.detection.probe_frame_width, &wd.probe_frames(),
                    Some((m.width, m.height)), &cfg.decode, cancel,
                ),
            )?;
            probes.into_iter().map(|(_, g, _)| g).collect()
        } else {
            stage(
                &mut mf,
                Stage::M0,
                hse_video::decode::extract_probe_frames_gray(
                    video, m.duration, 16, cfg.detection.probe_frame_width,
                    Some((m.width, m.height)), &cfg.decode, cancel,
                ),
            )?
        };
        // 换算分母取探测帧实际宽度：视频较窄时抽帧只缩不涨，用配置值会反向压缩候选。
        let probe_w = hse_video::decode::probe_frame_width(m.width, cfg.detection.probe_frame_width);
        let scale = m.width as f64 / probe_w as f64;
        let min_h_probe = (cfg.detection.min_band_height as f64 / scale).ceil().max(2.0) as u32;
        let candidates = hse_detect::probe_band(&gray, min_h_probe);
        let scaled: Vec<Roi> = candidates.iter().filter_map(|c| {
            let r = &c.roi;
            let raw = Roi {
                x: 0,
                y: (r.y as f64 * scale) as u32,
                width: m.width,
                height: ((r.height as f64 * scale) as u32).max(1),
            }.pad(cfg.detection.roi_padding, m.width, m.height);
            // 候选 ROI 统一色度对齐，落盘值即 ffmpeg 实际裁剪值
            raw.clamp_to(m.width, m.height)?.align_chroma()
        }).collect();
        wd.save_json(&wd.preflight().join("roi_candidates.json"), &scaled)?;
        mf.finish(Stage::M0, "video.meta.json")?;
        m
    };

    // 软字幕短路（FR-M0-01）
    if meta.has_soft_sub {
        cancel.check()?;
        let out_srt = wd.output().join(format!("{}.srt", hse_output::output_stem(&cfg.video)));
        // 使用真实 ffmpeg 流序号：首条 subtitle 可能是 PGS/DVD 图形字幕，
        // 写死 0 会让 `-c:s srt` 命中图形轨而失败。
        let idx = meta.subtitle_streams.first().map(|s| s.index).unwrap_or(0);
        hse_video::export_soft_sub(video, idx, &out_srt)?;
        mf.outputs = vec![wd.relative(&out_srt)];
        for s in [Stage::M1, Stage::M2, Stage::M3, Stage::M4, Stage::M5, Stage::M6] {
            mf.skip(s, "软字幕直接导出")?;
        }
        mf.complete()?;
        return Ok(format!("检测到软字幕轨，已直接导出: {}", out_srt.display()));
    }

    // 解码请求 GPU 但不可用（编码不支持/设备不存在/D3D12VA 与 D3D11VA 探测均失败）
    // 时回退 CPU 并告警；仅 D3D12VA 失败但 D3D11VA 成功时不会进入这里（日志有告警）。
    if cfg.decode.wants_gpu() {
        if let Some(reason) = &decode_plan.fallback_reason {
            mf.warn(format!("GPU 解码不可用，已回退 CPU：{reason}"))?;
        }
    }

    // 磁盘预检（FR-ERR-08）：仅调试模式会落盘大量图像，内存模式跳过体积估算。
    if debug {
        wd.check_disk_space(meta.duration, cfg.detection.search_fps)?;
    }

    // ---- M1 检测 + M2 条带（流式衔接，内存模式不落盘图像） ----
    let mut strips_opt: Option<StripSet> = None;
    let mut strip_images: Option<HashMap<String, RgbImage>> = None;
    let frames: Vec<FrameRecord> = if mf.is_done(Stage::M1) && wd.frames_json().is_file() {
        wd.load_json(&wd.frames_json())?
    } else {
        cancel.check()?;
        mf.start(Stage::M1)?;
        let roi = resolve_roi(cfg, &meta, wd)?;
        let roi = match roi {
            Some(r) => r,
            None => {
                // 无候选带：空 SRT + 告警（FR-ERR-03）
                mf.warn("no_subtitle_detected: 未定位到字幕带")?;
                cancel.check()?;
                let empty = FinalSubtitles { video: cfg.video.clone(), language: cfg.output.language.clone(), subtitles: vec![] };
                let outs = stage(&mut mf, Stage::M6, hse_output::write_outputs(&empty, &cfg.output.formats, &cfg.output.encoding, wd))?;
                mf.outputs = outs.clone();
                for s in [Stage::M1, Stage::M2, Stage::M3, Stage::M4, Stage::M5] { mf.skip(s, "无字幕带")?; }
                mf.finish(Stage::M6, &outs.join(", "))?;
                mf.complete()?;
                return Ok("告警: 未检测到字幕带，已输出空 SRT".into());
            }
        };
        let mut builder = hse_strip::StripBuilder::new(
            &cfg.strip,
            1.0 / cfg.detection.search_fps,
            &cfg.recognition.ocr_density,
        );
        let run = run_detection_stream(video, &meta, roi, cfg, wd, debug, cancel, &mut mf, |rec, rgb, mask| {
            builder.push(rec, rgb, mask)
        });
        let out = stage(&mut mf, Stage::M1, run)?;
        for w in &out.warnings { mf.warn(w.clone())?; }
        if out.frames.iter().all(|f| !f.has_subtitle) {
            mf.warn("no_subtitle_detected: ROI 内无字幕帧")?;
            cancel.check()?;
            let empty = FinalSubtitles { video: cfg.video.clone(), language: cfg.output.language.clone(), subtitles: vec![] };
            let outs = stage(&mut mf, Stage::M6, hse_output::write_outputs(&empty, &cfg.output.formats, &cfg.output.encoding, wd))?;
            mf.outputs = outs.clone();
            for s in [Stage::M2, Stage::M3, Stage::M4, Stage::M5] { mf.skip(s, "无字幕帧")?; }
            mf.finish(Stage::M1, "detection/frames.json")?;
            mf.finish(Stage::M6, &outs.join(", "))?;
            mf.complete()?;
            return Ok("告警: ROI 内未检测到字幕，已输出空 SRT".into());
        }
        let frames = out.frames;
        mf.finish(Stage::M1, "detection/frames.json")?;

        cancel.check()?;
        mf.start(Stage::M2)?;
        let (set, imgs, stats) = stage(&mut mf, Stage::M2, builder.finish(wd, debug))?;
        tracing::info!(dedup_ratio = 1.0 - stats.kept_frames as f64 / stats.input_frames.max(1) as f64, "去重统计");
        mf.finish(Stage::M2, "strips/strips.json")?;
        strips_opt = Some(set);
        strip_images = Some(imgs);
        frames
    };

    // ---- M2 条带（调试模式续跑：从磁盘原帧重建） ----
    let strips: StripSet = match strips_opt {
        Some(s) => s,
        None => {
            if mf.is_done(Stage::M2) && wd.strips_json().is_file() {
                wd.load_json(&wd.strips_json())?
            } else {
                cancel.check()?;
                mf.start(Stage::M2)?;
                let build = hse_strip::build_strips_with_density(
                    &frames, &wd.source_frames(), &wd.cleared_images(), &cfg.strip,
                    &cfg.recognition.ocr_density, wd,
                    |p| { let _ = mf.set_progress(Stage::M2, p); },
                );
                let (set, stats) = stage(&mut mf, Stage::M2, build)?;
                tracing::info!(dedup_ratio = 1.0 - stats.kept_frames as f64 / stats.input_frames.max(1) as f64, "去重统计");
                mf.finish(Stage::M2, "strips/strips.json")?;
                set
            }
        }
    };

    // ---- M3 网格 ----
    let mut grid_images: Option<HashMap<String, RgbImage>> = None;
    let grids: GridSet = if mf.is_done(Stage::M3) && wd.grids_json().is_file() {
        wd.load_json(&wd.grids_json())?
    } else {
        cancel.check()?;
        mf.start(Stage::M3)?;
        let set = if let Some(imgs) = &strip_images {
            let (g, gis) = stage(&mut mf, Stage::M3, hse_grid::pack_grids_with_images(&strips, imgs, &cfg.grid, wd, debug))?;
            grid_images = Some(gis);
            g
        } else {
            stage(&mut mf, Stage::M3, hse_grid::pack_grids(&strips, &wd.root, &cfg.grid, wd))?
        };
        mf.finish(Stage::M3, "grids/grids.json")?;
        set
    };

    // ---- M4 识别 ----
    let recognition: RecognitionResult = if mf.is_done(Stage::M4) && wd.results_json().is_file() {
        wd.load_json(&wd.results_json())?
    } else {
        cancel.check()?;
        mf.start(Stage::M4)?;
        let log_dir = if debug { Some(wd.logs()) } else { None };
        let built = hse_recognize::build_recognizer(&cfg.recognition, log_dir.as_deref());
        let mut engine = stage(&mut mf, Stage::M4, built)?;
        // 会话建立后写实际执行设备（覆盖任务开始时的目标预测；回退 CPU 时此处为 CPU）
        mf.set_runtime_ocr(&engine.runtime_label)?;
        let res = if let Some(gis) = &grid_images {
            hse_recognize::recognize_grids_with_images(
                &grids, gis, &cfg.recognition, wd, engine.recognizer.as_mut(), cancel,
                |p| { let _ = mf.set_progress(Stage::M4, p); },
            )
        } else {
            hse_recognize::recognize_grids(
                &grids, &cfg.recognition, wd, engine.recognizer.as_mut(), cancel,
                |p| { let _ = mf.set_progress(Stage::M4, p); },
            )
        };
        let result = stage(&mut mf, Stage::M4, res)?;
        let review = result.items.iter().filter(|i| i.review_required).count();
        if review > 0 { mf.warn(format!("{review} 条字幕标记 review_required"))?; }
        mf.finish(Stage::M4, "recognition/results.json")?;
        result
    };

    // ---- M5 后处理 ----
    let final_subs = if mf.is_done(Stage::M5) && wd.merged_json().is_file() {
        wd.load_json(&wd.merged_json())?
    } else {
        cancel.check()?;
        mf.start(Stage::M5)?;
        let post = hse_post::postprocess(&recognition, &strips, &cfg.post, &cfg.video, &cfg.output.language, wd);
        let subs = stage(&mut mf, Stage::M5, post)?;
        mf.finish(Stage::M5, "post/merged.json")?;
        subs
    };

    // ---- M6 输出 ----
    cancel.check()?;
    mf.start(Stage::M6)?;
    let outputs = stage(&mut mf, Stage::M6, hse_output::write_outputs(&final_subs, &cfg.output.formats, &cfg.output.encoding, wd))?;
    mf.outputs = outputs.clone();
    mf.finish(Stage::M6, &outputs.join(", "))?;
    if final_subs.subtitles.is_empty() {
        mf.warn("最终字幕为空")?;
    }
    mf.complete()?;
    Ok(format!("完成: {} 条字幕 → {}", final_subs.subtitles.len(), outputs.join(", ")))
}

/// ROI 决策：用户配置 > M0 候选第一名。
/// 两条来源都经 `align_chroma()`：与 yuv420p 色度平面对齐，
/// 也让 roi.json 的值与任何 ffmpeg 版本下的裁剪结果一致。
fn resolve_roi(cfg: &Config, meta: &VideoMeta, wd: &WorkDir) -> Result<Option<Roi>> {
    if let Some(r) = cfg.detection.roi {
        return Ok(r.clamp_to(meta.width, meta.height).and_then(|c| c.align_chroma()));
    }
    let cand_path = wd.preflight().join("roi_candidates.json");
    if cand_path.is_file() {
        let cands: Vec<Roi> = wd.load_json(&cand_path)?;
        // 旧缓存候选可能未对齐，兜底再对齐一次
        return Ok(cands.into_iter().next()
            .and_then(|c| c.clamp_to(meta.width, meta.height))
            .and_then(|c| c.align_chroma()));
    }
    Ok(None)
}

/// M1 检测：VSF 优先（仅调试模式执行，产物解析未实现），失败降级 native（FR-ERR-02）。
#[allow(clippy::too_many_arguments)]
fn run_detection_stream(
    video: &Path,
    meta: &VideoMeta,
    roi: Roi,
    cfg: &Config,
    wd: &WorkDir,
    debug: bool,
    cancel: &CancelToken,
    mf: &mut Manifest,
    on_frame: impl FnMut(&FrameRecord, RgbImage, GrayImage) -> Result<()>,
) -> Result<hse_detect::DetectionOutput> {
    cancel.check()?;
    if cfg.detection.engine == "vsf" {
        if !debug {
            mf.warn("内存模式跳过 VSF（产物解析未实现且避免落盘），使用 native")?;
        } else if let Some(vsf) = &cfg.detection.vsf_path {
            if Path::new(vsf).is_file() {
                match run_vsf(video, roi, cfg, wd, vsf) {
                    Ok(()) => {
                        // TODO(M-B2): 解析 VSF 产物为 frames.json；当前仅留对照，走 native。
                        mf.warn("VSF 调用成功，但产物解析未实现（M-B2），本次使用 native 结果")?;
                    }
                    Err(e) => {
                        if !cfg.detection.native_fallback { return Err(e); }
                        mf.warn(format!("VSF 失败，降级 native: {e}"))?;
                    }
                }
            } else if !cfg.detection.native_fallback {
                return Err(HseError::ConfigInvalid(format!("vsf_path 不存在: {vsf}")));
            }
        }
    }
    hse_detect::detect_native_stream(
        video, meta, roi, &cfg.detection, &cfg.decode, cancel, wd, debug, on_frame, |p| {
            let _ = mf.set_progress(Stage::M1, p);
        }
    )
}

/// VideoSubFinder 命令行封装（FR-M1-01，仅调试模式调用）。
fn run_vsf(video: &Path, roi: Roi, cfg: &Config, wd: &WorkDir, vsf: &str) -> Result<()> {
    let out_dir = wd.detection().join("vsf");
    std::fs::create_dir_all(&out_dir)?;
    // /s 参数格式: top bottom left right（像素，VSF 约定）
    let area = format!("{} {} {} {}", roi.y, roi.bottom(), roi.x, roi.right());
    let output = hse_core::proc::command_no_window(vsf)
        .args(["/c", "/r", "/ccti"])
        .arg("/i").arg(video)
        .arg("/s").arg(&area)
        .arg("/nthr").arg(cfg.detection.cpu_threads.to_string())
        .arg("/o").arg(&out_dir)
        .output()
        .map_err(|e| HseError::external("VideoSubFinder", e.to_string()))?;
    let log = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    std::fs::write(wd.logs().join("vsf.log"), &log)?;
    if !output.status.success() {
        return Err(HseError::external("VideoSubFinder", format!("退出码 {:?}", output.status.code())));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_label_formats_cpu_and_gpu() {
        assert_eq!(decode_label(&hse_video::DecodePlan::cpu()), "CPU");
        let p12 = hse_video::DecodePlan {
            hw_api: Some(hse_video::HwApi::D3d12va),
            hw_adapter: Some(1),
            adapter_name: Some("Intel(R) UHD Graphics 630".into()),
            fallback_reason: None,
            hw_format: Some("nv12"),
        };
        assert_eq!(decode_label(&p12), "D3D12VA@Intel(R) UHD Graphics 630");
        let p11 = hse_video::DecodePlan {
            hw_api: Some(hse_video::HwApi::D3d11va),
            hw_adapter: Some(1),
            adapter_name: Some("Intel(R) UHD Graphics 630".into()),
            fallback_reason: None,
            hw_format: Some("nv12"),
        };
        assert_eq!(decode_label(&p11), "D3D11VA@Intel(R) UHD Graphics 630");
        let fallback = hse_video::DecodePlan {
            hw_api: None,
            hw_adapter: None,
            adapter_name: None,
            fallback_reason: Some("x".into()),
            hw_format: None,
        };
        assert_eq!(decode_label(&fallback), "CPU");
    }

    #[test]
    fn onnx_device_label_formats_directml_and_cpu() {
        assert_eq!(
            onnx_device_label(Some("Intel(R) UHD Graphics 630")),
            "DirectML@Intel(R) UHD Graphics 630"
        );
        assert_eq!(onnx_device_label(Some("  ")), "CPU");
        assert_eq!(onnx_device_label(None), "CPU");
    }

    #[test]
    fn predict_ocr_label_cpu_and_external_runtimes() {
        let mut r = RecognitionConfig::default();
        r.onnx.device = "cpu".into();
        assert_eq!(predict_ocr_label(&r), "CPU");
        r.runtime = "llama-server".into();
        assert_eq!(predict_ocr_label(&r), "llama-server（本地 VLM）");
        r.runtime = "openai".into();
        assert_eq!(predict_ocr_label(&r), "OpenAI 兼容 API");
    }
}
