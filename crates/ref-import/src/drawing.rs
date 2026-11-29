//! Qt drawing decoder. Unknown payloads are reported and preserved in the source.
use anyhow::{Result, ensure};
use ref_editor::{Kind, Node};
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(
            n <= self.bytes.len().saturating_sub(self.pos),
            "Truncated drawing"
        );
        let out = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into()?))
    }
    fn f64(&mut self) -> Result<f64> {
        let n = f64::from_be_bytes(self.take(8)?.try_into()?);
        ensure!(
            n.is_finite() && n.abs() <= 1e8,
            "Invalid drawing coordinate"
        );
        Ok(n)
    }
}
pub fn nodes(drawing: &ref_pur::PurDrawing, m: [f64; 6], index: usize) -> Result<Vec<Node>> {
    let mut r = Reader {
        bytes: &drawing.strokes,
        pos: 0,
    };
    ensure!(
        r.u32()? == 1024 && r.take(1)? == [0],
        "Unknown drawing variant"
    );
    let len = r.u32()? as usize;
    ensure!(
        r.take(len)? == b"QList<GraphicsDrawItem::Stroke>\0",
        "Unknown drawing type"
    );
    let count = r.u32()? as usize;
    ensure!(count <= 10000, "Too many drawing strokes");
    let mut result = vec![];
    let scale = m[0].hypot(m[1]);
    let sy = m[2].hypot(m[3]);
    ensure!(
        scale > 1e-10
            && (scale - sy).abs() <= scale * 1e-6
            && (m[0] * m[2] + m[1] * m[3]).abs() <= scale * sy * 1e-6,
        "Drawing has a nonuniform/sheared pen transform"
    );
    let transform = |x: f64, y: f64| [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]];
    for stroke in 0..count {
        let version = r.take(1)?[0];
        if version <= 99 {
            r.pos -= 1;
        }
        ensure!(r.take(1)? == [1], "Unsupported drawing color space");
        let a = (r.u16()? / 257) as u8;
        let red = (r.u16()? / 257) as u8;
        let green = (r.u16()? / 257) as u8;
        let blue = (r.u16()? / 257) as u8;
        r.u16()?;
        let width = r.f64()? * scale;
        ensure!((0. ..=4096.).contains(&width), "Invalid pen width");
        let count = r.u32()? as usize;
        ensure!(count <= 100000, "Drawing path too long");
        let mut elements = Vec::with_capacity(count);
        for _ in 0..count {
            elements.push((r.u32()?, r.f64()?, r.f64()?));
        }
        if count > 0 {
            r.take(8)?;
        }
        r.take(16)?;
        let style = if version > 99 { r.u32()? } else { 0 };
        ensure!(style == 0, "Unsupported drawing brush style {style}");
        let mut subpaths: Vec<Vec<[f64; 2]>> = vec![];
        let mut points: Vec<[f64; 2]> = vec![];
        let mut i = 0;
        while i < elements.len() {
            let (kind, x, y) = elements[i];
            match kind {
                0 => {
                    if !points.is_empty() {
                        subpaths.push(std::mem::take(&mut points));
                    }
                    points.push(transform(x, y));
                    i += 1;
                }
                1 => {
                    points.push(transform(x, y));
                    i += 1;
                }
                2 => {
                    ensure!(
                        i + 2 < elements.len()
                            && elements[i + 1].0 == 3
                            && elements[i + 2].0 == 3
                            && !points.is_empty(),
                        "Malformed drawing curve"
                    );
                    let p0 = *points.last().unwrap();
                    let p1 = transform(x, y);
                    let p2 = transform(elements[i + 1].1, elements[i + 1].2);
                    let p3 = transform(elements[i + 2].1, elements[i + 2].2);
                    let length = (p1[0] - p0[0]).hypot(p1[1] - p0[1])
                        + (p2[0] - p1[0]).hypot(p2[1] - p1[1])
                        + (p3[0] - p2[0]).hypot(p3[1] - p2[1]);
                    let steps = (length / 4.).ceil().clamp(12., 512.) as usize;
                    for step in 1..=steps {
                        let t = step as f64 / steps as f64;
                        let u = 1. - t;
                        points.push([
                            u * u * u * p0[0]
                                + 3. * u * u * t * p1[0]
                                + 3. * u * t * t * p2[0]
                                + t * t * t * p3[0],
                            u * u * u * p0[1]
                                + 3. * u * u * t * p1[1]
                                + 3. * u * t * t * p2[1]
                                + t * t * t * p3[1],
                        ]);
                    }
                    i += 3;
                }
                _ => anyhow::bail!("Unknown drawing element"),
            }
        }
        if !points.is_empty() {
            subpaths.push(points);
        }
        for (subpath, points) in subpaths.into_iter().enumerate() {
            let x = points.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
            let y = points.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
            let w = points.iter().map(|p| p[0] - x).fold(1., f64::max);
            let h = points.iter().map(|p| p[1] - y).fold(1., f64::max);
            let mut n = super::node(format!("pur-drawing-{index}-{stroke}-{subpath}"));
            n.kind = Kind::Path;
            n.x = x;
            n.y = y;
            n.width = w;
            n.height = h;
            n.points = points.into_iter().map(|p| [p[0] - x, p[1] - y]).collect();
            n.stroke = super::rgba_color([red, green, blue, a]);
            n.stroke_width = width;
            n.name = drawing.name.clone();
            n.opacity = drawing.opacity.clamp(0., 1.);
            n.locked = drawing.locked;
            n.comment = drawing.comment.clone().unwrap_or_default();
            result.push(n);
        }
    }
    ensure!(r.pos == r.bytes.len(), "Unknown trailing drawing data");
    Ok(result)
}
