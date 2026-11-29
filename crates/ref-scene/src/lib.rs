//! One canvas frame builder for both shells: the desktop (Metal/D3D/Vulkan renderer) and the web viewer.
//! Item shapes, labels, tables, crop, text runs and z order are decided here, never in a shell.
pub mod board;
pub mod frame;
pub mod overlay;
pub mod scene;
pub mod text;

pub use overlay::{LabelAnchor, LabelStyle, MAX_GHOSTS, Overlay, Part, cursor_name, overlay, overlay_with};
pub use scene::{ModeKey, SceneBuilder, frame_covered, mode_key};
