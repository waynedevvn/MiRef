//! 3Dconnexion SpaceMouse input over `hidapi` (`#54`).
//!
//! A background thread finds a 3Dconnexion multi-axis controller, reads its HID reports and sends one
//! `Event::SpaceMouse` per motion report. Devices are opened shared on macOS (`macos-shared-device`)
//! so a running 3DxWare driver keeps working. Unplugging mid-drag sends one zero event (so nothing keeps
//! moving) and the thread looks for the device again every [`RETRY`].
//!
//! Report layout (same as spacenavd/libspnav): report 1 holds the translation as three little-endian
//! `i16` (x right, y toward the user, z down); older devices send rotation in report 2, newer ones
//! append it to report 1 (13 bytes). Report 3 holds buttons and is ignored. Linux has no reader here:
//! SpaceMice there go through spacenavd.
#![allow(dead_code)]

use std::time::Duration;

/// Logitech (older 3Dconnexion devices) and 3Dconnexion vendor IDs.
const VENDORS: [u16; 2] = [0x046d, 0x256f];
/// Generic Desktop usage page, Multi-axis Controller usage.
const USAGE_PAGE_GENERIC: u16 = 0x01;
const USAGE_MULTI_AXIS: u16 = 0x08;
/// Raw axis value at a full push; larger values clamp to 1.
const FULL_SCALE: f64 = 350.;
/// Normalized values under this are noise from a resting cap.
const DEAD_ZONE: f64 = 0.03;
/// How long to wait before looking for a device again after none was found or it was unplugged.
pub(crate) const RETRY: Duration = Duration::from_secs(5);
/// Read timeout, so the loop notices a removed device even when the driver never reports an error.
const READ_TIMEOUT_MS: i32 = 250;

/// The cap's six axes, normalized to `-1.0..=1.0`, in MiRef's convention: `x` right, `y` toward the
/// user (down on screen), `z` lifted (a push down is negative, which the core turns into zoom in).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Axes {
    pub translate: [f64; 3],
    pub rotate: [f64; 3],
}

impl Axes {
    /// The event the core handles.
    pub(crate) fn event(self) -> ref_core::Event {
        let [dx, dy, dz] = self.translate;
        let [rx, ry, rz] = self.rotate;
        ref_core::Event::SpaceMouse { dx, dy, dz, rx, ry, rz }
    }

    fn is_zero(&self) -> bool {
        self.translate.iter().chain(&self.rotate).all(|v| *v == 0.)
    }
}

/// Whether a HID interface is a 3Dconnexion multi-axis controller.
pub(crate) fn is_space_mouse(vendor: u16, usage_page: u16, usage: u16) -> bool {
    VENDORS.contains(&vendor) && usage_page == USAGE_PAGE_GENERIC && usage == USAGE_MULTI_AXIS
}

fn axis(bytes: &[u8]) -> f64 {
    let raw = f64::from(i16::from_le_bytes([bytes[0], bytes[1]]));
    let v = (raw / FULL_SCALE).clamp(-1., 1.);
    if v.abs() < DEAD_ZONE { 0. } else { v }
}

fn three(bytes: &[u8]) -> [f64; 3] {
    [axis(&bytes[0..2]), axis(&bytes[2..4]), axis(&bytes[4..6])]
}

/// Fold one HID input report into `axes`. Returns whether it was a motion report.
pub(crate) fn apply_report(report: &[u8], axes: &mut Axes) -> bool {
    let flip_z = |[x, y, z]: [f64; 3]| [x, y, if z == 0. { 0. } else { -z }];
    match report {
        [1, rest @ ..] if rest.len() >= 12 => {
            axes.translate = flip_z(three(&rest[..6]));
            axes.rotate = flip_z(three(&rest[6..12]));
            true
        }
        [1, rest @ ..] if rest.len() >= 6 => {
            axes.translate = flip_z(three(&rest[..6]));
            true
        }
        [2, rest @ ..] if rest.len() >= 6 => {
            axes.rotate = flip_z(three(&rest[..6]));
            true
        }
        _ => false,
    }
}

/// Whether a motion report should reach the core: any motion, plus the single report that brings the
/// cap back to rest (so a release stops panning without flooding the core with zeros).
fn should_send(prev: &Axes, next: &Axes) -> bool {
    !next.is_zero() || !prev.is_zero()
}

/// Start the background device reader; `on_event` receives `Event::SpaceMouse` values.
pub(crate) fn spawn(on_event: impl Fn(ref_core::Event) + Send + 'static) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let spawned = std::thread::Builder::new().name("spacemouse".into()).spawn(move || reader::run(on_event));
        if let Err(error) = spawned {
            eprintln!("spacemouse: cannot start reader: {error}");
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    drop(on_event);
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod reader {
    use super::*;
    use hidapi::{HidApi, HidDevice};

    pub(super) fn run(on_event: impl Fn(ref_core::Event)) {
        // Only the two 3Dconnexion vendors are ever enumerated (see `open`).
        HidApi::disable_device_discovery();
        let mut api = match HidApi::new() {
            Ok(api) => api,
            Err(error) => {
                eprintln!("spacemouse: HID unavailable: {error}");
                return;
            }
        };
        loop {
            if let Some(device) = open(&mut api) {
                read_until_gone(&device, &on_event);
            }
            std::thread::sleep(RETRY);
        }
    }

    fn open(api: &mut HidApi) -> Option<HidDevice> {
        // Enumerating only the two vendors keeps the scan cheap on machines with many HID devices.
        api.reset_devices().ok()?;
        for vendor in VENDORS {
            let _ = api.add_devices(vendor, 0);
        }
        let info = api.device_list().find(|d| is_space_mouse(d.vendor_id(), d.usage_page(), d.usage()))?;
        info.open_device(api).ok()
    }

    fn read_until_gone(device: &HidDevice, on_event: &impl Fn(ref_core::Event)) {
        let mut axes = Axes::default();
        let mut buf = [0u8; 64];
        loop {
            match device.read_timeout(&mut buf, READ_TIMEOUT_MS) {
                Ok(0) => {}
                Ok(n) => {
                    let prev = axes;
                    if apply_report(&buf[..n], &mut axes) && should_send(&prev, &axes) {
                        on_event(axes.event());
                    }
                }
                Err(_) => {
                    // Unplugged (or the driver took it away): stop any motion, then look again later.
                    if !axes.is_zero() {
                        on_event(Axes::default().event());
                    }
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn le(v: [i16; 3]) -> Vec<u8> {
        v.iter().flat_map(|a| a.to_le_bytes()).collect()
    }

    #[test]
    fn reports_fold_into_normalized_axes() {
        // (report, expected translate, expected rotate) applied in order to one device state.
        let cases: [(Vec<u8>, [f64; 3], [f64; 3]); 4] = [
            // Old split layout: translation (push down = negative z), clamped past full scale.
            ([vec![1], le([175, -700, 350])].concat(), [0.5, -1., -1.], [0.; 3]),
            // Rotation report keeps the translation.
            ([vec![2], le([0, 35, -175])].concat(), [0.5, -1., -1.], [0., 0.1, 0.5]),
            // Newer combined layout: noise inside the dead zone reads as rest.
            ([vec![1], le([5, 0, 0]), le([0, 0, 350])].concat(), [0.; 3], [0., 0., -1.]),
            // Buttons and short reports leave the state alone.
            (vec![3, 1, 0], [0.; 3], [0., 0., -1.]),
        ];
        let mut axes = Axes::default();
        for (i, (report, translate, rotate)) in cases.into_iter().enumerate() {
            let motion = apply_report(&report, &mut axes);
            assert_eq!(motion, i < 3, "case {i}");
            assert_eq!(axes, Axes { translate, rotate }, "case {i}");
        }
    }

    #[test]
    fn device_filter_and_rest_reporting() {
        assert!(is_space_mouse(0x256f, 1, 8));
        assert!(is_space_mouse(0x046d, 1, 8));
        assert!(!is_space_mouse(0x046d, 1, 2), "a Logitech mouse is not a SpaceMouse");
        assert!(!is_space_mouse(0x1234, 1, 8));
        let rest = Axes::default();
        let moving = Axes { translate: [0.2, 0., 0.], ..rest };
        assert!(should_send(&rest, &moving));
        assert!(should_send(&moving, &rest), "the release reaches the core once");
        assert!(!should_send(&rest, &rest));
    }
}
