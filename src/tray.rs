//! The notification-area icon: live readings in the menu, and a quit that hands
//! the buttons back on the way out.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::ec::Machine;
use crate::{cooling, economy, glyph, handler, readings, win};

/// How often the readings are taken.
const INTERVAL: Duration = Duration::from_secs(1);

/// How often the menu and the tooltip pick up what the poller published. Under
/// the polling interval so a new reading shows without waiting a whole extra
/// second.
const REFRESH: Duration = Duration::from_millis(250);

/// Room at the end of every line. A popup menu takes its width once, when it
/// opens, and a line that grows while it is open would be cut; a reading moves
/// by a character or two, which this covers.
const SLACK: &str = "\u{2002}\u{2002}";

/// Runs until the user picks Выход.
///
/// Three threads, for reasons that are not stylistic. The subscription blocks,
/// so it cannot share a thread with anything. The readings are not taken on
/// this thread either: a WMI connection made here once the tray existed was
/// seen to open while every query returned nothing. Why was never established —
/// it was put down to the tray making this thread a single-threaded apartment,
/// but neither `tray-icon` nor `muda` initialises COM at all — so the rule is
/// kept as an observation: this thread does nothing but pump messages and copy
/// strings, and the release on the way out runs on a thread of its own.
///
/// The copying is done by a thread timer rather than by the loop below. An open
/// menu runs its own modal message loop inside `TrackPopupMenu`, and this loop
/// stands still until the menu closes; the modal loop does dispatch timers,
/// though, so the readings in an open menu keep moving.
pub fn run() -> Result<()> {
    // Here rather than only in the handler: the menu below is built while the
    // handler's thread is still starting, and the checkbox needs the saved
    // choice. `load` runs once however many callers there are.
    cooling::load();
    economy::load();
    std::thread::spawn(|| {
        if let Err(e) = handler::listen() {
            eprintln!("handler stopped: {e:#}");
        }
    });

    let published = spawn_poller();

    // Disabled items: a native menu has no other way to show a line of text, and
    // greyed out is also the honest look for something that is a reading rather
    // than a command.
    let lines: Vec<MenuItem> = (0..readings::LINES)
        .map(|_| MenuItem::new("…", false, None))
        .collect();
    let enhanced = CheckMenuItem::new("Усиленное охлаждение", true, cooling::wanted(), None);
    let economy = CheckMenuItem::new("Экономный режим", true, economy::wanted(), None);
    // Starts unticked and is set from the byte at the first refresh.
    let camera = CheckMenuItem::new("Камера", true, false, None);
    let quit = MenuItem::new("Выход", true, None);

    let menu = Menu::new();
    let mut remaining = lines.iter();
    for (group, count) in readings::GROUPS.iter().enumerate() {
        if group > 0 {
            menu.append(&PredefinedMenuItem::separator())?;
        }
        for line in remaining.by_ref().take(*count) {
            menu.append(line)?;
        }
    }
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&enhanced)?;
    menu.append(&economy)?;
    menu.append(&camera)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&quit)?;

    let light = win::taskbar_is_light();
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_icon(icon(light)?)
        .with_tooltip("msi-hotkeys")
        .build()?;

    VIEW.with(|view| {
        *view.borrow_mut() = Some(View {
            lines,
            camera: camera.clone(),
            tray,
            published,
            shown: Published::default(),
            light,
        });
    });
    refresh();
    let timer = win::start_timer(REFRESH, refresh);

    // Shutdown, restart and sign-out end the process without passing through
    // Выход, so the firmware gets the buttons back from here instead.
    if !win::on_session_end(handler::release_buttons) {
        eprintln!("could not watch for the end of the session");
    }

    loop {
        win::pump_messages();

        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == *quit.id() {
                win::stop_timer(timer);
                // Dropping the tray icon here, on its own thread, removes it.
                VIEW.with(|view| view.borrow_mut().take());
                handler::release_buttons();
                return Ok(());
            }
            if event.id == *enhanced.id() {
                // The menu has already flipped the tick by the time the event
                // arrives, so its state is the new choice.
                cooling::set_wanted(enhanced.is_checked());
            }
            if event.id == *economy.id() {
                economy::set_wanted(economy.is_checked());
            }
            if event.id == *camera.id() {
                // The tick is only the request; the next refresh puts it back
                // to whatever the byte really says.
                handler::set_camera(camera.is_checked());
            }
        }

        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Everything the timer needs. A timer callback takes no context, so it lives
/// with the thread that owns the tray — the only thread that touches it.
struct View {
    lines: Vec<MenuItem>,
    camera: CheckMenuItem,
    tray: TrayIcon,
    published: Arc<Mutex<Published>>,
    shown: Published,
    light: bool,
}

thread_local! {
    static VIEW: RefCell<Option<View>> = const { RefCell::new(None) };
}

/// Copies the latest readings into the menu and the tooltip, if they changed.
fn refresh() {
    VIEW.with(|view| {
        // Busy means a call from inside one already running; the next tick
        // will do.
        let Ok(mut view) = view.try_borrow_mut() else {
            return;
        };
        let Some(view) = view.as_mut() else {
            return;
        };

        // A poisoned lock would mean the poller died mid-write: keep showing
        // the last good readings rather than taking the tray down with it.
        let latest = match view.published.lock() {
            Ok(published) => published.clone(),
            Err(_) => return,
        };
        // Before the early return below: a click flips the tick whether or not
        // the byte followed, and the byte is what the menu must show. Unknown
        // leaves the tick as it is.
        if let Some(on) = latest.camera {
            if view.camera.is_checked() != on {
                view.camera.set_checked(on);
            }
        }
        if latest == view.shown {
            return;
        }

        for (item, text) in view.lines.iter().zip(&latest.lines) {
            item.set_text(format!("{text}{SLACK}"));
        }
        // The menu, if it is open, does not repaint on its own.
        win::redraw_open_menus();
        let _ = view
            .tray
            .set_tooltip(Some(format!("msi-hotkeys\n{}", latest.tooltip)));
        view.shown = latest;

        // Checked at the readings' pace, so a theme switch shows within a
        // second without a timer of its own.
        let light = win::taskbar_is_light();
        if light != view.light {
            if let Ok(icon) = icon(light) {
                let _ = view.tray.set_icon(Some(icon));
                view.light = light;
            }
        }
    });
}

/// What the polling thread hands to the tray: the menu lines and the tooltip,
/// already formatted. The menu never touches WMI.
#[derive(Clone, Default, PartialEq, Eq)]
struct Published {
    lines: Vec<String>,
    tooltip: String,
    /// The camera byte's bit, when it read.
    camera: Option<bool>,
}

/// Reads the machine on a thread of its own and publishes the formatted result.
fn spawn_poller() -> Arc<Mutex<Published>> {
    let published = Arc::new(Mutex::new(Published {
        lines: vec!["…".to_string(); readings::LINES],
        tooltip: "читаю…".to_string(),
        camera: None,
    }));

    let writer = Arc::clone(&published);
    std::thread::spawn(move || {
        let machine = match Machine::open() {
            Ok(machine) => machine,
            Err(e) => {
                // The menu is the only place this can be reported: there is no
                // console in tray mode.
                if let Ok(mut published) = writer.lock() {
                    published.lines = vec![format!("{e:#}")];
                    published.tooltip = format!("{e:#}");
                    published.camera = None;
                }
                return;
            }
        };

        loop {
            let ec = machine.read();
            let power = machine.power();
            let next = Published {
                lines: readings::lines(&ec, power.as_ref()).to_vec(),
                tooltip: readings::brief(&ec, power.as_ref()),
                camera: readings::camera(&ec),
            };
            match writer.lock() {
                Ok(mut published) => *published = next,
                // The tray thread is gone, so there is nobody to publish to.
                Err(_) => return,
            }
            std::thread::sleep(INTERVAL);
        }
    });

    published
}

/// The icon, drawn rather than shipped: the fan glyph in the colour the
/// system's own tray icons use — white on a dark taskbar, black on a light one.
fn icon(light_taskbar: bool) -> Result<Icon> {
    const SIZE: u32 = 32;
    let colour = if light_taskbar {
        [0, 0, 0]
    } else {
        [255, 255, 255]
    };
    Icon::from_rgba(glyph::rgba(SIZE, colour), SIZE, SIZE)
        .map_err(|e| anyhow!("could not build the icon: {e}"))
}
