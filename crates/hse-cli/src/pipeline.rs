//! M0→M6 编排状态机：断点续跑、软字幕短路、无字幕告警、异常降级。

use std::path::Path;

use hse_core::config::{Config, Roi};
use hse_core::contract::{FinalSubtitles, GridSet, RecognitionResult, StripSet, VideoMeta};
use hse_core::error::{HseError, Result};
use hse_core::manifest::{Manifest, Stage};
use hse_core::timeutil;
use hse_core::workdir::WorkDir;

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

    let video = Path::new(&cfg.video);
    let task_id = format!("hse-{}", timeutil::now_iso8601().replace([':', '-'], "").replace('T', "-").replace('Z', ""));
    let mut mf = Manifest::load_or_create(&wd.manifest(), &task_id, &cfg.video)?;

    // 配置指纹：检测/条带参数影响 M1+，识别/网格/后处理参数影响 M3+。
    // v0.2.0 扩展覆盖精度相关参数，防止改参数后续跑复用旧缓存。
    // v0.3.0 加 imgsrc 版本标记：图像链路由二值掩码改为彩色原帧，
    // 旧工作目录的 cleared_text_images 是掩码、无 source_frames，
    // 必须强制重跑 M1+，否则会把掩码当原帧喂给 OCR（静默劣化）。
    //
    // rgb-v4（BUG-01/04/06/07 修复）：
    //   · ROI 色度对齐 + crop exact=1 + 显式 scale 目标 → 落盘图像不再斜切/错位；
    //   · 探测帧换算分母改用实际宽度 → 窄视频 ROI 位置修正；
    //   · bg_fps 去掉下限 clamp → 长视频背景模型覆盖全片。
    // rgb-v5（次要问题 N1/N2/N5 修复）：
    //   · 水印判定改为「带外前景为主」+ 抑制只作用于字幕带外行 → 首尾字不再被抹；
    //   · 帧时间戳契约显式化 + 帧数自洽告警（CFR 网格）。
    // v4 及更早工作目录里的 source_frames/strips/grids 均为旧启发式产物，
    // 必须整链重跑，不能复用（否则 OCR 仍在读边缘被抹/带条纹的图）。
    let det_hash = format!(
        "imgsrc=rgb-v5;roi={:?};sfps={};pad={};minh={};pw={}",
        cfg.detection.roi, cfg.detection.search_fps, cfg.detection.roi_padding,
        cfg.detection.min_band_height, cfg.detection.probe_frame_width,
    );
    // BUG-05：strip.fps 不再参与时间轴计算（采样间隔改由 frames.json 实测推导），
    // 从指纹里移除，避免用户调它却触发无意义的 M2+ 重跑。
    // fg-masked-v5（N4 修复）：compose_grid 不再用边缘像素延展填充小帧，
    // 条带图像内容变化，旧 strips/grids 必须重跑。
    let strip_hash = format!(
        "dedup=fg-masked-v5;timing=measured-v1;ph={};ssim={};cells={};mw={};mf={}",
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
    if mf.check_config_hash(&hash, &det_hash, &strip_hash)? {
        mf.warn("配置变化，已重置受影响阶段的缓存重新执行")?;
    }

    // BUG-04：ROI 候选的坐标换算依赖 M0 探测帧的实际宽度。
    // check_config_hash 的 detect_hash 只重置 M1–M6，**不重置 M0**，
    // 于是旧工作目录里的 roi_candidates.json 仍是按错误分母算出的错位候选。
    // 这里在指纹版本推进时显式失效 M0，让候选与元数据一并重算。
    //
    // 仅对**已有**工作目录生效：全新任务的 manifest 里 M0 本就是 pending，
    // 无需重置，也不该给用户抛一条无意义的告警。
    // N1~N5 修复均不改变 M0 的探测帧与 ROI 候选，故预检版本保持 rgb-v4：
    // 已有 v4 目录跳过 M0、只重跑 M1+；更早的目录仍由上面的分支失效 M0。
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
        // 探测帧 + ROI 候选
        let probes = hse_video::decode::extract_probe_frames_sized(
            video, m.duration, 16, cfg.detection.probe_frame_width, &wd.probe_frames(),
            Some((m.width, m.height)),
        ).map_err(|e| { let _ = mf.fail(Stage::M0, &e.to_string()); e })?;
        let gray: Vec<_> = probes.iter().map(|(_, g, _)| g.clone()).collect();
        // BUG-04 修复：换算分母用**探测帧实际宽度**，不是配置值。
        // 视频宽 < probe_frame_width 时抽帧「只缩不涨」，实际宽就是视频宽；
        // 旧实现用配置值作分母得到 scale<1，把候选带 y/height 反向压缩。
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
            // BUG-01/07：候选 ROI 统一色度对齐，落盘值即 ffmpeg 实际裁剪值
            raw.clamp_to(m.width, m.height)?.align_chroma()
        }).collect();
        wd.save_json(&wd.preflight().join("roi_candidates.json"), &scaled)?;
        mf.finish(Stage::M0, "video.meta.json")?;
        m
    };

    // 软字幕短路（FR-M0-01）
    if meta.has_soft_sub {
        let out_srt = wd.output().join("subtitles.srt");
        // BUG-03：用真实 ffmpeg 流序号，不能写死 0 ——
        // 若首条 subtitle 是 PGS/DVD 图形字幕，`-map 0:s:0` 会命中它，
        // `-c:s srt` 无法转换，导出失败或产出空 SRT。
        let idx = meta.subtitle_streams.first().map(|s| s.index).unwrap_or(0);
        hse_video::export_soft_sub(video, idx, &out_srt)?;
        for s in [Stage::M1, Stage::M2, Stage::M3, Stage::M4, Stage::M5, Stage::M6] {
            mf.skip(s, "软字幕直接导出")?;
        }
        mf.complete()?;
        return Ok(format!("检测到软字幕轨，已直接导出: {}", out_srt.display()));
    }

    // 磁盘预检（FR-ERR-08）
    wd.check_disk_space(meta.duration, cfg.detection.search_fps)?;

    // ---- M1 检测 ----
    let frames = if mf.is_done(Stage::M1) && wd.frames_json().is_file() {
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
                hse_output::write_outputs(&empty, &cfg.output.formats, &cfg.output.encoding, wd)?;
                for s in [Stage::M1, Stage::M2, Stage::M3, Stage::M4, Stage::M5] { mf.skip(s, "无字幕带")?; }
                mf.finish(Stage::M6, "output/subtitles.srt")?;
                mf.complete()?;
                return Ok("告警: 未检测到字幕带，已输出空 SRT".into());
            }
        };
        // VSF 外挂（FR-M1-01）：配置了且可用则走 VSF，失败降级 native（FR-ERR-02）
        let out = run_detection(video, &meta, roi, cfg, wd, &mut mf)?;
        for w in &out.warnings { mf.warn(w.clone())?; }
        if out.frames.iter().all(|f| !f.has_subtitle) {
            mf.warn("no_subtitle_detected: ROI 内无字幕帧")?;
            let empty = FinalSubtitles { video: cfg.video.clone(), language: cfg.output.language.clone(), subtitles: vec![] };
            hse_output::write_outputs(&empty, &cfg.output.formats, &cfg.output.encoding, wd)?;
            for s in [Stage::M2, Stage::M3, Stage::M4, Stage::M5] { mf.skip(s, "无字幕帧")?; }
            mf.finish(Stage::M1, "detection/frames.json")?;
            mf.finish(Stage::M6, "output/subtitles.srt")?;
            mf.complete()?;
            return Ok("告警: ROI 内未检测到字幕，已输出空 SRT".into());
        }
        mf.finish(Stage::M1, "detection/frames.json")?;
        out.frames
    };

    // ---- M2 条带 ----
    let strips: StripSet = if mf.is_done(Stage::M2) && wd.strips_json().is_file() {
        wd.load_json(&wd.strips_json())?
    } else {
        mf.start(Stage::M2)?;
        // v0.3.0：原帧目录（彩色，送 OCR）+ 掩码目录（仅前景加权去重）
        let (set, stats) = hse_strip::build_strips(
            &frames, &wd.source_frames(), &wd.cleared_images(), &cfg.strip, wd,
            |p| { let _ = mf.set_progress(Stage::M2, p); },
        ).map_err(|e| { let _ = mf.fail(Stage::M2, &e.to_string()); e })?;
        tracing::info!(dedup_ratio = 1.0 - stats.kept_frames as f64 / stats.input_frames.max(1) as f64, "去重统计");
        mf.finish(Stage::M2, "strips/strips.json")?;
        set
    };

    // ---- M3 网格 ----
    let grids: GridSet = if mf.is_done(Stage::M3) && wd.grids_json().is_file() {
        wd.load_json(&wd.grids_json())?
    } else {
        mf.start(Stage::M3)?;
        let set = hse_grid::pack_grids(&strips, &wd.root, &cfg.grid, wd)
            .map_err(|e| { let _ = mf.fail(Stage::M3, &e.to_string()); e })?;
        mf.finish(Stage::M3, "grids/grids.json")?;
        set
    };

    // ---- M4 识别 ----
    let recognition: RecognitionResult = if mf.is_done(Stage::M4) && wd.results_json().is_file() {
        wd.load_json(&wd.results_json())?
    } else {
        mf.start(Stage::M4)?;
        let mut engine = hse_recognize::build_recognizer(&cfg.recognition, &wd.logs())
            .map_err(|e| { let _ = mf.fail(Stage::M4, &e.to_string()); e })?;
        let result = hse_recognize::recognize_grids(
            &grids, &cfg.recognition, wd, engine.recognizer.as_mut(),
            |p| { let _ = mf.set_progress(Stage::M4, p); },
        ).map_err(|e| { let _ = mf.fail(Stage::M4, &e.to_string()); e })?;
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
    mf.finish(Stage::M6, &outputs.join(", "))?;
    if final_subs.subtitles.is_empty() {
        mf.warn("最终字幕为空")?;
    }
    mf.complete()?;
    Ok(format!("完成: {} 条字幕 → {}", final_subs.subtitles.len(), outputs.join(", ")))
}

/// ROI 决策：用户配置 > M0 候选第一名。
///
/// BUG-01/07：两条来源都必须经 `align_chroma()` —— 用户手选框（GUI 拖拽 /
/// CLI 配置）与旧工作目录里的候选都可能是奇数坐标/尺寸。虽然 decode 侧
/// 已用 `crop ... exact=1` 保证名义值==实际输出，但对齐到偶数仍是必要的：
/// ① 与 yuv420p 色度平面天然对齐，避免半像素色度偏移（BUG-07）；
/// ② 让 roi.json 记录的值与任何 ffmpeg 版本下的裁剪结果都一致。
fn resolve_roi(cfg: &Config, meta: &VideoMeta, wd: &WorkDir) -> Result<Option<Roi>> {
    if let Some(r) = cfg.detection.roi {
        return Ok(r.clamp_to(meta.width, meta.height).and_then(|c| c.align_chroma()));
    }
    let cand_path = wd.preflight().join("roi_candidates.json");
    if cand_path.is_file() {
        let cands: Vec<Roi> = wd.load_json(&cand_path)?;
        // 旧缓存里的候选可能未对齐（v0.3.0 及更早），此处兜底再对齐一次
        return Ok(cands.into_iter().next()
            .and_then(|c| c.clamp_to(meta.width, meta.height))
            .and_then(|c| c.align_chroma()));
    }
    Ok(None)
}

/// M1 检测：VSF 优先（若配置且存在），失败降级 native（FR-ERR-02）。
/// 注意：VSF 输出目录结构与 native 不同，当前版本 VSF 路径仅做调用封装与日志，
/// 产物解析待 M-B2 补齐；为保证下游可用，VSF 失败或缺失时一律走 native。
fn run_detection(
    video: &Path,
    meta: &VideoMeta,
    roi: Roi,
    cfg: &Config,
    wd: &WorkDir,
    mf: &mut Manifest,
) -> Result<hse_detect::DetectionOutput> {
    if cfg.detection.engine == "vsf" {
        if let Some(vsf) = &cfg.detection.vsf_path {
            if Path::new(vsf).is_file() {
                match run_vsf(video, roi, cfg, wd, vsf) {
                    Ok(()) => {
                        // TODO(M-B2): 解析 VSF RGBImages/cleared_text_images 产物为 frames.json。
                        // 当前版本先降级 native 保证流程闭环，VSF 结果仅作对照留存。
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
    hse_detect::detect_native(video, meta, roi, &cfg.detection, wd, |p| {
        let _ = mf.set_progress(Stage::M1, p);
    })
}

/// VideoSubFinder 命令行封装（FR-M1-01，参数见设计文档 §10.2）。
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
