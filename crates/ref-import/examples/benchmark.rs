//! Generate a deterministic 10k-note document; no test-only hooks in the app.
use anyhow::Result;
use ref_editor::{Editor,Command,Node};
fn main()->Result<()>{
 let path=std::env::args().nth(1).expect("output snapshot path");
 let mut core=Editor::new("benchmark-10000","10,000 notes")?;
 let nodes:Vec<Node>=(0..10000).map(|i|serde_json::from_value(serde_json::json!({
 "id":format!("note-{i}"),"kind":"note","x":(i%100)*400,"y":(i/100)*220,"width":360,"height":180,"textBox":[360,180],"textScale":1,"text":format!("Reference {i}\nÝ tưởng mới — Open Sans\nZoom, pan and edit."),"fontSize":24,"fill":"#fff0b3","stroke":"transparent","strokeWidth":0,"rotation":0,"opacity":1,"z":i,"locked":false,"name":format!("Note {i}"),"points":[],"asset":null,"url":null,"comment":""
 })).unwrap()).collect();
 core.execute(Command::Put{items:nodes})?;
 std::fs::write(path,core.snapshot()?)?;Ok(())
}
