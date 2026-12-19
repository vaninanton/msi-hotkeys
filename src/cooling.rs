//! "Усиленное охлаждение": the top two points of the CPU fan curve held at
//! 100 %.
//!
//! The curve lives in the controller as plain bytes (see
//! [`map::ENHANCED_POINTS`]), and the firmware rewrites them from time to time,
//! so switching the feature on once is not enough: [`apply`] is an idempotent
//! step that the handler's keeper thread repeats every few seconds. It
//! remembers what it found in each byte before overwriting it, and [`restore`]
//! puts those values back on the way out.
//!
//! If the process is killed without the chance to restore, the curve simply
//! stays stronger until the firmware rewrites it or the machine cold-boots.
//! That is accepted: the fan running harder is the safe way to be wrong.
//!
//! The program never writes anything but [`map::ENHANCED_VALUE`] or a value it
//! read from that same byte earlier in this run.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, PoisonError};

use anyhow::{Context, Result};

use crate::ec::{map, Byte, Machine};
use crate::{handler, paths};

/// Whether the user wants the curve raised.
static WANTED: AtomicBool = AtomicBool::new(false);

/// The factory value last seen in each of [`map::ENHANCED_POINTS`], if the
/// program has raised that byte and not yet put it back.
static REMEMBERED: Mutex<[Option<i64>; 2]> = Mutex::new([None; 2]);

/// Whether the last [`apply`] failed, so an error is logged once per streak
/// rather than every tick.
static FAILING: AtomicBool = AtomicBool::new(false);

static LOADED: Once = Once::new();

/// What to do with one byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Write the raised value; `remember` is the factory value to keep.
    Raise {
        remember: i64,
    },
    /// Write the remembered factory value back.
    Restore {
        to: i64,
    },
    Nothing,
}

/// The whole decision, kept apart from WMI so it can be tested.
///
/// A byte already at the raised value while wanted is left alone and, above all,
/// does not replace the remembered value with the raised one. A byte that reads
/// something else while wanted has been rewritten by the firmware: that is the
/// new factory value. With nothing remembered there is nothing to put back, and
/// a value is never invented.
fn decide(wanted: bool, current: i64, remembered: Option<i64>) -> Step {
    let raised = current == i64::from(map::ENHANCED_VALUE);
    if wanted {
        if raised {
            Step::Nothing
        } else {
            Step::Raise { remember: current }
        }
    } else if raised {
        remembered.map_or(Step::Nothing, |to| Step::Restore { to })
    } else {
        Step::Nothing
    }
}

/// What the file holds. Anything unrecognised means factory: a mangled file must
/// not leave the fan forced.
fn parse(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case("enhanced")
}

/// Reads the saved choice. Called at startup from every mode, and once only.
pub fn load() {
    LOADED.call_once(|| {
        let saved = std::fs::read_to_string(paths::cooling()).is_ok_and(|text| parse(&text));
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
        handler::note(&format!("could not save the cooling choice: {e:#}"));
    }
}

fn save(on: bool) -> Result<()> {
    let path = paths::cooling();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).context("could not create the data directory")?;
    }
    std::fs::write(&path, if on { "enhanced" } else { "factory" })
        .with_context(|| format!("could not write {}", path.display()))
}

/// One idempotent step towards what the user wants. Errors are logged once per
/// streak.
pub fn apply(machine: &Machine) {
    match pass(machine, wanted()) {
        Ok(()) => {
            if FAILING.swap(false, Ordering::Relaxed) {
                handler::note("enhanced cooling: working again");
            }
        }
        Err(e) => {
            if !FAILING.swap(true, Ordering::Relaxed) {
                handler::note(&format!("enhanced cooling: {e:#}"));
            }
        }
    }
}

/// Puts back every remembered factory value, whatever the choice is. A no-op if
/// [`apply`] never raised anything.
pub fn restore(machine: &Machine) {
    if let Err(e) = pass(machine, false) {
        handler::note(&format!("could not restore the fan curve: {e:#}"));
    }
}

/// Looks at each of the bytes and does what [`decide`] says.
fn pass(machine: &Machine, wanted: bool) -> Result<()> {
    for (slot, byte) in map::ENHANCED_POINTS.iter().enumerate() {
        // A failed read says nothing about the byte: leave it for the next tick.
        let Some(current) = machine.read_byte(byte) else {
            continue;
        };
        let remembered = lock()[slot];

        match decide(wanted, current, remembered) {
            Step::Nothing => {}
            Step::Raise { remember } => {
                // Remembered first: if the write half-lands, the value is not lost.
                lock()[slot] = Some(remember);
                write(machine, byte, map::ENHANCED_VALUE)?;
                handler::note(&format!(
                    "enhanced cooling: {} {remember} -> {}",
                    label(byte),
                    map::ENHANCED_VALUE
                ));
            }
            Step::Restore { to } => {
                let value = u8::try_from(to).context("the remembered value is not a byte")?;
                write(machine, byte, value)?;
                lock()[slot] = None;
                handler::note(&format!(
                    "enhanced cooling off: {} {} -> {to}",
                    label(byte),
                    map::ENHANCED_VALUE
                ));
            }
        }
    }
    Ok(())
}

fn write(machine: &Machine, byte: &Byte, value: u8) -> Result<()> {
    machine
        .write(byte, value)
        .with_context(|| format!("could not write {}", label(byte)))?;
    Ok(())
}

fn lock() -> std::sync::MutexGuard<'static, [Option<i64>; 2]> {
    REMEMBERED.lock().unwrap_or_else(PoisonError::into_inner)
}

fn label(byte: &Byte) -> String {
    format!("{}[{}]", byte.class, byte.index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raising_remembers_the_factory_value() {
        assert_eq!(decide(true, 76, None), Step::Raise { remember: 76 });
        assert_eq!(decide(true, 86, Some(76)), Step::Raise { remember: 86 });
    }

    #[test]
    fn already_raised_does_nothing_and_keeps_the_memory() {
        assert_eq!(decide(true, 100, Some(76)), Step::Nothing);
        assert_eq!(decide(true, 100, None), Step::Nothing);
    }

    #[test]
    fn switching_off_restores() {
        assert_eq!(decide(false, 100, Some(76)), Step::Restore { to: 76 });
    }

    #[test]
    fn switching_off_with_nothing_remembered_invents_nothing() {
        assert_eq!(decide(false, 100, None), Step::Nothing);
    }

    #[test]
    fn a_byte_the_firmware_already_changed_is_not_restored() {
        assert_eq!(decide(false, 86, Some(76)), Step::Nothing);
        assert_eq!(decide(false, 76, None), Step::Nothing);
    }

    #[test]
    fn a_firmware_rewrite_while_wanted_raises_again() {
        // 76 -> 100 by us, then the firmware swaps the curve to its other set.
        assert_eq!(decide(true, 100, Some(76)), Step::Nothing);
        assert_eq!(decide(true, 86, Some(76)), Step::Raise { remember: 86 });
        assert_eq!(decide(true, 76, Some(86)), Step::Raise { remember: 76 });
    }

    #[test]
    fn parses_the_saved_choice() {
        assert!(parse("enhanced"));
        assert!(parse("  Enhanced\r\n"));
        assert!(parse("ENHANCED"));
        assert!(!parse("factory"));
        assert!(!parse(""));
        assert!(!parse("enhanced please"));
        assert!(!parse("1"));
    }
}
