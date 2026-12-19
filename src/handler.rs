//! Taking the buttons from the firmware and acting on the events they raise.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use anyhow::Result;

use crate::ec::{map, Machine};
use crate::{actions, buttons, camera, cooling, economy, journal, paths, readings, win};

/// How often the keeper checks the handover flag and the fan curve while the
/// handler runs.
const KEEP_EVERY: Duration = Duration::from_secs(5);

/// How long to wait before subscribing again after the subscription fails.
const RESUBSCRIBE_AFTER: Duration = Duration::from_secs(5);

/// Whether the buttons have been handed back for good. Every write of the flag
/// happens under this lock, and so does every write of the fan curve, so the
/// keeper cannot take the buttons again, or raise the curve again, in the moment
/// between the release on the way out and the process ending.
static RELEASED: Mutex<bool> = Mutex::new(false);

/// Takes the buttons from the firmware, then blocks, handling events until the
/// process ends.
pub fn listen() -> Result<()> {
    // Before the keeper starts, so a saved choice is known by its first step.
    cooling::load();
    economy::load();
    let machine = Machine::open()?;

    match machine.set_handover(true) {
        Ok(true) => println!("took the buttons ({} -> 1)", map::HANDOVER.class),
        Ok(false) => println!("the buttons were already handed over"),
        // Worth continuing: the handover may have happened earlier in this
        // boot, in which case the events arrive anyway.
        Err(e) => eprintln!("WARNING: could not take the buttons: {e:#}"),
    }
    std::thread::spawn(keep_the_buttons);

    if let Err(e) = actions::write_template() {
        eprintln!("could not create the actions file: {e:#}");
    }

    println!("actions: {}", paths::actions().display());
    println!("listening for MSI_Event; log: {}", paths::log().display());

    // A subscription that has failed keeps failing: its iterator returns the
    // same error at once, for ever. So an error ends that subscription and a
    // new one is made after a pause, instead of spinning on the old one. Only
    // the first failure of a streak is logged.
    let mut failing = false;
    loop {
        let error = match machine.events() {
            Ok(events) => {
                let mut error = None;
                for indication in events {
                    match indication {
                        Ok(event) => {
                            if std::mem::take(&mut failing) {
                                note("the subscription is delivering again");
                            }
                            handle(&machine, event.code);
                        }
                        Err(e) => {
                            error = Some(anyhow::Error::from(e));
                            break;
                        }
                    }
                }
                error.unwrap_or_else(|| anyhow::anyhow!("the subscription ended"))
            }
            Err(e) => e,
        };

        if !std::mem::replace(&mut failing, true) {
            note(&format!(
                "subscription error, will keep retrying: {error:#}"
            ));
        }
        std::thread::sleep(RESUBSCRIBE_AFTER);
    }
}

/// A line for the console and the log that is not about a button press.
pub fn note(text: &str) {
    eprintln!("{text}");
    journal::append(&format!("{:26}{text}", ""));
}

/// Puts the handover flag back whenever something has cleared it underneath the
/// running handler, and keeps the fan curve where the user asked for it.
///
/// The controller resets the flag on a cold start, and whether sleep does the
/// same was an open question; either way a handler that wrote it once at
/// startup would sit there deaf afterwards, its subscription alive and silent.
/// Each re-arm is logged, which also answers the question the next time the
/// machine sleeps. The first pass runs at once rather than after a sleep, so a
/// saved cooling choice takes effect at startup; the fan curve is stepped by
/// [`cooling::apply`] on every pass, since the firmware rewrites it.
// Held across the write on purpose: that is what the lock is for.
#[allow(clippy::significant_drop_tightening)]
fn keep_the_buttons() {
    let Ok(machine) = Machine::open() else {
        return;
    };

    loop {
        let released = RELEASED.lock().unwrap_or_else(PoisonError::into_inner);
        if *released {
            return;
        }
        // Reads one instance, and writes only if it finds the flag cleared.
        if matches!(machine.set_handover(true), Ok(true)) {
            note("the handover flag had been cleared; took the buttons again");
        }
        cooling::apply(&machine);
        economy::apply(&machine);

        // Not held while asleep, or the release on the way out would wait.
        drop(released);
        std::thread::sleep(KEEP_EVERY);
    }
}

/// Everything that happens on a button press.
///
/// Nothing is done about the fan: Cooler Boost is carried out by the controller
/// before the event even arrives. The volume keys are left alone too, because
/// Windows already handles them over HID and acting on them here would double
/// the keypress — which is why the kernel driver ignores them as well.
fn handle(machine: &Machine, code: u32) {
    let name = buttons::name(code);
    println!("0x{code:06X}  {name}");

    // One reading serves both log lines. An earlier version took eleven WMI
    // round trips per press to produce the same two.
    let ec = machine.read();
    let power = machine.power();
    let status = readings::summary(&ec, power.as_ref());
    journal::append(&format!("0x{code:06X}  {name:16}  {status}"));
    journal::append(&format!("{:26}{}", "", readings::dump(&ec)));

    // The actions file is read per press rather than at startup, so editing it
    // takes effect without restarting the handler.
    match actions::load().get(&code) {
        Some(command) => match actions::run(command) {
            Ok(()) => journal::append(&format!("{:26}ran: {command}", "")),
            Err(e) => journal::append(&format!("{:26}FAILED to run {command}: {e:#}", "")),
        },
        // Nothing mapped yet, so a free button at least reports the machine.
        None if buttons::FREE.contains(&code) => {
            win::notify("msi-hotkeys", &readings::brief(&ec, power.as_ref()));
        }
        None => {}
    }
}

/// Switches the camera for a click on the tray menu. The tray's thread must not
/// do WMI, so the work goes to a thread started for it, as in
/// [`release_buttons`]. It takes the same lock, which makes a click that lands
/// during the exit either finish before the release or do nothing.
// Held across the write on purpose: that is what the lock is for.
#[allow(clippy::significant_drop_tightening)]
pub fn set_camera(on: bool) {
    std::thread::spawn(move || {
        let released = RELEASED.lock().unwrap_or_else(PoisonError::into_inner);
        if *released {
            return;
        }
        match Machine::open() {
            Ok(machine) => camera::set(&machine, on),
            Err(e) => note(&format!("camera: could not open WMI: {e:#}")),
        }
    });
}

/// Hands the buttons back to the firmware. Called on the way out, from whichever
/// thread is leaving — the tray's, the console's signal thread, or the window
/// procedure Windows calls at shutdown.
///
/// The write is done on a thread started for it. WMI queries made on the tray's
/// thread have been seen to return nothing, for a reason that was never pinned
/// down, and a release that silently does nothing is the one failure this
/// function exists to prevent; a fresh thread owes nothing to whatever state
/// the caller's is in. The fan curve is put back first, and a failure there does
/// not stop the buttons being handed back. The outcome goes to the log as well, because in tray mode
/// there is no console to print it on.
// Held across the write on purpose: that is what the lock is for.
#[allow(clippy::significant_drop_tightening)]
pub fn release_buttons() {
    let mut released = RELEASED.lock().unwrap_or_else(PoisonError::into_inner);
    *released = true;

    let outcome = std::thread::spawn(|| {
        let machine = Machine::open()?;
        cooling::restore(&machine);
        economy::restore(&machine);
        machine.set_handover(false)
    })
    .join();

    match outcome {
        Ok(Ok(true)) => note("handed the buttons back"),
        Ok(Ok(false)) => note("the firmware already had the buttons"),
        Ok(Err(e)) => note(&format!("could not hand the buttons back: {e:#}")),
        Err(_) => note("could not hand the buttons back: the release thread panicked"),
    }
}
