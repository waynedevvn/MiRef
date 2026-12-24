//! Custom auto-optimize rules: matching through `optimize_import`, the old settings as fallback, and the
//! settings-panel list edits.
use ref_core::export::FileFormat;
use ref_core::library::{AutoOptimize, optimize_import, sniff_mime_and_dims};
use ref_core::optimize_rules::{Act, Field, Op, Rule};

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba([90, 120, 30, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn rule(field: Field, op: Op, value: &str, action: Act, px: u32) -> Rule {
    Rule { field, op, value: value.into(), action, px, ..Rule::default() }
}

fn opts(rules: Vec<Rule>) -> AutoOptimize {
    AutoOptimize { max_side: 4096, format: FileFormat::Original, jpg_quality: 90, rules }
}

fn dims(bytes: &[u8]) -> (String, f64, f64) {
    sniff_mime_and_dims(bytes)
}

#[test]
fn first_matching_rule_wins_and_each_condition_applies() {
    let img = png(400, 200);
    let size_mb = img.len() as f64 / 1_000_000.0;
    // (rule list, expected longest side after, None = untouched)
    let cases: Vec<(Vec<Rule>, Option<f64>)> = vec![
        (vec![rule(Field::Width, Op::Gt, "300", Act::Downscale, 100)], Some(100.0)),
        (vec![rule(Field::Width, Op::Gt, "500", Act::Downscale, 100)], None),
        (vec![rule(Field::Height, Op::Lt, "300", Act::Downscale, 100)], Some(100.0)),
        (vec![rule(Field::Width, Op::Eq, "400", Act::Downscale, 100)], Some(100.0)),
        (vec![rule(Field::Area, Op::Gt, "0.05", Act::Downscale, 100)], Some(100.0)),
        (vec![rule(Field::Area, Op::Gt, "1", Act::Downscale, 100)], None),
        (vec![rule(Field::Size, Op::Lt, &format!("{}", size_mb * 2.0), Act::Downscale, 100)], Some(100.0)),
        (vec![rule(Field::Size, Op::Gt, &format!("{}", size_mb * 2.0), Act::Downscale, 100)], None),
        (vec![rule(Field::Format, Op::Is, "png", Act::Downscale, 100)], Some(100.0)),
        (vec![rule(Field::Format, Op::IsNot, "png", Act::Downscale, 100)], None),
        // order: "leave as is" first shadows the later downscale; swapped, the downscale wins
        (vec![rule(Field::Width, Op::Gt, "1", Act::Keep, 0), rule(Field::Width, Op::Gt, "1", Act::Downscale, 100)], None),
        (vec![rule(Field::Width, Op::Gt, "1", Act::Downscale, 100), rule(Field::Width, Op::Gt, "1", Act::Keep, 0)], Some(100.0)),
        // an earlier rule that does not match is skipped
        (vec![rule(Field::Width, Op::Gt, "999", Act::Keep, 0), rule(Field::Width, Op::Gt, "1", Act::Downscale, 50)], Some(50.0)),
    ];
    for (i, (rules, want)) in cases.into_iter().enumerate() {
        let got = optimize_import("a.png", &img, &opts(rules)).map(|(_, b)| dims(&b).1);
        assert_eq!(got, want, "case {i}");
    }
}

#[test]
fn convert_rule_changes_format_and_animated_is_never_touched() {
    let img = png(400, 200);
    let mut r = rule(Field::Width, Op::Gt, "1", Act::Convert, 0);
    r.format = "jpg".into();
    r.quality = 70;
    let (name, out) = optimize_import("a.png", &img, &opts(vec![r.clone()])).unwrap();
    assert_eq!((name.as_str(), dims(&out).0.as_str(), dims(&out).1), ("a.jpg", "image/jpeg", 400.0));
    let mut gif = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(400, 200, image::Rgba([1, 2, 3, 255])).write_to(&mut gif, image::ImageFormat::Gif).unwrap();
    assert!(optimize_import("a.gif", gif.get_ref(), &opts(vec![r])).is_none());
}

#[test]
fn empty_rule_list_is_the_classic_behaviour() {
    let img = png(400, 200);
    let classic = AutoOptimize { max_side: 256, format: FileFormat::Original, jpg_quality: 90, rules: Vec::new() };
    let (_, out) = optimize_import("a.png", &img, &classic).unwrap();
    assert_eq!(dims(&out).1, 256.0);
    // A non-empty list replaces the classic options; no match = untouched.
    let with_rules = AutoOptimize { rules: vec![rule(Field::Width, Op::Gt, "999", Act::Keep, 0)], ..classic };
    assert!(optimize_import("a.png", &img, &with_rules).is_none());
}
