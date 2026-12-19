//! The webcam's power, `MSI_Device[0]` (EC `0x2E`) bit 1.
//!
//! The vendor's SCM program wrote this bit from the toggle in its panel, as a
//! read-modify-write of the whole byte, and the Fn key flips it in the firmware
//! too — which is why the menu follows the byte and not the click.
//!
//! NOT TESTED ON THIS MACHINE YET: the write below has never been run here. The
//! decoding of the bit is from the program's own "devices" line, and the
//! read-modify-write is the vendor's; whether the controller accepts the write
//! and powers the camera is to be learnt from the journal.

use crate::ec::{map, Machine};
use crate::handler;

/// `value` with the camera bit set or cleared and every other bit as it was, or
/// `None` if `value` is not a byte.
pub fn with_camera(value: i64, on: bool) -> Option<u8> {
    let value = u8::try_from(value).ok()?;
    let bit = u8::try_from(map::CAMERA_BIT).ok()?;
    Some(if on { value | bit } else { value & !bit })
}

/// Switches the camera, logging what happened. Never panics and never retries: if
/// the write fails or does not stick, the next menu refresh shows the true state.
pub fn set(machine: &Machine, on: bool) {
    let word = if on { "on" } else { "off" };
    let Some(current) = machine.read_byte(&map::DEVICE_STATE) else {
        handler::note(&format!("camera {word}: could not read MSI_Device[0]"));
        return;
    };
    let Some(next) = with_camera(current, on) else {
        handler::note(&format!(
            "camera {word}: MSI_Device[0] reads {current}, not a byte"
        ));
        return;
    };

    // `Machine::write` skips an unchanged byte and reads the result back.
    match machine.write(&map::DEVICE_STATE, next) {
        Ok(true) => handler::note(&format!(
            "camera {word}: MSI_Device[0] 0x{current:02X} -> 0x{next:02X}"
        )),
        Ok(false) => handler::note(&format!(
            "camera {word}: MSI_Device[0] already 0x{current:02X}"
        )),
        Err(e) => handler::note(&format!(
            "camera {word}: MSI_Device[0] 0x{current:02X} -> 0x{next:02X} failed: {e:#}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_camera_bit_changes() {
        assert_eq!(with_camera(0x49, true), Some(0x4B));
        assert_eq!(with_camera(0x4B, false), Some(0x49));
        assert_eq!(with_camera(0x4B, true), Some(0x4B));
        assert_eq!(with_camera(0x49, false), Some(0x49));
        assert_eq!(with_camera(0x00, true), Some(0x02));
        assert_eq!(with_camera(0xFF, false), Some(0xFD));
    }

    #[test]
    fn a_value_that_is_not_a_byte_is_refused() {
        assert_eq!(with_camera(256, true), None);
        assert_eq!(with_camera(-1, false), None);
    }
}
