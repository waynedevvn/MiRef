//! Inspect every fixture through the shared converter, without decoding full images.
use anyhow::Result;
use ref_editor::{Command, Editor};
use serde_json::json;
use std::{collections::BTreeMap, path::PathBuf};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = PathBuf::from(args.first().map_or("fixtures", String::as_str));
    let mut paths: Vec<_> = std::fs::read_dir(dir)?
        .map(|e| e.map(|v| v.path()))
        .collect::<std::io::Result<_>>()?;
    paths.sort();
    let mut files = vec![];
    for path in paths.into_iter().filter(|p| p.is_file()) {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let bytes = std::fs::read(&path)?;
        let result = if path.extension().is_some_and(|e| e == "pur") {
            match ref_import::pur(&bytes) {
                Ok(imported) => {
                    let mut formats = BTreeMap::new();
                    for m in &imported.media {
                        *formats.entry(m.mime.clone()).or_insert(0u32) += 1;
                    }
                    let count = imported.items.len();
                    let mut editor = Editor::new("fixture-audit", "Fixture audit")?;
                    match editor.execute(Command::Put {
                        items: imported.items,
                    }) {
                        Ok(_) => {
                            json!({"kind":"board","items":count,"media":imported.media.len(),"formats":formats,"warnings":imported.warnings,"status":"PASS"})
                        }
                        Err(e) => json!({"kind":"board","status":"FAIL","error":format!("{e:#}")}),
                    }
                }
                Err(e) => json!({"kind":"board","status":"FAIL","error":format!("{e:#}")}),
            }
        } else {
            match image::ImageReader::new(std::io::Cursor::new(&bytes))
                .with_guessed_format()?
                .into_dimensions()
            {
                Ok((w, h)) => {
                    json!({"kind":"image","items":1,"width":w,"height":h,"status":"PASS"})
                }
                Err(e) => json!({"kind":"unsupported","status":"FAIL","error":e.to_string()}),
            }
        };
        eprintln!("{}: {}", name, result["status"]);
        files.push(json!({"name":name,"path":std::fs::canonicalize(path)?,"bytes":bytes.len(),"native":result}));
    }
    let output = serde_json::to_string_pretty(&files)?;
    if let Some(path) = args.get(1) {
        std::fs::write(path, output)?;
    } else {
        println!("{output}");
    }
    Ok(())
}
