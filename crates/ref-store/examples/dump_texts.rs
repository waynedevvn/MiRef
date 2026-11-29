//! Print Text items of every board in a library root (import parity checks).
//!
//! cargo run -p ref-store --example dump_texts -- <library-root> [substring]

use ref_store::Library;
use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    let root = PathBuf::from(std::env::args().nth(1).expect("library root"));
    let want: Option<String> = std::env::args().nth(2);
    let lib = Library::open(&root)?;
    for info in lib.list()? {
        let dir = lib.dir(&info.id);
        let Ok(b) = dir.load() else {
            println!("{}: LOAD FAILED", info.title);
            continue;
        };
        println!("board {} ({}) —", info.title, info.id);
        for it in b.items() {
            let ItemKind::Text {
                text,
                size,
                color,
                background,
                box_size,
                fmt,
                bold,
            } = &it.kind
            else {
                continue;
            };
            if let Some(w) = &want
                && !text.contains(w.as_str())
            {
                continue;
            }
            let span0 = fmt
                .spans
                .first()
                .map(|s| format!("span0(size {}, bold {}, font {:?})", s.size, s.bold, s.font));
            println!(
                "  ({:.0},{:.0}) size {} bold {} color {:?} bg {:?} box {:?} tf.scale {:.2} pad {} paras {} {} | {}",
                it.tf.x,
                it.tf.y,
                size,
                bold,
                color,
                background,
                box_size,
                it.tf.scale,
                fmt.padding,
                fmt.paras.len(),
                span0.as_deref().unwrap_or("no-spans"),
                text.replace('\n', " ⏎ ")
            );
        }
    }
    Ok(())
}

use ref_model::ItemKind;
