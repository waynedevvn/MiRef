//! Reaction stickers: the old app's vector artwork (the former editor sticker artwork, verbatim) and a tiny SVG
//! reader that turns it into filled and stroked polylines any renderer can draw.

/// Every sticker as (key, name, SVG source in a 120x120 view box).
pub const STICKERS: [(&str, &str, &str); 9] = [
    ("thumbsup", crate::i18n::tr_key("Approve"), r##"<svg viewBox="0 0 120 120"><path d="M24 26 L33 32 M18 40 L29 38 M72 24 L84 19 M76 34 L86 35" stroke="#0d0f2b" stroke-width="6.5" stroke-linecap="round"/><path d="M31 58 C34 45 45 20 53 16 C61 14 63 24 61 36 C59 42 58 46 62 47 C74 46 89 47 91 56 C92 61 88 66 84 68 C89 72 88 78 83 82 C87 87 83 95 75 97 C62 101 44 102 34 99 C27 97 24 72 31 58 Z" fill="#70c659"/><path d="M51 56 C49 60 50 64 53 66 M55 77 C54 81 55 84 57 86 M69 65 L85 62 M71 84 L85 80" stroke="#0d0f2b" stroke-width="5.5" stroke-linecap="round" fill="none"/></svg>"##),
    ("fire", crate::i18n::tr_key("Fire"), r##"<svg viewBox="0 0 120 120"><path d="M24 28 L31 35 M95 26 L88 33 M60 11 L60 18" stroke="#0d0f2b" stroke-width="6" stroke-linecap="round"/><path d="M62 20 C73 34 93 48 92 73 C91 93 76 104 59 104 C40 104 27 91 28 71 C29 56 38 45 45 38 C46 47 50 51 53 50 C52 38 56 27 62 20 Z" fill="#ff7448"/><path d="M60 57 C68 66 74 74 73 84 C72 93 66 98 58 98 C50 98 44 92 45 83 C46 74 53 66 60 57 Z" fill="#ffd64f"/><path d="M41 72 C41 82 45 89 51 94" stroke="#0d0f2b" stroke-width="5.2" stroke-linecap="round" fill="none"/></svg>"##),
    ("heart", crate::i18n::tr_key("Love"), r##"<svg viewBox="0 0 120 120"><path d="M22 25 L31 32 M97 24 L89 31 M16 42 L26 44" stroke="#0d0f2b" stroke-width="6" stroke-linecap="round"/><path d="M60 99 C34 83 20 67 20 47 C20 32 31 23 44 24 C53 24 58 31 60 36 C62 31 67 24 76 24 C89 23 100 32 100 47 C100 67 86 83 60 99 Z" fill="#ff6b8b"/><path d="M35 39 C30 44 30 52 34 59 M78 36 C82 38 85 43 85 48" stroke="#0d0f2b" stroke-width="5.5" stroke-linecap="round" fill="none"/></svg>"##),
    ("fix", crate::i18n::tr_key("Fix!"), r##"<svg viewBox="0 0 120 120"><path d="M22 28 L31 35 M98 28 L89 35 M60 12 L60 19" stroke="#0d0f2b" stroke-width="6" stroke-linecap="round"/><path d="M55 24 C58 20 63 20 66 24 L98 86 C101 92 97 98 90 98 L30 98 C23 98 19 92 22 86 Z" fill="#ffd64f"/><path d="M60 44 L60 72" stroke="#0d0f2b" stroke-width="7.5" stroke-linecap="round"/><circle cx="60" cy="84" r="4.5" fill="#0d0f2b"/></svg>"##),
    ("check", crate::i18n::tr_key("Done"), r##"<svg viewBox="0 0 120 120"><path d="M20 32 L29 38 M98 30 L89 36 M90 88 L99 93" stroke="#0d0f2b" stroke-width="6" stroke-linecap="round"/><path d="M60 18 C83 18 100 35 100 58 C100 81 83 100 59 100 C36 100 20 82 20 59 C20 35 37 18 60 18 Z" fill="#b0f2cb"/><path d="M40 60 L54 75 L82 43" stroke="#0d0f2b" stroke-width="8.5" stroke-linecap="round" stroke-linejoin="round" fill="none"/></svg>"##),
    ("eyes", crate::i18n::tr_key("Look"), r##"<svg viewBox="0 0 120 120"><path d="M22 24 L31 32 M60 16 L60 24 M97 24 L89 32" stroke="#0d0f2b" stroke-width="6" stroke-linecap="round"/><ellipse cx="42" cy="64" rx="19" ry="28" fill="#f5f6f8" stroke="#0d0f2b" stroke-width="5.5"/><ellipse cx="78" cy="64" rx="19" ry="28" fill="#f5f6f8" stroke="#0d0f2b" stroke-width="5.5"/><ellipse cx="47" cy="66" rx="7.5" ry="11" fill="#0d0f2b"/><ellipse cx="83" cy="66" rx="7.5" ry="11" fill="#0d0f2b"/><circle cx="49" cy="61" r="3" fill="#ffffff"/><circle cx="85" cy="61" r="3" fill="#ffffff"/></svg>"##),
    ("star", crate::i18n::tr_key("Star"), r##"<svg viewBox="0 0 120 120"><path d="M22 24 L30 31 M98 24 L90 31 M94 92 L101 98" stroke="#0d0f2b" stroke-width="6" stroke-linecap="round"/><path d="M60 16 L73 43 L103 47 L81 68 L86 98 L60 84 L34 98 L39 68 L17 47 L47 43 Z" fill="#ffd64f" stroke="#0d0f2b" stroke-width="5.5" stroke-linejoin="round"/><path d="M51 54 L60 36 L65 46" stroke="#ffffff" stroke-width="4.5" stroke-linecap="round" fill="none"/></svg>"##),
    ("question", crate::i18n::tr_key("Question"), r##"<svg viewBox="0 0 120 120"><path d="M20 28 L29 35 M98 26 L89 33" stroke="#0d0f2b" stroke-width="6" stroke-linecap="round"/><circle cx="60" cy="60" r="40" fill="#74a8e8" stroke="#0d0f2b" stroke-width="5.5"/><path d="M46 47 C46 37 53 33 61 33 C70 33 76 39 76 47 C76 55 69 58 64 62 C61 64 60 67 60 72" stroke="#0d0f2b" stroke-width="8" stroke-linecap="round" fill="none"/><circle cx="60" cy="85" r="5" fill="#0d0f2b"/></svg>"##),
    ("pin", crate::i18n::tr_key("Pin"), r##"<svg viewBox="0 0 120 120"><path d="M22 28 L31 35 M96 28 L87 35" stroke="#0d0f2b" stroke-width="6" stroke-linecap="round"/><path d="M60 74 L60 104" stroke="#0d0f2b" stroke-width="7.5" stroke-linecap="round"/><path d="M40 24 L80 24 L76 48 L92 66 L92 74 L28 74 L28 66 L44 48 Z" fill="#ff6b8b" stroke="#0d0f2b" stroke-width="5.5" stroke-linejoin="round"/><path d="M48 34 L72 34" stroke="#ffffff" stroke-width="4.5" stroke-linecap="round" fill="none"/></svg>"##),
];

/// The default sticker key.
pub const DEFAULT: &str = "thumbsup";

/// One drawable piece of a sticker in its 120x120 box.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    /// Polylines; each closed one is filled.
    pub paths: Vec<(bool, Vec<[f64; 2]>)>,
    /// Fill as 0xRRGGBBAA, 0 for none.
    pub fill: u32,
    /// Stroke as 0xRRGGBBAA, 0 for none.
    pub stroke: u32,
    /// Stroke width in box units.
    pub width: f64,
}

/// The name shown for a sticker key (unknown keys fall back to the default).
pub fn name(key: &str) -> &'static str {
    STICKERS.iter().find(|s| s.0 == key).unwrap_or(&STICKERS[0]).1
}

/// The known sticker key equal to `key`, or `None` when no sticker has that key.
pub fn existing(key: &str) -> Option<&'static str> {
    STICKERS.iter().find(|s| s.0 == key).map(|s| s.0)
}

/// The icon name that stands for a sticker's artwork (`sticker:heart`): shells draw it from [`pieces`] instead of
/// loading an SVG asset. Unknown keys fall back to the default sticker.
pub fn icon(key: &str) -> String {
    format!("sticker:{}", existing(key).unwrap_or(DEFAULT))
}

/// The sticker key an icon name carries (`sticker:heart`), or `None` for a normal SVG asset name.
pub fn from_icon(icon: &str) -> Option<&'static str> {
    icon.strip_prefix("sticker:").and_then(existing)
}

/// The drawable pieces of a sticker (unknown keys fall back to the default).
pub fn pieces(key: &str) -> Vec<Piece> {
    let svg = STICKERS.iter().find(|s| s.0 == key).unwrap_or(&STICKERS[0]).2;
    let mut out = Vec::new();
    for tag in svg.split('<').skip(1) {
        let name = tag.split([' ', '>']).next().unwrap_or("");
        let attr = |key: &str| -> Option<&str> {
            let at = tag.find(&format!(" {key}=\""))? + key.len() + 3;
            tag[at..].split('"').next()
        };
        let num = |key: &str| attr(key).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.);
        let fill = match attr("fill") { Some(v) => color(v), None if name == "path" && attr("stroke").is_some() => 0, None => 0x0000_00ff };
        let stroke = attr("stroke").map_or(0, color);
        let width = num("stroke-width");
        let paths = match name {
            "path" => path(attr("d").unwrap_or("")),
            "circle" => vec![(true, ellipse(num("cx"), num("cy"), num("r"), num("r")))],
            "ellipse" => vec![(true, ellipse(num("cx"), num("cy"), num("rx"), num("ry")))],
            _ => continue,
        };
        out.push(Piece { paths, fill, stroke, width });
    }
    out
}

fn color(v: &str) -> u32 {
    let hex = v.trim_start_matches('#');
    if v == "none" || hex.len() != 6 { return 0; }
    u32::from_str_radix(hex, 16).map_or(0, |rgb| rgb << 8 | 0xff)
}

fn ellipse(cx: f64, cy: f64, rx: f64, ry: f64) -> Vec<[f64; 2]> {
    (0..48).map(|i| {
        let a = i as f64 / 48. * std::f64::consts::TAU;
        [cx + rx * a.cos(), cy + ry * a.sin()]
    }).collect()
}

/// Reads absolute M, L, C and Z commands, flattening curves into 12 segments each.
fn path(d: &str) -> Vec<(bool, Vec<[f64; 2]>)> {
    let mut tokens = Vec::new();
    let mut number = String::new();
    for ch in d.chars() {
        if ch.is_ascii_alphabetic() || ch == ' ' || ch == ',' {
            if !number.is_empty() { tokens.push(std::mem::take(&mut number)); }
            if ch.is_ascii_alphabetic() { tokens.push(ch.to_string()); }
        } else { number.push(ch); }
    }
    if !number.is_empty() { tokens.push(number); }
    let mut out: Vec<(bool, Vec<[f64; 2]>)> = Vec::new();
    let mut cmd = 'M';
    let mut i = 0;
    let num = |i: usize| tokens.get(i).and_then(|t| t.parse::<f64>().ok());
    while i < tokens.len() {
        if let Some(c) = tokens[i].chars().next().filter(char::is_ascii_alphabetic) {
            cmd = c;
            i += 1;
            if cmd == 'Z' { if let Some(last) = out.last_mut() { last.0 = true; } continue; }
        }
        match cmd {
            'M' | 'L' => {
                let (Some(x), Some(y)) = (num(i), num(i + 1)) else { break };
                if cmd == 'M' || out.is_empty() { out.push((false, vec![[x, y]])); } else { out.last_mut().unwrap().1.push([x, y]); }
                if cmd == 'M' { cmd = 'L'; }
                i += 2;
            }
            'C' => {
                let v: Vec<f64> = (0..6).filter_map(|k| num(i + k)).collect();
                if v.len() < 6 { break; }
                let Some(last) = out.last_mut() else { break };
                let p0 = *last.1.last().unwrap();
                for s in 1..=12 {
                    let t = s as f64 / 12.;
                    let u = 1. - t;
                    let b = |a: f64, b1: f64, c: f64, d2: f64| u * u * u * a + 3. * u * u * t * b1 + 3. * u * t * t * c + t * t * t * d2;
                    last.1.push([b(p0[0], v[0], v[2], v[4]), b(p0[1], v[1], v[3], v[5])]);
                }
                i += 6;
            }
            _ => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_sticker_has_filled_art() {
        for (key, _, _) in super::STICKERS {
            let pieces = super::pieces(key);
            assert!(pieces.iter().any(|p| p.fill != 0 && p.paths.iter().any(|(closed, pts)| *closed && pts.len() > 3)), "{key}");
            assert!(pieces.iter().flat_map(|p| &p.paths).flat_map(|(_, pts)| pts).all(|p| (0. ..=120.).contains(&p[0]) && (0. ..=120.).contains(&p[1])), "{key}");
        }
    }
}
