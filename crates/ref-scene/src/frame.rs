//! Writes the canvas frame format described in docs/native-canvas.md.
pub const ROOT: u32 = 0;
pub struct Node { pub id: u32, pub parent: u32, pub kind: u8, pub visible: bool, pub z: f64, pub order: u32, pub m: [f64; 6], pub alpha: f32 }
#[derive(Clone, Copy)]
pub enum Shape<'a> { Rect([f32; 4]), Round([f32; 4], f32), Ellipse([f32; 4]), Path(&'a [[f64; 2]]), Paths(&'a [(bool, Vec<[f64; 2]>)]), WindingPaths(&'a [(bool, Vec<[f64; 2]>)]) }
pub struct Draw<'a> { pub shape: Shape<'a>, pub fill: u32, pub stroke: u32, pub width: f32 }
pub struct Run<'a> { pub text: &'a str, pub family: &'a str, pub size: f32, pub weight: u16, pub italic: bool, pub color: u32, pub spacing: f32, pub x: f32, pub baseline: f32 }
pub struct Picture<'a> {
    pub source: &'a str,
    pub media: u8,
    pub size: [f32; 2],
    pub crop: [f32; 4],
    pub flags: u8,
    /// 0 = rectangular crop, 1 = ellipse, 2 = lasso.
    pub crop_shape: u8,
    pub crop_mask: Option<&'a [[f64; 2]]>,
    pub adjust: Option<&'a ref_editor::ImageAdjust>,
    pub radius: f32,
}

pub struct Frame(Vec<u8>);
impl Frame {
    pub fn new(seq: u32, width: f32, height: f32, dpr: f32, clear: u32, dark_canvas: bool) -> Self {
        let mut f = Self(Vec::with_capacity(4096));
        f.u32(0x4643_524d).u32(1).u32(seq).f32(width).f32(height).f32(dpr).u32(if dark_canvas { 2 } else { 0 }).u32(clear);
        f
    }
    /// Marks the frame see-through (header flag 4): the renderer clears to nothing and the layer stops being opaque.
    pub fn transparent(mut self) -> Self { self.0[24] |= 4; self }
    /// Packs the whole-view GPU shader filter mode (`0..=6`) and parameter (`0..=255`) into header flags.
    pub fn view_filter(mut self, mode: u8, param: u8) -> Self {
        let mut flags = u32::from_le_bytes(self.0[24..28].try_into().unwrap());
        flags = (flags & !0x0000_ff38) | ((u32::from(mode) & 7) << 3) | (u32::from(param) << 8);
        self.0[24..28].copy_from_slice(&flags.to_le_bytes());
        self
    }
    fn u8(&mut self, v: u8) -> &mut Self { self.0.push(v); self }
    fn u16(&mut self, v: u16) -> &mut Self { self.0.extend(v.to_le_bytes()); self }
    fn u32(&mut self, v: u32) -> &mut Self { self.0.extend(v.to_le_bytes()); self }
    fn f32(&mut self, v: f32) -> &mut Self { self.0.extend(v.to_le_bytes()); self }
    fn f64(&mut self, v: f64) -> &mut Self { self.0.extend(v.to_le_bytes()); self }
    fn str(&mut self, v: &str) -> &mut Self { self.u32(v.len() as u32); self.0.extend(v.as_bytes()); self }
    pub fn reset(&mut self) { self.u8(9); }
    pub fn node(&mut self, n: &Node) {
        self.u8(1).u32(n.id).u32(n.parent).u8(n.kind).u8(n.visible as u8).f64(n.z).u32(n.order);
        for v in n.m { self.f64(v); }
        self.f32(n.alpha).u32(0xffff_ffff);
    }
    pub fn graphics(&mut self, id: u32, draws: &[Draw]) {
        self.u8(3).u32(id).u32(draws.len() as u32);
        for draw in draws {
            match draw.shape {
                Shape::Rect(r) => { self.u8(0); for v in r { self.f32(v); } }
                Shape::Round(r, radius) => { self.u8(1); for v in r { self.f32(v); } self.f32(radius); }
                Shape::Ellipse(r) => { self.u8(2); for v in r { self.f32(v); } }
                Shape::Path(points) => {
                    self.u8(3).u32(1).u8(0).u32(points.len() as u32);
                    for p in points { self.f32(p[0] as f32).f32(p[1] as f32); }
                }
                Shape::Paths(paths) | Shape::WindingPaths(paths) => {
                    let tag = if matches!(draw.shape, Shape::WindingPaths(_)) { 5 } else { 3 };
                    self.u8(tag).u32(paths.len() as u32);
                    for (closed, points) in paths {
                        self.u8(*closed as u8).u32(points.len() as u32);
                        for p in points { self.f32(p[0] as f32).f32(p[1] as f32); }
                    }
                }
            }
            self.u32(draw.fill).u32(draw.stroke).f32(draw.width);
        }
    }
    pub fn image(&mut self, id: u32, p: &Picture) {
        self.u8(4).u32(id).u8(0).u8(p.media).str(p.source).u32(16384).u32(16384).f32(p.size[0]).f32(p.size[1]);
        for v in p.crop { self.f32(v); }
        let valid_lasso = p.crop_shape == 2
            && p.crop_mask.is_some_and(|points| (3..=4096).contains(&points.len())
                && points.iter().all(|p| p[0].is_finite() && p[1].is_finite()
                    && (0.0..=1.0).contains(&p[0]) && (0.0..=1.0).contains(&p[1])));
        let flags = p.flags | if p.crop_shape == 1 { 0x10 } else if valid_lasso { 0x20 } else { 0 };
        let adjust = p.adjust.filter(|adjust| !adjust.is_identity());
        self.u8(flags | if adjust.is_some() { 0x08 } else { 0 });
        if let Some(adjust) = adjust {
            for value in adjust.parameters() { self.f32(value); }
        }
        if valid_lasso {
            let points = p.crop_mask.expect("validated lasso mask");
            self.u32(points.len() as u32);
            for point in points { self.f32(point[0] as f32).f32(point[1] as f32); }
        }
        self.f32(p.radius);
    }
    pub fn text(&mut self, id: u32, runs: &[Run]) {
        self.u8(5).u32(id).u32(runs.len() as u32);
        for r in runs {
            self.str(r.text).str(r.family).f32(r.size).u16(r.weight).u8(r.italic as u8).u32(r.color).f32(r.spacing).f32(r.x).f32(r.baseline);
        }
    }
    pub fn grid(&mut self, id: u32, style: u8, size: [f32; 2], spacing: f32, offset: [f32; 2]) {
        self.u8(6).u32(id).u8(style).f32(size[0]).f32(size[1]).f32(spacing).f32(offset[0]).f32(offset[1]);
    }
    pub fn finish(mut self) -> Vec<u8> { self.u8(8); self.0 }
}

/// `#rgb`, `#rrggbb` or `#rrggbbaa` as 0xRRGGBBAA. Anything else is transparent.
pub fn color(value: &str) -> u32 {
    let Some(hex) = value.strip_prefix('#') else { return 0 };
    let Ok(n) = u32::from_str_radix(hex, 16) else { return 0 };
    match hex.len() {
        3 => { let (r, g, b) = (n >> 8 & 15, n >> 4 & 15, n & 15); r * 17 << 24 | g * 17 << 16 | b * 17 << 8 | 255 }
        6 => n << 8 | 255,
        8 => n,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_adjust_round_trips_before_lasso_and_radius() {
        use ref_canvas::protocol::{Content, Op, decode};

        let mask = [[0., 0.], [1., 0.], [0., 1.]];
        let encode = |adjust| {
            let mut frame = Frame::new(1, 640., 480., 2., 0, false);
            frame.image(7, &Picture {
                source: "asset", media: 0, size: [100., 80.], crop: [0.25, 0.125, 0.5, 0.75], flags: 1,
                crop_shape: 2, crop_mask: Some(&mask), adjust, radius: 4.,
            });
            frame.reset();
            frame.finish()
        };
        let adjust = ref_editor::ImageAdjust {
            exposure: 0.125, contrast: 0.25, highlights: -0.125, shadows: 0.375,
            saturation: -0.25, temperature: -0.375, tint: 0.5, sepia: 0.625,
            sharpness: -0.5, levels_black: 0.125, levels_mid: 0.375, levels_white: 0.875,
        };
        let plain = encode(None);
        let identity = ref_editor::ImageAdjust::default();
        assert_eq!(encode(Some(&identity)), plain);
        let bytes = encode(Some(&adjust));
        assert_eq!(bytes.len(), plain.len() + 48);

        let frame = decode(&bytes).unwrap();
        let [Op::Content(7, Content::Image(image)), Op::Reset] = frame.ops.as_slice()
            else { panic!("expected an image and reset"); };
        assert_eq!(image.flags, 0x29);
        assert_eq!(image.adjust, Some([0.125, 0.25, -0.125, 0.375, -0.25, -0.375, 0.5, 0.625, -0.5, 0.125, 0.375, 0.875]));
        assert_eq!(image.lasso.as_deref(), Some(mask.map(|p| p.map(|v| v as f32)).as_slice()));
        assert_eq!(image.radius, 4.);
    }

    #[test]
    fn markup_render_image_masks_round_trip_before_radius() {
        let mask = [[0.1, 0.2], [0.9, 0.2], [0.5, 0.8]];
        let mut frame = Frame::new(1, 640., 480., 2., 0, false);
        for crop_shape in [1, 2] {
            frame.image(7, &Picture {
                source: "asset", media: 0, size: [100., 80.], crop: [0.25, 0.125, 0.5, 0.75], flags: 1,
                crop_shape, crop_mask: (crop_shape == 2).then_some(&mask), adjust: None, radius: 4.,
            });
        }
        let decoded = ref_canvas::protocol::decode(&frame.finish()).expect("shaped frame decodes");
        let mask = mask.map(|p| p.map(|v| v as f32));
        for (op, (flags, mask)) in decoded.ops.iter().zip([(0x11, None), (0x21, Some(mask.as_slice()))]) {
            let ref_canvas::protocol::Op::Content(7, ref_canvas::protocol::Content::Image(image)) = op else { panic!("expected image") };
            assert_eq!(image.flags, flags);
            assert_eq!(image.crop, [0.25, 0.125, 0.5, 0.75]);
            assert_eq!(image.lasso.as_deref(), mask);
            assert_eq!(image.radius, 4.);
        }
    }
}
