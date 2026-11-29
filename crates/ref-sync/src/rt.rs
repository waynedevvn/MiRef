//! Runtime shim over `n0-future` (tokio on native, wasm-bindgen-futures and web timers on wasm32).

#[allow(unused_imports)]
pub use n0_future::task::spawn;
#[allow(unused_imports)]
pub use n0_future::time::{Instant, MissedTickBehavior, interval, sleep, timeout};
