//! Print a `.pur` layout summary (bounds, texts) to plan rect screenshots.
//!
//! cargo run -p ref-pur --example dump -- [in.pur] [max_texts]

use anyhow::Result;
use ref_pur::read;
use std::path::PathBuf;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let input = PathBuf::from(
        args.first()
            .map_or("fixtures/9682_ArtDirection_v1.pur", String::as_str),
    );
    let max_texts: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(40);
    let board = read(&input)?;
    let mut xs: Vec<f64> = Vec::new();
    let mut ys: Vec<f64> = Vec::new();
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for i in &board.images {
        if !i.placed {
            continue;
        }
        let (w, h) = match image::load_from_memory(&i.bytes) {
            Ok(d) => (d.width() as f64, d.height() as f64),
            Err(_) => (100.0, 100.0),
        };
        let c = i.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
        let (bw, bh) = (
            (c[2] as f64) * w * i.scale_x.abs(),
            (c[3] as f64) * h * i.scale_y.abs(),
        );
        x0 = x0.min(i.x);
        y0 = y0.min(i.y);
        x1 = x1.max(i.x + bw);
        y1 = y1.max(i.y + bh);
        xs.push(i.x);
        xs.push(i.x + bw);
        ys.push(i.y);
        ys.push(i.y + bh);
    }
    for t in &board.texts {
        xs.push(t.x);
        xs.push(t.x + t.w);
        ys.push(t.y);
        ys.push(t.y + t.h);
    }
    println!(
        "images {} (placed {}), texts {}",
        board.images.len(),
        board.images.iter().filter(|i| i.placed).count(),
        board.texts.len()
    );
    if xs.iter().all(|v| v.is_finite()) {
        println!(
            "bbox all: x {:.0}..{:.0}  y {:.0}..{:.0}",
            xs.iter().cloned().fold(f64::INFINITY, f64::min),
            xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
            ys.iter().cloned().fold(f64::INFINITY, f64::min),
            ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        );
    }
    println!("bbox images: x {x0:.0}..{x1:.0}  y {y0:.0}..{y1:.0}");
    println!("warnings {}", board.warnings.len());
    for w in board.warnings.iter().take(6) {
        println!("  warn: {w}");
    }
    println!("--- first {max_texts} texts (x y w h size color bg align pad fixed) ---");
    for (n, t) in board.texts.iter().enumerate().take(max_texts) {
        let align = t.paras.first().map_or(0, |p| p.align);
        println!(
            "#{n} ({:.0},{:.0}) {}x{} size {} color {:?} bg {:?} align {align} pad {:.0} fixed {} | {}",
            t.x,
            t.y,
            t.w,
            t.h,
            t.size,
            t.color,
            t.background,
            t.padding,
            t.fixed_size,
            t.text.replace('\n', " ⏎ ")
        );
    }
    Ok(())
}
