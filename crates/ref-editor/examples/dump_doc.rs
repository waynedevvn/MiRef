//! Test tool: print a saved board (doc.loro) as the editor's JSON view. `dump_doc <doc.loro>`
fn main() {
    let path = std::env::args().nth(1).expect("usage: dump_doc <doc.loro>");
    let bytes = std::fs::read(&path).expect("read doc");
    let editor = ref_editor::Editor::from_snapshot(&bytes).expect("open doc");
    println!("{}", serde_json::to_string(&editor.view().expect("view")).unwrap());
}
