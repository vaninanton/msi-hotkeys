//! "Экономный режим": the firmware's ECO shift mode, which switches CPU turbo
//! boost off.
//!
//! The mode lives in one byte, `MSI_System[7]` (EC `0xF2`). Decoded from the
//! vendor's Dragon Gaming Center: bit 7 says the firmware supports shift modes
//! (the vendor program never writes while it is clear), bit 6 says software
//! controls the mode, bits 0..1 are the mode itself — 0 Sport, 1 Comfort, 2 ECO.
//! So `0xC0` is Sport, `0xC1` Comfort, `0xC2` ECO, and `0x80` is "released",
//! what the vendor program writes on exit.
//!
//! Measured on this machine, 2026-12-20: `0xC2` turns turbo boost off (about
//! 22 % less single-thread speed, 8 °C cooler), and boost *stays* off after
//! `0x80` is written, because the last mode remains latched in the firmware.
//! `0xC1` turns it back on. Hence the way out of ECO is Comfort first, release
//! second. The byte reads `0x80` at rest.
//!
//! Like [`cooling`](crate::cooling), the choice is kept in a file and a step is
//! repeated by the handler's keeper thread. The program writes exactly three
//! values, and only through [`Setting`]: `0xC2`, `0xC1` and `0x80`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

use anyhow::{Context, Result};

use crate::ec::{map, Machine};
use crate::{handler, paths};

/// Whether the user wants ECO.
static WANTED: AtomicBool = AtomicBool::new(false);

/// Whether the last [`apply`] failed, so an error is logged once per streak.
static FAILING: AtomicBool = AtomicBool::new(false);

static LOADED: Once = Once::new();

/// Bit 7: the firmware has shift modes at all.
const SUPPORTED: i64 = 0x80;
/// Bit 6: software, not the firmware, picks the mode.
const SOFTWARE: i64 = 0x40;
/// Bits 0..1: the mode.
const MODE_MASK: i64 = 0b11;

/// The only values this module can write. There is no constructor from a number,
/// so nothing else can reach the controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    /// `0xC2`.
    Eco,
    /// `0xC1`.
    Comfort,
    /// `0x80`: software lets go; the mode itself stays latched.
    Release,
}

impl Setting {
    const fn byte(self) -> u8 {
        match self {
            Self::Eco => 0xC2,
            Self::Comfort => 0xC1,
            Self::Release => 0x80,
        }
    }
}

/// The value the byte reads when ECO is in force.
const ECO: i64 = 0xC2;
const COMFORT: i64 = 0xC1;
const SPORT: i64 = 0xC0;

/// Whether a reading says the firmware supports shift modes. A machine that does
/// not, or a byte that did not read, is never written to.
const fn supported(current: Option<i64>) -> Option<i64> {
    match current {
        Some(value) if value & SUPPORTED != 0 => Some(value),
        _ => None,
    }
}

/// What one keeper tick does, kept apart from WMI so it can be tested.
///
/// Wanting ECO writes it unless it is there. Not wanting it writes only to undo
/// ECO — which also repairs a state left by a killed process — and leaves every
/// other value to whoever set it.
fn decide(wanted: bool, current: Option<i64>) -> Option<Setting> {
    let value = supported(current)?;
    match (wanted, value == ECO) {
        (true, false) => Some(Setting::Eco),
        (false, true) => Some(Setting::Comfort),
        _ => None,
    }
}

/// What leaving does, in order. From ECO the way out is Comfort, which brings
/// boost back, then release. From Comfort or Sport only the release. Anything
/// else — `0x80` already, an unknown mode, no support, no reading — is left as
/// found.
const fn release_steps(current: Option<i64>) -> &'static [Setting] {
    match supported(current) {
        Some(ECO) => &[Setting::Comfort, Setting::Release],
        Some(COMFORT | SPORT) => &[Setting::Release],
        _ => &[],
    }
}

/// What the file holds. Anything unrecognised means normal.
fn parse(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case("eco")
}

/// Reads the saved choice. Called at startup from every mode, and once only.
pub fn load() {
    LOADED.call_once(|| {
        let saved = std::fs::read_to_string(paths::economy()).is_ok_and(|text| parse(&text));
        WANTED.store(saved, Ordering::Relaxed);
    });
}

pub fn wanted() -> bool {
    WANTED.load(Ordering::Relaxed)
}

/// Sets the choice and saves it. The keeper thread acts on it within one tick.
pub fn set_wanted(on: bool) {
    WANTED.store(on, Ordering::Relaxed);
    if let Err(e) = save(on) {
        handler::note(&format!("could not save the economy choice: {e:#}"));
    }
}

fn save(on: bool) -> Result<()> {
    let path = paths::economy();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).context("could not create the data directory")?;
    }
    std::fs::write(&path, if on { "eco" } else { "normal" })
        .with_context(|| format!("could not write {}", path.display()))
}

/// One idempotent step towards what the user wants. Errors are logged once per
/// streak.
pub fn apply(machine: &Machine) {
    let current = machine.read_byte(&map::SHIFT_MODE);
    let result =
        decide(wanted(), current).map_or(Ok(()), |setting| write(machine, current, setting));
    match result {
        Ok(()) => {
            if FAILING.swap(false, Ordering::Relaxed) {
                handler::note("economy mode: working again");
            }
        }
        Err(e) => {
            if !FAILING.swap(true, Ordering::Relaxed) {
                handler::note(&format!("economy mode: {e:#}"));
            }
        }
    }
}

/// Lets go of the shift mode on the way out, whatever the choice is. The saved
/// choice is untouched, so the next start applies it again.
pub fn restore(machine: &Machine) {
    let mut current = machine.read_byte(&map::SHIFT_MODE);
    for setting in release_steps(current) {
        if let Err(e) = write(machine, current, *setting) {
            handler::note(&format!("could not release the shift mode: {e:#}"));
            return;
        }
        current = Some(i64::from(setting.byte()));
    }
}

fn write(machine: &Machine, was: Option<i64>, setting: Setting) -> Result<()> {
    machine
        .write(&map::SHIFT_MODE, setting.byte())
        .context("could not write MSI_System[7]")?;
    handler::note(&format!(
        "economy mode: MSI_System[7] 0x{:02X} -> 0x{:02X}",
        was.unwrap_or(0),
        setting.byte()
    ));
    Ok(())
}

/// The byte in words, for the status screen.
pub fn describe(value: Option<i64>) -> String {
    let Some(value) = value else {
        return "unreadable".to_string();
    };
    let raw = format!("0x{value:02X}");
    if value & SUPPORTED == 0 {
        return format!("{raw}: shift modes not supported");
    }
    if value & SOFTWARE == 0 {
        return format!("{raw}: supported, not under software control (released)");
    }
    let mode = match value & MODE_MASK {
        0 => "Sport",
        1 => "Comfort",
        2 => "ECO",
        _ => "unknown mode",
    };
    format!("{raw}: supported, software-controlled, {mode}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_only_values_ever_written() {
        assert_eq!(Setting::Eco.byte(), 0xC2);
        assert_eq!(Setting::Comfort.byte(), 0xC1);
        assert_eq!(Setting::Release.byte(), 0x80);
    }

    #[test]
    fn nothing_is_written_without_support_or_a_reading() {
        for wanted in [true, false] {
            assert_eq!(decide(wanted, None), None);
            assert_eq!(decide(wanted, Some(0x00)), None);
            assert_eq!(decide(wanted, Some(0x42)), None);
            assert_eq!(decide(wanted, Some(0x02)), None);
        }
        assert_eq!(release_steps(None), &[]);
        assert_eq!(release_steps(Some(0x02)), &[]);
        assert_eq!(release_steps(Some(0x42)), &[]);
    }

    #[test]
    fn wanting_eco_writes_it_unless_it_is_there() {
        assert_eq!(decide(true, Some(0x80)), Some(Setting::Eco));
        assert_eq!(decide(true, Some(0xC0)), Some(Setting::Eco));
        assert_eq!(decide(true, Some(0xC1)), Some(Setting::Eco));
        assert_eq!(decide(true, Some(0xC4)), Some(Setting::Eco));
        assert_eq!(decide(true, Some(0xC2)), None);
    }

    #[test]
    fn not_wanting_eco_only_undoes_eco() {
        assert_eq!(decide(false, Some(0xC2)), Some(Setting::Comfort));
        assert_eq!(decide(false, Some(0x80)), None);
        assert_eq!(decide(false, Some(0xC0)), None);
        assert_eq!(decide(false, Some(0xC1)), None);
        assert_eq!(decide(false, Some(0xC4)), None);
    }

    #[test]
    fn leaving_goes_through_comfort_only_from_eco() {
        assert_eq!(
            release_steps(Some(0xC2)),
            &[Setting::Comfort, Setting::Release]
        );
        assert_eq!(release_steps(Some(0xC1)), &[Setting::Release]);
        assert_eq!(release_steps(Some(0xC0)), &[Setting::Release]);
        assert_eq!(release_steps(Some(0x80)), &[]);
        assert_eq!(release_steps(Some(0xC4)), &[]);
    }

    #[test]
    fn parses_the_saved_choice() {
        assert!(parse("eco"));
        assert!(parse("  ECO\r\n"));
        assert!(!parse("normal"));
        assert!(!parse(""));
        assert!(!parse("eco please"));
    }

    #[test]
    fn describes_the_byte() {
        assert_eq!(describe(None), "unreadable");
        assert_eq!(describe(Some(0x00)), "0x00: shift modes not supported");
        assert_eq!(
            describe(Some(0x80)),
            "0x80: supported, not under software control (released)"
        );
        assert_eq!(
            describe(Some(0xC0)),
            "0xC0: supported, software-controlled, Sport"
        );
        assert_eq!(
            describe(Some(0xC1)),
            "0xC1: supported, software-controlled, Comfort"
        );
        assert_eq!(
            describe(Some(0xC2)),
            "0xC2: supported, software-controlled, ECO"
        );
    }
}
