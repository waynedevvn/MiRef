//! Composite a `.pur` layout to PNG to compare against a PureRef export.
//!
//! cargo run -p ref-pur --example render -- [in.pur] [out.png] [x0,y0,x1,y1] [width]
//! Defaults: the fixture, pur-render.png, the overview sheet (0,0,6400,3600), 3840 px.
//! Notes are drawn as their box outlines (no font rasteriser here).

use anyhow::Result;
use image::{Rgba, RgbaImage};
use ref_pur::read;
use std::path::PathBuf;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let input = PathBuf::from(args.first().map_or("fixtures/9682_ArtDirection_v1.pur", String::as_str));
    let output = PathBuf::from(args.get(1).map_or("pur-render.png", String::as_str));
    let rect: Vec<f64> = args.get(2).map_or("0,0,6400,3600", String::as_str).split(',').map(|s| s.trim().parse().unwrap_or(0.0)).collect();
    let (rx0, ry0, rx1, ry1) = (rect[0], rect[1], rect[2], rect[3]);
    let width: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(3840);
    let k = width as f64 / (rx1 - rx0);
    let height = ((ry1 - ry0) * k).round() as u32;
    let board = read(&input)?;
    for w in &board.warnings {
        eprintln!("warning: {w}");
    }
    let mut canvas = RgbaImage::from_pixel(width, height, Rgba([40, 40, 40, 255]));
    let mut order: Vec<(f64, usize, bool)> = board.images.iter().enumerate().filter(|(_, i)| i.placed).map(|(n, i)| (i.z, n, true)).collect();
    order.extend(board.texts.iter().enumerate().map(|(n, t)| (t.z, n, false)));
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, n, is_img) in order {
        if !is_img {
            let t = &board.texts[n];
            let (x0, y0, x1, y1) = ((t.x - rx0) * k, (t.y - ry0) * k, (t.x + t.w - rx0) * k, (t.y + t.h - ry0) * k);
            let c = Rgba(t.color);
            for x in x0.max(0.0) as u32..(x1.min(width as f64 - 1.0).max(0.0) as u32) {
                for y in [y0, y1] {
                    if y >= 0.0 && y < height as f64 {
                        canvas.put_pixel(x, y as u32, c);
                    }
                }
            }
            for y in y0.max(0.0) as u32..(y1.min(height as f64 - 1.0).max(0.0) as u32) {
                for x in [x0, x1] {
                    if x >= 0.0 && x < width as f64 {
                        canvas.put_pixel(x as u32, y, c);
                    }
                }
            }
            continue;
        }
        let i = &board.images[n];
        let src = image::load_from_memory(&i.bytes)?.to_rgba8();
        let (w, h) = (src.width() as f64, src.height() as f64);
        let c = i.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]).map(f64::from);
        let (cx0, cy0, cx1, cy1) = (c[0] * w, c[1] * h, (c[0] + c[2]) * w, (c[1] + c[3]) * h);
        let (bw, bh) = ((cx1 - cx0) * i.scale_x.abs(), (cy1 - cy0) * i.scale_y.abs());
        let (ccx, ccy) = (i.x + bw / 2.0, i.y + bh / 2.0);
        let (s, co) = i.rotation.to_radians().sin_cos();
        let r = (bw * bw + bh * bh).sqrt() / 2.0;
        let (px0, py0) = (((ccx - r - rx0) * k).floor().max(0.0) as u32, ((ccy - r - ry0) * k).floor().max(0.0) as u32);
        let (px1, py1) = (((ccx + r - rx0) * k).ceil().min(width as f64) as u32, ((ccy + r - ry0) * k).ceil().min(height as f64) as u32);
        for py in py0..py1 {
            for px in px0..px1 {
                let (wx, wy) = ((px as f64 + 0.5) / k + rx0 - ccx, (py as f64 + 0.5) / k + ry0 - ccy);
                let (lx, ly) = (wx * co + wy * s, -wx * s + wy * co);
                let (u, v) = ((cx0 + cx1) / 2.0 + lx / i.scale_x, (cy0 + cy1) / 2.0 + ly / i.scale_y);
                if u < cx0 || v < cy0 || u >= cx1 || v >= cy1 {
                    continue;
                }
                let mut p = src.get_pixel((u as u32).min(src.width() - 1), (v as u32).min(src.height() - 1)).0;
                if i.grayscale {
                    let l = (0.299 * p[0] as f64 + 0.587 * p[1] as f64 + 0.114 * p[2] as f64) as u8;
                    p = [l, l, l, p[3]];
                }
                let a = p[3] as u32;
                let d = canvas.get_pixel_mut(px, py);
                for ch in 0..3 {
                    d.0[ch] = ((p[ch] as u32 * a + d.0[ch] as u32 * (255 - a)) / 255) as u8;
                }
            }
        }
    }
    canvas.save(&output)?;
    eprintln!("{} images ({} placed), {} notes → {}", board.images.len(), board.images.iter().filter(|i| i.placed).count(), board.texts.len(), output.display());
    Ok(())
}
