//! `miref-host`: a headless MiRef board host (`ref-core` + `ref-sync`, a folder store and a key file, no UI).
//!
//! It opens or creates a board from the core fixtures, hosts it on a relay, prints a guest link and then
//! takes one command per line on stdin. Every line it prints on stdout is one JSON object; logs go to
//! stderr. It is the test host for the web viewer's end-to-end suite and the seed of a cloud peer.
pub mod host;
pub mod identity;
pub mod net;
pub mod store;

pub use host::{Host, Options, emit, parse_role};
