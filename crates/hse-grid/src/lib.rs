//! hse-grid: M3 网格编排（FR-M3-01~03）。
//! 条带拼成 ≤ max_cols×max_rows 网格，推理调用从 N 压到 ⌈N/cells⌉；
//! 画布为 RGB，底色中性灰 128。runtime=onnx 强制逐条带 1x1，此路径服务 VLM 档。

use std::collections::HashMap;
use std::path::Path;

use hse_core::config::GridConfig;
use hse_core::contract::{GridCell, GridEntry, GridSet, StripSet};
use hse_core::error::{HseError, Result};
use hse_core::workdir::WorkDir;
use image::RgbImage;

/// 打包网格（磁盘条带图输入，保存 PNG）。enabled=false 时每条条带独立成 1x1 网格。
pub fn pack_grids(strips: &StripSet, root: &Path, cfg: &GridConfig, wd: &WorkDir) -> Result<GridSet> {
    let images = if strips.strips.is_empty() {
        HashMap::new()
    } else {
        hse_strip::load_strip_images(strips, root)?
    };
    let (set, _) = pack_grids_with_images(strips, &images, cfg, wd, true)?;
    Ok(set)
}

/// 同 pack_grids，但从内存条带图打包；`save_pngs=false` 时网格图只保留在内存。
pub fn pack_grids_with_images(
    strips: &StripSet,
    images: &HashMap<String, RgbImage>,
    cfg: &GridConfig,
    wd: &WorkDir,
    save_pngs: bool,
) -> Result<(GridSet, HashMap<String, RgbImage>)> {
    if strips.strips.is_empty() {
        let set = GridSet::default();
        wd.save_json(&wd.grids_json(), &set)?;
        return Ok((set, HashMap::new()));
    }
    let per_grid = if cfg.enabled { (cfg.max_rows * cfg.max_cols).max(1) as usize } else { 1 };
    let max_cols = if cfg.enabled { cfg.max_cols.max(1) } else { 1 };

    let mut grids = Vec::new();
    let mut grid_images: HashMap<String, RgbImage> = HashMap::new();
    for (gi, chunk) in strips.strips.chunks(per_grid).enumerate() {
        let grid_id = format!("g{:03}", gi + 1);
        let cols = max_cols.min(chunk.len() as u32).max(1);
        let rows = ((chunk.len() as u32) + cols - 1) / cols;

        // 格尺寸 = 本批条带最大宽高；整体缩放到 target_size 内
        let cw = chunk.iter().filter_map(|s| images.get(&s.strip_id)).map(|i| i.width()).max().unwrap_or(1);
        let ch = chunk.iter().filter_map(|s| images.get(&s.strip_id)).map(|i| i.height()).max().unwrap_or(1);
        let gap = 6u32;
        let mut width = cols * cw + (cols + 1) * gap;
        let mut height = rows * ch + (rows + 1) * gap;
        let scale = if width > cfg.target_size || height > cfg.target_size {
            (cfg.target_size as f64 / width as f64).min(cfg.target_size as f64 / height as f64)
        } else { 1.0 };

        let fill = image::Rgb([128, 128, 128]);
        let mut canvas = if scale < 1.0 {
            width = (width as f64 * scale) as u32;
            height = (height as f64 * scale) as u32;
            RgbImage::from_pixel(width.max(1), height.max(1), fill)
        } else {
            RgbImage::from_pixel(width, height, fill)
        };

        let mut cells = Vec::with_capacity(chunk.len());
        for (ci, s) in chunk.iter().enumerate() {
            let r = ci as u32 / cols;
            let c = ci as u32 % cols;
            let img = images.get(&s.strip_id)
                .ok_or_else(|| HseError::Image(format!("条带图缺失: {}", s.strip_id)))?;
            let ox = ((gap + c * (cw + gap)) as f64 * scale) as u32;
            let oy = ((gap + r * (ch + gap)) as f64 * scale) as u32;
            if scale < 1.0 {
                let tw = ((img.width() as f64) * scale).max(1.0) as u32;
                let th = ((img.height() as f64) * scale).max(1.0) as u32;
                let resized = image::imageops::resize(img, tw, th, image::imageops::FilterType::Triangle);
                blit(&mut canvas, &resized, ox, oy);
            } else {
                blit(&mut canvas, img, ox, oy);
            }
            cells.push(GridCell { row: r + 1, col: c + 1, strip_id: s.strip_id.clone() });
        }
        let name = format!("grid_{:03}.png", gi + 1);
        let image_ref = if save_pngs {
            canvas.save(wd.grids().join(&name))
                .map_err(|e| HseError::Image(format!("网格保存失败: {e}")))?;
            format!("grids/{name}")
        } else {
            format!("mem://{name}")
        };
        grid_images.insert(grid_id.clone(), canvas);
        grids.push(GridEntry {
            grid_id,
            image: image_ref,
            rows,
            cols,
            cells,
        });
    }
    let set = GridSet { grids };
    wd.save_json(&wd.grids_json(), &set)?;
    tracing::info!(strips = strips.strips.len(), grids = set.grids.len(), "M3 网格编排完成");
    Ok((set, grid_images))
}

fn blit(canvas: &mut RgbImage, img: &RgbImage, ox: u32, oy: u32) {
    for y in 0..img.height() {
        for x in 0..img.width() {
            let dx = ox + x;
            let dy = oy + y;
            if dx < canvas.width() && dy < canvas.height() {
                canvas.put_pixel(dx, dy, *img.get_pixel(x, y));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hse_core::contract::StripEntry;

    fn make_strips(dir: &Path, n: usize) -> StripSet {
        let strips_dir = dir.join("strips");
        std::fs::create_dir_all(&strips_dir).unwrap();
        let mut strips = Vec::new();
        for i in 0..n {
            let name = format!("strip_{:04}.png", i + 1);
            RgbImage::from_pixel(100, 20, image::Rgb([0, 0, 0])).save(strips_dir.join(&name)).unwrap();
            strips.push(StripEntry {
                strip_id: format!("s{:04}", i + 1),
                image: format!("strips/{name}"),
                t: i as f64, end_t: i as f64 + 0.5,
                frame_count: 1, rows: 1, cols: 1,
                watermark_overlap: false, short_flash: false, confidence_hint: None,
                group: None,
            });
        }
        StripSet { strips }
    }

    #[test]
    fn packing_and_mapping() {
        let dir = std::env::temp_dir().join(format!("hse_grid_{}", std::process::id()));
        let wd = WorkDir::create(&dir).unwrap();
        let set = make_strips(&dir, 65);
        let cfg = GridConfig::default(); // 10x3 = 30/grid
        let grids = pack_grids(&set, &dir, &cfg, &wd).unwrap();
        assert_eq!(grids.grids.len(), 3); // 30+30+5
        assert_eq!(grids.grids[0].cells.len(), 30);
        assert_eq!(grids.grids[2].cells.len(), 5);
        // 映射一一对应
        let all: Vec<&str> = grids.grids.iter().flat_map(|g| g.cells.iter().map(|c| c.strip_id.as_str())).collect();
        assert_eq!(all.len(), 65);
        assert_eq!(all[0], "s0001");
        assert_eq!(all[64], "s0065");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn per_strip_mode() {
        let dir = std::env::temp_dir().join(format!("hse_grid1_{}", std::process::id()));
        let wd = WorkDir::create(&dir).unwrap();
        let set = make_strips(&dir, 3);
        let cfg = GridConfig { enabled: false, ..Default::default() };
        let grids = pack_grids(&set, &dir, &cfg, &wd).unwrap();
        assert_eq!(grids.grids.len(), 3);
        assert!(grids.grids.iter().all(|g| g.rows == 1 && g.cols == 1));
        std::fs::remove_dir_all(&dir).ok();
    }
}
