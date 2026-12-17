//! M0→M6 编排状态机：内存/调试双模式、断点续跑、软字幕短路、无字幕告警、异常降级。
//! 默认内存模式：图像中间产物与日志不落盘，仅保留 manifest 等小 JSON；
//! 调试模式（artifacts.mode=debug / --debug / GUI 开关）：全量落盘便于排查。

use std::collections::HashMap;
use std::path::Path;

use hse_core::config::{Config, Roi};
use hse_core::contract::{FinalSubtitles, FrameRecord, GridSet, RecognitionResult, StripSet, VideoMeta};
use hse_core::error::{HseError, Result};
use hse_core::manifest::{Manifest, Stage};
use hse_core::timeutil;
use hse_core::workdir::WorkDir;
use image::{GrayImage, RgbImage};

pub fn run(cfg: &Config, wd: &WorkDir) -> Result<String> {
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

    // ---- M0 预检 ----
    let meta: VideoMeta = if mf.is_done(Stage::M0) && wd.video_meta().is_file() {
        wd.load_json(&wd.video_meta())?
    } else {
        mf.start(Stage::M0)?;
        let m = hse_video::probe_video(video).map_err(|e| { let _ = mf.fail(Stage::M0, &e.to_string()); e })?;
        wd.save_json(&wd.video_meta(), &m)?;
        // 探测帧 + ROI 候选：调试模式落盘 PNG，内存模式只保留灰度图
        let gray: Vec<GrayImage> = if debug {
            let probes = hse_video::decode::extract_probe_frames_sized(
                video, m.duration, 16, cfg.detection.probe_frame_width, &wd.probe_frames(),
                Some((m.width, m.height)), &cfg.decode,
            ).map_err(|e| { let _ = mf.fail(Stage::M0, &e.to_string()); e })?;
            probes.into_iter().map(|(_, g, _)| g).collect()
        } else {
            hse_video::decode::extract_probe_frames_gray(
                video, m.duration, 16, cfg.detection.probe_frame_width,
                Some((m.width, m.height)), &cfg.decode,
            ).map_err(|e| { let _ = mf.fail(Stage::M0, &e.to_string()); e })?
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

    // 解码方式：解析一次并缓存（M1 两次 FrameReader 顺序解码共用同一计划；
    // M0 探测帧与 GUI 预览的 seek 抽帧固定走 CPU，见 hse-video decode::seek_raw）。
    // GPU 请求不可用（编码不支持/设备不存在/硬解探测失败）时回退 CPU 并写入告警。
    if cfg.decode.wants_gpu() {
        let plan = hse_video::resolve_decode_plan(video, &cfg.decode);
        if let Some(reason) = &plan.fallback_reason {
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
        mf.start(Stage::M1)?;
        let roi = resolve_roi(cfg, &meta, wd)?;
        let roi = match roi {
            Some(r) => r,
            None => {
                // 无候选带：空 SRT + 告警（FR-ERR-03）
                mf.warn("no_subtitle_detected: 未定位到字幕带")?;
                let empty = FinalSubtitles { video: cfg.video.clone(), language: cfg.output.language.clone(), subtitles: vec![] };
                let outs = hse_output::write_outputs(&empty, &cfg.output.formats, &cfg.output.encoding, wd)
                    .map_err(|e| { let _ = mf.fail(Stage::M6, &e.to_string()); e })?;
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
        let out = run_detection_stream(video, &meta, roi, cfg, wd, debug, &mut mf, |rec, rgb, mask| {
            builder.push(rec, rgb, mask)
        })
        .map_err(|e| { let _ = mf.fail(Stage::M1, &e.to_string()); e })?;
        for w in &out.warnings { mf.warn(w.clone())?; }
        if out.frames.iter().all(|f| !f.has_subtitle) {
            mf.warn("no_subtitle_detected: ROI 内无字幕帧")?;
            let empty = FinalSubtitles { video: cfg.video.clone(), language: cfg.output.language.clone(), subtitles: vec![] };
            let outs = hse_output::write_outputs(&empty, &cfg.output.formats, &cfg.output.encoding, wd)
                .map_err(|e| { let _ = mf.fail(Stage::M6, &e.to_string()); e })?;
            mf.outputs = outs.clone();
            for s in [Stage::M2, Stage::M3, Stage::M4, Stage::M5] { mf.skip(s, "无字幕帧")?; }
            mf.finish(Stage::M1, "detection/frames.json")?;
            mf.finish(Stage::M6, &outs.join(", "))?;
            mf.complete()?;
            return Ok("告警: ROI 内未检测到字幕，已输出空 SRT".into());
        }
        let frames = out.frames;
        mf.finish(Stage::M1, "detection/frames.json")?;

        mf.start(Stage::M2)?;
        let (set, imgs, stats) = builder
            .finish(wd, debug)
            .map_err(|e| { let _ = mf.fail(Stage::M2, &e.to_string()); e })?;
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
                mf.start(Stage::M2)?;
                let (set, stats) = hse_strip::build_strips_with_density(
                    &frames, &wd.source_frames(), &wd.cleared_images(), &cfg.strip,
                    &cfg.recognition.ocr_density, wd,
                    |p| { let _ = mf.set_progress(Stage::M2, p); },
                ).map_err(|e| { let _ = mf.fail(Stage::M2, &e.to_string()); e })?;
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
        mf.start(Stage::M3)?;
        let set = if let Some(imgs) = &strip_images {
            let (g, gis) = hse_grid::pack_grids_with_images(&strips, imgs, &cfg.grid, wd, debug)
                .map_err(|e| { let _ = mf.fail(Stage::M3, &e.to_string()); e })?;
            grid_images = Some(gis);
            g
        } else {
            hse_grid::pack_grids(&strips, &wd.root, &cfg.grid, wd)
                .map_err(|e| { let _ = mf.fail(Stage::M3, &e.to_string()); e })?
        };
        mf.finish(Stage::M3, "grids/grids.json")?;
        set
    };

    // ---- M4 识别 ----
    let recognition: RecognitionResult = if mf.is_done(Stage::M4) && wd.results_json().is_file() {
        wd.load_json(&wd.results_json())?
    } else {
        mf.start(Stage::M4)?;
        let log_dir = if debug { Some(wd.logs()) } else { None };
        let mut engine = hse_recognize::build_recognizer(&cfg.recognition, log_dir.as_deref())
            .map_err(|e| { let _ = mf.fail(Stage::M4, &e.to_string()); e })?;
        let res = if let Some(gis) = &grid_images {
            hse_recognize::recognize_grids_with_images(
                &grids, gis, &cfg.recognition, wd, engine.recognizer.as_mut(),
                |p| { let _ = mf.set_progress(Stage::M4, p); },
            )
        } else {
            hse_recognize::recognize_grids(
                &grids, &cfg.recognition, wd, engine.recognizer.as_mut(),
                |p| { let _ = mf.set_progress(Stage::M4, p); },
            )
        };
        let result = res.map_err(|e| { let _ = mf.fail(Stage::M4, &e.to_string()); e })?;
        let review = result.items.iter().filter(|i| i.review_required).count();
        if review > 0 { mf.warn(format!("{review} 条字幕标记 review_required"))?; }
        mf.finish(Stage::M4, "recognition/results.json")?;
        result
    };

    // ---- M5 后处理 ----
    let final_subs = if mf.is_done(Stage::M5) && wd.merged_json().is_file() {
        wd.load_json(&wd.merged_json())?
    } else {
        mf.start(Stage::M5)?;
        let subs = hse_post::postprocess(&recognition, &strips, &cfg.post, &cfg.video, &cfg.output.language, wd)
            .map_err(|e| { let _ = mf.fail(Stage::M5, &e.to_string()); e })?;
        mf.finish(Stage::M5, "post/merged.json")?;
        subs
    };

    // ---- M6 输出 ----
    mf.start(Stage::M6)?;
    let outputs = hse_output::write_outputs(&final_subs, &cfg.output.formats, &cfg.output.encoding, wd)
        .map_err(|e| { let _ = mf.fail(Stage::M6, &e.to_string()); e })?;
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
fn run_detection_stream(
    video: &Path,
    meta: &VideoMeta,
    roi: Roi,
    cfg: &Config,
    wd: &WorkDir,
    debug: bool,
    mf: &mut Manifest,
    on_frame: impl FnMut(&FrameRecord, RgbImage, GrayImage) -> Result<()>,
) -> Result<hse_detect::DetectionOutput> {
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
        video, meta, roi, &cfg.detection, &cfg.decode, wd, debug, on_frame, |p| {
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
