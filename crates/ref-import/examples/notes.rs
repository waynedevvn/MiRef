//! Inspect source constraints alongside converted notes when investigating layout fidelity.
fn main() -> anyhow::Result<()> {
    let bytes = std::fs::read(std::env::args().nth(1).expect("path to .pur"))?;
    let source = ref_pur::read_bytes(&bytes)?;
    let converted = ref_import::pur(&bytes)?;
    let notes: Vec<_> = source.texts.iter().enumerate().map(|(i, n)| serde_json::json!({
        "text": n.text, "sourceId": n.source_id, "size": n.size, "scale": n.source_scale,
        "box": [n.w,n.h], "fixed": n.fixed_size, "constraints": n.fixed_dimensions,
        "converted": converted.items.iter().find(|it| it.id == format!("pur-note-{i}"))
    })).collect();
    println!("{}", serde_json::to_string_pretty(&notes)?);
    Ok(())
}
