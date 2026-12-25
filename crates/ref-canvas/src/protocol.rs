//! Version 1 of docs/native-canvas.md. Decode completely before applying a packet.
use std::fmt;

pub const MAX_PACKET: usize = 32 * 1024 * 1024;
pub const MAX_NODES: usize = 100_000;
const MAX_ELEMENTS: usize = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub &'static str);
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.0) }
}
impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform(pub [f64; 6]);
impl Transform {
    pub const IDENTITY: Self = Self([1., 0., 0., 1., 0., 0.]);
    pub fn then(self, rhs: Self) -> Self {
        let [a,b,c,d,x,y] = self.0;
        let [e,f,g,h,u,v] = rhs.0;
        Self([a*e+c*f, b*e+d*f, a*g+c*h, b*g+d*h, a*u+c*v+x, b*u+d*v+y])
    }
    pub fn point(self, x: f64, y: f64) -> [f64; 2] {
        let [a,b,c,d,tx,ty] = self.0;
        [a*x+c*y+tx, b*x+d*y+ty]
    }
    pub fn inverse(self) -> Option<Self> {
        let [a,b,c,d,x,y] = self.0;
        let det = a*d-b*c;
        if !det.is_finite() || det.abs() < 1e-30 { return None; }
        Some(Self([d/det,-b/det,-c/det,a/det,(c*y-d*x)/det,(b*x-a*y)/det]))
    }
}

#[derive(Clone, Debug)]
pub struct Header {
    pub seq: u32, pub width: f32, pub height: f32, pub dpr: f32,
    pub flags: u32, pub clear: u32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: u32, pub parent: u32, pub kind: u8, pub visible: bool,
    pub z: f64, pub order: u32, pub transform: Transform, pub alpha: f32, pub tint: u32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Subpath { pub closed: bool, pub points: Vec<[f32; 2]> }
#[derive(Clone, Debug, PartialEq)]
pub enum Geometry {
    Rect([f32; 4]), RoundRect([f32; 4], f32), Ellipse([f32; 4]),
    Path { holes: bool, paths: Vec<Subpath> },
    /// A single fill using the non-zero winding rule.
    WindingPath(Vec<Subpath>),
}
#[derive(Clone, Debug, PartialEq)]
pub struct Draw { pub geometry: Geometry, pub fill: u32, pub stroke: u32, pub stroke_width: f32 }
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub source_kind: u8, pub media: u8, pub source: String, pub native: [u32; 2],
    pub size: [f32; 2], pub crop: [f32; 4], pub flags: u8, pub adjust: Option<[f32; 12]>, pub lasso: Option<Vec<[f32; 2]>>, pub radius: f32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct TextRun {
    pub text: String, pub family: String, pub size: f32, pub weight: u16, pub italic: bool,
    pub color: u32, pub spacing: f32, pub x: f32, pub baseline: f32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Grid { pub style: u8, pub size: [f32; 2], pub spacing: f32, pub offset: [f32; 2] }
#[derive(Clone, Debug, PartialEq)]
pub struct Particle { pub rect: [f32; 4], pub color: u32 }
#[derive(Clone, Debug, PartialEq)]
pub enum Content { Empty, Graphics(Vec<Draw>), Image(Image), Text(Vec<TextRun>), Grid(Grid), Particles(Vec<Particle>) }
#[derive(Clone, Debug)]
pub enum Op { Node(Node), Remove(u32), Content(u32, Content), Reset }
#[derive(Clone, Debug)]
pub struct Frame { pub header: Header, pub ops: Vec<Op> }

struct Reader<'a> { bytes: &'a [u8], pos: usize, elements: usize }
impl<'a> Reader<'a> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let end = self.pos.checked_add(N).ok_or(Error("Packet offset overflow"))?;
        let value = self.bytes.get(self.pos..end).ok_or(Error("Truncated canvas packet"))?;
        self.pos = end;
        Ok(value.try_into().unwrap())
    }
    fn u8(&mut self) -> Result<u8, Error> { Ok(self.take::<1>()?[0]) }
    fn u16(&mut self) -> Result<u16, Error> { Ok(u16::from_le_bytes(self.take()?)) }
    fn u32(&mut self) -> Result<u32, Error> { Ok(u32::from_le_bytes(self.take()?)) }
    fn id(&mut self) -> Result<u32, Error> {
        let id = self.u32()?;
        if id == 0 { return Err(Error("Node zero is reserved for the root")); }
        Ok(id)
    }
    fn f32(&mut self) -> Result<f32, Error> {
        let n = f32::from_le_bytes(self.take()?);
        if n.is_finite() { Ok(n) } else { Err(Error("Non-finite canvas number")) }
    }
    fn f64(&mut self) -> Result<f64, Error> {
        let n = f64::from_le_bytes(self.take()?);
        if n.is_finite() && n.abs() <= 1e100 { Ok(n) } else { Err(Error("Invalid canvas transform")) }
    }
    fn positive(&mut self, zero: bool) -> Result<f32, Error> {
        let n = self.f32()?;
        if n < 0. || (!zero && n == 0.) { return Err(Error("Invalid canvas dimension")); }
        Ok(n)
    }
    fn floats<const N: usize>(&mut self) -> Result<[f32; N], Error> {
        let mut values = [0.; N];
        for value in &mut values { *value = self.f32()?; }
        Ok(values)
    }
    fn count(&mut self, min_bytes: usize) -> Result<usize, Error> {
        let n = self.u32()? as usize;
        self.elements = self.elements.checked_add(n).ok_or(Error("Canvas count overflow"))?;
        if self.elements > MAX_ELEMENTS || n > (self.bytes.len()-self.pos)/min_bytes {
            return Err(Error("Canvas count exceeds packet limits"));
        }
        Ok(n)
    }
    fn string(&mut self) -> Result<String, Error> {
        let n = self.u32()? as usize;
        let end = self.pos.checked_add(n).ok_or(Error("Canvas string overflow"))?;
        let bytes = self.bytes.get(self.pos..end).ok_or(Error("Truncated canvas string"))?;
        let s = std::str::from_utf8(bytes).map_err(|_| Error("Invalid canvas UTF-8"))?;
        self.pos = end;
        Ok(s.to_owned())
    }
    fn boolean(&mut self) -> Result<bool, Error> {
        match self.u8()? { 0 => Ok(false), 1 => Ok(true), _ => Err(Error("Invalid canvas boolean")) }
    }
    fn geometry(&mut self) -> Result<Geometry, Error> {
        Ok(match self.u8()? {
            0 => Geometry::Rect(self.floats()?),
            1 => Geometry::RoundRect(self.floats()?, self.positive(true)?),
            2 => Geometry::Ellipse(self.floats()?),
            tag @ (3 | 4 | 5) => {
                let n = self.count(5)?;
                let mut paths = Vec::with_capacity(n);
                for _ in 0..n {
                    let closed = self.boolean()?;
                    let count = self.count(8)?;
                    let mut points = Vec::with_capacity(count);
                    for _ in 0..count { points.push(self.floats()?); }
                    paths.push(Subpath { closed, points });
                }
                if tag == 5 { Geometry::WindingPath(paths) } else { Geometry::Path { holes: tag == 4, paths } }
            }
            _ => return Err(Error("Unknown canvas geometry")),
        })
    }
}

pub fn decode(bytes: &[u8]) -> Result<Frame, Error> {
    if bytes.len() > MAX_PACKET { return Err(Error("Canvas packet is too large")); }
    let mut r = Reader { bytes, pos: 0, elements: 0 };
    if r.u32()? != 0x4643524d || r.u32()? != 1 { return Err(Error("Unsupported canvas protocol")); }
    let header = Header { seq: r.u32()?, width: r.positive(true)?, height: r.positive(true)?,
        dpr: r.positive(false)?, flags: r.u32()?, clear: r.u32()? };
    let filter_mode = (header.flags >> 3) & 7;
    if header.flags & !0x0000_ff3f != 0 || filter_mode > 6 || header.dpr > 16. { return Err(Error("Unsupported canvas flags or scale")); }
    let mut ops = Vec::new();
    loop {
        if ops.len() > MAX_ELEMENTS { return Err(Error("Too many canvas operations")); }
        let op = match r.u8()? {
            1 => {
                let id = r.id()?;
                let parent = r.u32()?;
                let kind = r.u8()?;
                let flags = r.u8()?;
                if kind > 5 || flags & !1 != 0 || parent == id { return Err(Error("Invalid canvas node")); }
                let z = r.f64()?;
                let order = r.u32()?;
                let mut transform = [0.; 6];
                for v in &mut transform { *v = r.f64()?; }
                let alpha = r.f32()?;
                if !(0.0..=1.0).contains(&alpha) { return Err(Error("Invalid node alpha")); }
                Op::Node(Node { id, parent, kind, visible: flags & 1 != 0, z, order,
                    transform: Transform(transform), alpha, tint: r.u32()? })
            }
            2 => Op::Remove(r.id()?),
            3 => {
                let id = r.id()?;
                let n = r.count(17)?;
                let mut draws = Vec::with_capacity(n);
                for _ in 0..n { draws.push(Draw { geometry: r.geometry()?, fill: r.u32()?,
                    stroke: r.u32()?, stroke_width: r.positive(true)? }); }
                Op::Content(id, Content::Graphics(draws))
            }
            4 => {
                let id = r.id()?;
                let source_kind = r.u8()?;
                let media = r.u8()?;
                if source_kind > 1 || media > 2 { return Err(Error("Invalid image source")); }
                let source = r.string()?;
                let native = [r.u32()?, r.u32()?];
                let size = [r.positive(true)?, r.positive(true)?];
                let crop = r.floats()?;
                let flags = r.u8()?;
                if flags & !0x7f != 0 || crop[2] < 0. || crop[3] < 0. { return Err(Error("Invalid image flags or crop")); }
                let adjust = if flags & 0x08 != 0 {
                    let values = r.floats::<12>()?;
                    let [exposure, contrast, highlights, shadows, saturation, temperature, tint,
                        sepia, sharpness, black, mid, white] = values;
                    if [exposure, contrast, highlights, shadows, saturation, temperature, tint, sharpness]
                        .iter().any(|v| !(-1.0..=1.0).contains(v))
                        || !(0.0..=1.0).contains(&sepia)
                        || !(0.0..=1.0).contains(&black) || !(0.0..=1.0).contains(&white)
                        || !(0.05..=0.95).contains(&mid) || black >= white
                    {
                        return Err(Error("Invalid image adjustment"));
                    }
                    Some(values)
                } else { None };
                let lasso = if flags & 0x20 != 0 {
                    let n = r.count(8)?;
                    if !(3..=4096).contains(&n) { return Err(Error("Invalid lasso crop")); }
                    let mut points = Vec::with_capacity(n);
                    for _ in 0..n {
                        let point = r.floats::<2>()?;
                        if point.iter().any(|v| !(0.0..=1.0).contains(v)) { return Err(Error("Invalid lasso point")); }
                        points.push(point);
                    }
                    Some(points)
                } else { None };
                Op::Content(id, Content::Image(Image { source_kind, media, source, native, size, crop,
                    flags, adjust, lasso, radius: r.positive(true)? }))
            }
            5 => {
                let id = r.id()?;
                let n = r.count(31)?;
                let mut runs = Vec::with_capacity(n);
                for _ in 0..n { runs.push(TextRun { text: r.string()?, family: r.string()?,
                    size: r.positive(true)?, weight: r.u16()?, italic: r.boolean()?, color: r.u32()?,
                    spacing: r.f32()?, x: r.f32()?, baseline: r.f32()? }); }
                Op::Content(id, Content::Text(runs))
            }
            6 => {
                let id = r.id()?;
                let style = r.u8()?;
                if !(1..=2).contains(&style) { return Err(Error("Invalid grid style")); }
                Op::Content(id, Content::Grid(Grid { style, size: [r.positive(true)?, r.positive(true)?],
                    spacing: r.positive(false)?, offset: r.floats()? }))
            }
            7 => {
                let id = r.id()?;
                let n = r.count(20)?;
                let mut particles = Vec::with_capacity(n);
                for _ in 0..n { particles.push(Particle { rect: r.floats()?, color: r.u32()? }); }
                Op::Content(id, Content::Particles(particles))
            }
            8 => {
                if r.pos != bytes.len() { return Err(Error("Trailing bytes after canvas END")); }
                return Ok(Frame { header, ops });
            }
            9 => Op::Reset,
            _ => return Err(Error("Unknown canvas operation")),
        };
        ops.push(op);
    }
}

#[cfg(test)]
pub(crate) fn packet(ops: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for n in [0x4643524du32, 1, 1, 640f32.to_bits(), 480f32.to_bits(), 2f32.to_bits(), 0, 0x202020ff] {
        bytes.extend(n.to_le_bytes());
    }
    bytes.extend(ops);
    bytes.push(8);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn truncated_packet_never_decodes_partially() {
        let bytes = packet(&[9]);
        for end in 0..bytes.len() { assert!(decode(&bytes[..end]).is_err(), "offset {end}"); }
        assert!(matches!(decode(&bytes).unwrap().ops[0], Op::Reset));
    }
    #[test]
    fn rejects_unknown_trailing_and_nonfinite_data() {
        assert!(decode(&packet(&[99])).is_err());
        let mut bytes = packet(&[]);
        bytes.extend([0]);
        assert!(decode(&bytes).is_err());
        let mut bytes = packet(&[]);
        bytes[20..24].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(decode(&bytes).is_err());
    }
    #[test]
    fn hostile_counts_and_strings_do_not_allocate() {
        assert!(decode(&packet(&[3,1,0,0,0,255,255,255,255])).is_err());
        assert!(decode(&packet(&[4,1,0,0,0,0,0,255,255,255,255])).is_err());
        assert!(decode(&packet(&[4,1,0,0,0,0,0,1,0,0,0,255])).is_err());
    }
    #[test]
    fn decodes_unaligned_little_endian_node() {
        let mut body = vec![1];
        body.extend(7u32.to_le_bytes()); body.extend(0u32.to_le_bytes()); body.extend([1,1]);
        body.extend(3.5f64.to_le_bytes()); body.extend(2u32.to_le_bytes());
        for v in [1.,0.,0.,1.,1e12,20.] { body.extend(f64::to_le_bytes(v)); }
        body.extend(0.5f32.to_le_bytes()); body.extend(0xff8040ffu32.to_le_bytes());
        let frame = decode(&packet(&body)).unwrap();
        let Op::Node(node) = &frame.ops[0] else { panic!() };
        assert_eq!(node.transform.0[4], 1e12);
        assert_eq!(node.tint, 0xff8040ff);
    }

    #[test]
    fn markup_render_decodes_shaped_image_payloads() {
        let points = [[0.25_f32, 0.], [1., 0.], [0.5, 1.]];
        for flags in [0x11, 0x21, 0x51] {
            let mut body = vec![4];
            body.extend(7u32.to_le_bytes());
            body.extend([0, 0]);
            body.extend(1u32.to_le_bytes());
            body.push(b'a');
            body.extend(256u32.to_le_bytes());
            body.extend(128u32.to_le_bytes());
            for n in [80., 60., 0.25, 0.125, 0.5, 0.75] {
                body.extend(f32::to_le_bytes(n));
            }
            body.push(flags);
            if flags & 0x20 != 0 {
                body.extend(3u32.to_le_bytes());
                for v in points.into_iter().flatten() {
                    body.extend(v.to_le_bytes());
                }
            }
            body.extend(6f32.to_le_bytes());
            let before_end = body.len();
            body.push(9); // A following opcode catches over-reading the optional payload.
            let frame = decode(&packet(&body)).unwrap();
            let [Op::Content(7, Content::Image(image)), Op::Reset] = frame.ops.as_slice() else {
                panic!("expected an image and reset");
            };
            assert_eq!(image.flags, flags);
            assert_eq!(image.crop, [0.25, 0.125, 0.5, 0.75]);
            assert_eq!(image.lasso.as_deref(), (flags & 0x20 != 0).then_some(points.as_slice()));
            assert_eq!(image.radius, 6.);
            if flags & 0x20 != 0 {
                let first_point = before_end - 4 - points.len() * 8;
                body[first_point..first_point + 4].copy_from_slice(&(-0.25f32).to_le_bytes());
                assert_eq!(decode(&packet(&body)).unwrap_err().0, "Invalid lasso point");
            }
        }
    }
    #[test]
    fn decodes_view_filter_flags_and_rejects_invalid_mode() {
        let mut bytes = packet(&[]);
        // mode 2 (Contrast) with param 150 (150%) and dark canvas bit 2.
        let flags: u32 = 2 | (2 << 3) | (150 << 8);
        bytes[24..28].copy_from_slice(&flags.to_le_bytes());
        let frame = decode(&bytes).unwrap();
        assert_eq!(frame.header.flags, flags);
        // mode 7 is out of range.
        let bad_mode: u32 = 7 << 3;
        bytes[24..28].copy_from_slice(&bad_mode.to_le_bytes());
        assert!(decode(&bytes).is_err());
        // unknown high bit is rejected.
        let bad_bit: u32 = 1 << 20;
        bytes[24..28].copy_from_slice(&bad_bit.to_le_bytes());
        assert!(decode(&bytes).is_err());
    }
}
