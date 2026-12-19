//! Reading the embedded controller through MSI's ACPI-WMI blocks.
//!
//! The machine exposes nine `MSI_*` classes in `root\WMI`. Each is a window onto
//! a handful of EC bytes: the firmware's `_WDG` block maps a class GUID to an
//! object id, its `WQ<id>` method lists the EC fields the window hands out, and
//! the `EC__` operation region declares those fields by name. Everything in
//! [`map`] below was decoded from this machine's own ACPI tables; the tools are
//! in `tools/acpi` and the result is written up in `docs/EC-MAP.md`.
//!
//! Reading needs administrator rights. Opening the namespace does not, which is
//! the trap: the refusal only arrives on the first read, so [`Machine::can_read`]
//! tests by reading.

use std::collections::HashMap;

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use wmi::{Variant, WMIConnection};

/// One named value inside a window.
#[derive(Clone, Copy, Debug)]
pub struct Byte {
    pub class: &'static str,
    pub property: &'static str,
    pub index: usize,
}

impl Byte {
    const fn new(class: &'static str, property: &'static str, index: usize) -> Self {
        Self {
            class,
            property,
            index,
        }
    }
}

/// The bytes this program uses, each with the EC address it decodes to.
///
/// Where an address also appears in Linux' `msi-ec`, `msi-laptop` or in `isw`,
/// they agree.
pub mod map {
    use super::Byte;

    /// EC `0x2D` bit 0 — the flag Linux' `msi-laptop` calls
    /// `MSI_STANDARD_EC_SCM_LOAD`: "set SCM load flag to disable BIOS fn key".
    /// While it is 0 the controller handles the buttons itself and raises no
    /// ACPI event, so a subscription sits there silent.
    pub const HANDOVER: Byte = Byte::new("MSI_Software", "Software", 0);
    /// EC `0x68`.
    pub const CPU_TEMPERATURE: Byte = Byte::new("MSI_CPU", "CPU", 1);
    /// EC `0x80`. Reads zero while the discrete card is powered down.
    pub const GPU_TEMPERATURE: Byte = Byte::new("MSI_VGA", "VGA", 1);
    /// EC `0x33` bit 0, which `msi-laptop` reads as the auto-fan flag: "if
    /// zero, fan rotates at maximal speed". On this firmware the controller
    /// clears it by itself when hot and sets it again when cool, and Cooler
    /// Boost leaves it alone across dozens of presses — so it reports the
    /// controller's own thermal override, not anything the user asked for. Shown
    /// on the status screen only.
    pub const FAN_AUTOMATIC: Byte = Byte::new("MSI_CPU", "CPU", 0);
    pub const FAN_AUTOMATIC_BIT: i64 = 1 << 0;
    /// Bit 3 of the same byte: set while the fan turns. Seen four times with no
    /// exception, once as a live transition — `0x05` with the tachometer at 0
    /// for a hundred seconds, then `0x0D` in the same second the tachometer
    /// jumped to 202. The controller stops the fan outright below the curve's
    /// first point, and this is how a stopped fan is told from a mid-update
    /// zero in the tachometer.
    pub const FAN_RUNNING_BIT: i64 = 1 << 3;
    /// EC `0x71`, what `msi-ec` and `isw` expose as the realtime CPU fan speed
    /// in percent. It is the curve's output for the current temperature: 0 below
    /// the first point, the point's value at and above it. Settled by writing —
    /// lowering the first point below the current temperature made it read that
    /// point's value within a second.
    ///
    /// The fan follows it: a recording under load on 2026-12-20 had the fan at
    /// 3490 rpm while this read 50, 4550 at 76 and 5140 at 86, each within
    /// seconds of the change. It was once written off as a display figure the
    /// fan ignores, because the fan "did not move when it read 100" — but that
    /// experiment ran with Cooler Boost on, which overrides the curve, and with
    /// the tachometer read upside down (see [`FAN_PERIOD`]).
    pub const CURVE_OUTPUT: Byte = Byte::new("MSI_CPU", "CPU", 2);
    /// EC `0x70`: reads 100 at all times.
    pub const FAN_BYTE_70: Byte = Byte::new("MSI_CPU", "CPU", 3);
    /// EC `0x89`, `0x71`'s counterpart for the GPU. Zero while the card sleeps.
    pub const GPU_FAN_BYTE_89: Byte = Byte::new("MSI_VGA", "VGA", 2);
    /// EC `0xE4` bits 0..2 as one field; bit 1 is Turbo in `msi-laptop`.
    #[allow(dead_code)] // decoded, but the menu no longer shows the profile
    pub const TURBO: Byte = Byte::new("MSI_System", "System", 0);
    /// EC `0xE4` bits 3..7 as one field, so bit 0 here is `0xE4` bit 3 — ECO in
    /// `msi-laptop` ("Power LED is green") — and bit 1 is `0xE4` bit 4, the
    /// touchpad, which this field was seen to track in step with
    /// [`TOUCHPAD`].
    #[allow(dead_code)] // decoded, but the menu no longer shows the profile
    pub const FUNCTIONS_HIGH: Byte = Byte::new("MSI_System", "System", 1);
    #[allow(dead_code)] // decoded, but the menu no longer shows the profile
    pub const ECO_BIT: i64 = 1 << 0;
    /// EC `0xF2`, `msi-ec`'s shift mode for this generation: `0xC0` Sport,
    /// `0xC1` Comfort, `0xC2` ECO, `0xC4` Turbo. Reads `0x80` here, which the
    /// driver reports as "unspecified" — nothing has set a mode since boot. In
    /// the vendor program's decoding bit 7 means shift modes are supported, bit 6
    /// that software controls them, bits 0..1 the mode; see [`crate::economy`].
    pub const SHIFT_MODE: Byte = Byte::new("MSI_System", "System", 7);
    /// EC `0xF4`, `msi-ec`'s fan mode. Reads `0x0C`, the "auto" value of the
    /// configs that use the `0x?C` encoding (`0x4C` basic, `0x8C` advanced).
    pub const FAN_MODE: Byte = Byte::new("MSI_System", "System", 9);
    /// EC `0x2E`: the state of the wireless parts. Bit numbers are
    /// `msi-laptop`'s.
    pub const DEVICE_STATE: Byte = Byte::new("MSI_Device", "Device", 0);
    /// EC `0x2F`: which of those parts the machine has at all.
    pub const DEVICE_PRESENT: Byte = Byte::new("MSI_Device", "Device", 1);
    /// EC `0x2B` bit 7: the touchpad, named from behaviour rather than from a
    /// source. Four slow presses of Fn+F3 flipped this bit each time, and an even
    /// number of them left it back at `0x80`, which is the state the machine
    /// normally runs in — so set means enabled.
    ///
    /// A faster burst of presses had left it alone, which is worth remembering
    /// before concluding that a byte does not track something: the touchpad was
    /// not toggling at that rate either.
    pub const TOUCHPAD: Byte = Byte::new("MSI_Device", "Device", 2);
    pub const TOUCHPAD_ON: i64 = 1 << 7;

    /// EC `0xCD`: the low byte of the fan tachometer, which is a *period* — the
    /// smaller the number, the faster the fan. `isw` reads the same word,
    /// `0xCC..0xCD` big-endian, and turns it into `478000 / value` rpm, "not
    /// exact but close (+-50RPM)".
    ///
    /// For two months this project read it the other way up, as a speed in
    /// unknown units: "75 at idle, 135 under Cooler Boost". It is the reverse —
    /// 137 is the slowest the fan runs (3490 rpm, the curve's 50 %), 105 and 93
    /// are the 76 % and 86 % steps, and 75 is Cooler Boost at 6370 rpm. Settled
    /// on 2026-12-20 by loading the CPU and watching the number fall as the
    /// machine heated, then climb back as it cooled. The spike to ~200 when the
    /// fan starts from rest, once filed as a mid-update sample, is the rotor
    /// still slow.
    pub const FAN_PERIOD: Byte = Byte::new("MSI_AP", "AP", 2);
    /// EC `0xCC`, the high byte of the same word. Never seen non-zero: it would
    /// take a fan under 1900 rpm.
    pub const FAN_PERIOD_HIGH: Byte = Byte::new("MSI_AP", "AP", 3);
    /// rpm = this / period. The vendor's own program computes
    /// `60_000_000 / (word × 2 × 62.5)`, which is 480 000 / word; the earlier
    /// 478 000 came from the open-source `isw`, which calls its figure "not exact
    /// but close". The two differ by 0.4 %, under the rounding to ten.
    pub const FAN_RPM_NUMERATOR: i64 = 480_000;
    /// Periods at or below this are faster than the curve can drive the fan,
    /// so they mean Cooler Boost. The boost plateau is 74..77 (about 6370 rpm);
    /// the factory curve tops out at 86 %, a period of 93, and even a curve
    /// written to 100 % settles at 80 (5980 rpm), measured 2026-12-20. Across
    /// 322 logged presses the plateau turns up with the curve output at 0, 50,
    /// 66 and 86 alike, which is what rules the curve out as its cause.
    pub const FAN_BOOST_PERIOD: i64 = 78;

    /// EC `0x30` bit 0, `POWS` in the firmware's own field names: running from
    /// the mains. Agreed with Windows on all 322 logged presses.
    pub const POWER_STATE: Byte = Byte::new("MSI_Power", "Power", 0);
    pub const ON_MAINS_BIT: i64 = 1 << 0;

    /// `MSI_Master_Battery` carries 16-bit words rather than bytes.
    pub mod battery {
        use super::Byte;

        /// EC `0x31`: bit 0 present, 1 charging, 2 discharging, 3 full.
        pub const FLAGS: Byte = Byte::new("MSI_Master_Battery", "Master_Battery", 0);
        /// Design capacity, mA·h (`MDC`): what the pack held when new.
        pub const DESIGN: Byte = Byte::new("MSI_Master_Battery", "Master_Battery", 1);
        pub const PERCENT: Byte = Byte::new("MSI_Master_Battery", "Master_Battery", 6);
        /// Full charge capacity, mA·h.
        pub const FULL: Byte = Byte::new("MSI_Master_Battery", "Master_Battery", 7);
        /// Current in mA, negative while discharging. The sign matters beyond
        /// the display: a reader that drops negative values shifts every later
        /// index in the window, which is a bug this project has already had.
        pub const CURRENT: Byte = Byte::new("MSI_Master_Battery", "Master_Battery", 8);
        /// Remaining capacity, mA·h.
        pub const LEFT: Byte = Byte::new("MSI_Master_Battery", "Master_Battery", 9);
        /// Millivolts.
        pub const VOLTAGE: Byte = Byte::new("MSI_Master_Battery", "Master_Battery", 10);
        /// Tenths of a kelvin.
        pub const TEMPERATURE: Byte = Byte::new("MSI_Master_Battery", "Master_Battery", 11);

        #[allow(dead_code)] // decoded flag, no longer shown by the menu
        pub const PRESENT: i64 = 1 << 0;
        pub const CHARGING: i64 = 1 << 1;
        #[allow(dead_code)] // decoded flag, no longer shown by the menu
        pub const DISCHARGING: i64 = 1 << 2;
        #[allow(dead_code)] // decoded flag, no longer shown by the menu
        pub const FULL_FLAG: i64 = 1 << 3;
    }

    /// `MSI_Software[6..34]`: the 28-byte firmware version string. The mainline
    /// documentation of MSI's `Get_EC()` method describes the same shape.
    pub const FIRMWARE_RANGE: std::ops::Range<usize> = 6..34;

    /// The camera's bit in [`DEVICE_STATE`] and [`DEVICE_PRESENT`]. The vendor's
    /// SCM wrote it from its panel toggle, as a read-modify-write of the byte.
    pub const CAMERA_BIT: i64 = 1 << 1;

    /// EC `0xC8:0xC9`, `MSI_AP[7]` high and `[6]` low: the input power from the
    /// mains adapter as a raw word. The vendor's formula is
    /// `W = N / 331 * 10 * 19.5`, so N × 195 / 331. Checked on this machine with
    /// the battery charging at 22.8 W: N = 89, 52 W, plausible. On battery the
    /// word reads about 2, which is noise, so it means nothing there.
    pub const ADAPTER_POWER_LOW: Byte = Byte::new("MSI_AP", "AP", 6);
    pub const ADAPTER_POWER_HIGH: Byte = Byte::new("MSI_AP", "AP", 7);
    /// EC `0xCA:0xCB`, `MSI_AP[5]` high and `[4]` low: where the vendor program
    /// reads a second, GPU fan's tachometer. This machine reads 0 there — it
    /// has one fan.
    pub const SECOND_FAN_LOW: Byte = Byte::new("MSI_AP", "AP", 4);
    pub const SECOND_FAN_HIGH: Byte = Byte::new("MSI_AP", "AP", 5);

    /// Bit masks within [`DEVICE_STATE`] and [`DEVICE_PRESENT`].
    pub const DEVICES: [(i64, &str, Gender); 4] = [
        (1 << 0, "Bluetooth", Gender::Masculine),
        (CAMERA_BIT, "камера", Gender::Feminine),
        (1 << 3, "WLAN", Gender::Masculine),
        (1 << 4, "3G", Gender::Masculine),
    ];

    /// The grammatical gender of a device's name, which decides between
    /// "выключен" and "выключена".
    #[derive(Clone, Copy, Debug)]
    pub enum Gender {
        Masculine,
        Feminine,
    }

    /// Bit 1 of [`TURBO`].
    #[allow(dead_code)] // decoded, but the menu no longer shows the profile
    pub const TURBO_BIT: i64 = 1 << 1;

    /// Every window the program reads, with the property each carries its value
    /// in. `MSI_Slave_Battery` is left out: all fourteen of its words are zero,
    /// this machine has one battery.
    ///
    /// `MSI_AP` is not side-effect free to read: the firmware's `WQAI` method, on
    /// reading index 1, executes `TDCE = TDVR`, which writes the constant `0x14`
    /// to EC `0xCE`. So index 1 of this window is a constant, not a sensor, and
    /// each pass over the windows pokes that address.
    pub const WINDOWS: [(&str, &str); 8] = [
        ("MSI_Software", "Software"),
        ("MSI_AP", "AP"),
        ("MSI_Device", "Device"),
        ("MSI_System", "System"),
        ("MSI_Power", "Power"),
        ("MSI_CPU", "CPU"),
        ("MSI_VGA", "VGA"),
        ("MSI_Master_Battery", "Master_Battery"),
    ];

    /// The two top points of the CPU fan curve: the bytes "enhanced cooling"
    /// raises. Instances 12..=17 of `MSI_CPU` are the six curve values in
    /// percent; only the last two are touched, so the low end of the curve
    /// keeps the fan quiet when the machine is cool.
    ///
    /// Measured on 2026-12-20: writing 100 into the values makes the single fan
    /// go from about 4550 to about 5980 rpm under load. The firmware swaps the
    /// whole `MSI_CPU` curve on its own between two factory sets, `50 56 66 76 76
    /// 76` while the discrete GPU sleeps and `50 56 66 76 86 86` while it is
    /// awake, so it overwrites these bytes from time to time and they have to be
    /// written again.
    ///
    /// The GPU curve in `MSI_VGA` is left alone because the fan does not follow
    /// it: with a game running, its output (`0x89`) was held at 100 for ten
    /// seconds while the fan stayed at 3570 rpm, and moved only when the CPU
    /// curve's output changed. The firmware looks after a hot GPU by swapping
    /// the CPU curve for the steeper set instead.
    pub const ENHANCED_POINTS: [Byte; 2] = [
        Byte::new("MSI_CPU", "CPU", 16),
        Byte::new("MSI_CPU", "CPU", 17),
    ];
    /// What [`ENHANCED_POINTS`] are raised to, in percent.
    pub const ENHANCED_VALUE: u8 = 100;

    /// Instances 5..11 of a fan window hold the temperature points and 12..18
    /// the fan value for each.
    pub const CURVE_TEMPERATURES: std::ops::Range<usize> = 5..11;
    pub const CURVE_VALUES: std::ops::Range<usize> = 12..18;
}

/// An `MSI_Event` indication. The field name differs from the WMI property, so
/// serde is told the wire name; `rename` on the struct makes the `wmi` crate
/// build `SELECT * FROM MSI_Event` for us.
#[derive(Deserialize, Debug)]
#[serde(rename = "MSI_Event")]
pub struct Event {
    #[serde(rename = "MSIEvt")]
    pub code: u32,
}

/// Mains and battery state from the documented WDM provider, kept as a
/// fallback for the figures the EC also reports.
#[derive(Deserialize, Debug)]
#[serde(rename = "BatteryStatus")]
#[serde(rename_all = "PascalCase")]
struct BatteryStatus {
    power_online: bool,
    charging: bool,
    discharging: bool,
    voltage: u32,
}

#[derive(Deserialize, Debug)]
#[serde(rename = "Win32_Battery")]
#[serde(rename_all = "PascalCase")]
struct Win32Battery {
    estimated_charge_remaining: Option<u16>,
}

/// What Windows says about power, as distinct from what the controller says.
#[derive(Clone, Copy, Debug)]
pub struct Power {
    pub on_mains: bool,
    pub charging: bool,
    pub discharging: bool,
    pub volts: f64,
    pub percent: Option<u16>,
}

/// The connections, and the operations on them.
///
/// Each connection initialises COM for the thread it is made on and is `!Send`,
/// so the compiler refuses to let one travel to another thread: every thread
/// that needs WMI opens its own `Machine`. One caveat learned the hard way — a
/// connection made on the thread that owns the tray icon was seen to return
/// nothing, for a reason never established. Give the readings a thread of their
/// own.
pub struct Machine {
    wmi: WMIConnection,
    cimv2: Option<WMIConnection>,
}

impl Machine {
    pub fn open() -> Result<Self> {
        let wmi = WMIConnection::with_namespace_path(r"root\WMI")
            .context(r"cannot reach root\WMI — the ACPI-WMI classes are not readable here")?;
        // Optional: without it the battery percentage loses its fallback and
        // everything else still works.
        let cimv2 = WMIConnection::with_namespace_path(r"root\cimv2").ok();
        Ok(Self { wmi, cimv2 })
    }

    /// Whether the ACPI classes answer at all. Connecting succeeds without
    /// administrator rights and the refusal — `WBEM_E_ACCESS_DENIED`,
    /// `0x8004_1003` — comes on the first read, so reading is the only honest
    /// way to test it.
    pub fn can_read(&self) -> bool {
        self.window(map::HANDOVER.class, map::HANDOVER.property)
            .is_some()
    }

    /// Every window in one pass: one read serves the readings, the raw dump and
    /// the channel state, so the three cannot drift apart.
    pub fn read(&self) -> Ec {
        let windows = map::WINDOWS
            .iter()
            .map(|(class, property)| (*class, self.window(class, property)))
            .collect();
        Ec { windows }
    }

    /// One window, in instance order. Enumeration order is not guaranteed, so
    /// instances are sorted by the index in their name; comparing windows by
    /// position rather than by instance once produced a false lead.
    fn window(&self, class: &str, property: &str) -> Option<Vec<i64>> {
        let rows: Vec<HashMap<String, Variant>> = self
            .wmi
            .raw_query(format!("SELECT InstanceName, {property} FROM {class}"))
            .ok()?;

        let indexed = rows
            .iter()
            .map(|row| {
                let Some(Variant::String(name)) = row.get("InstanceName") else {
                    return None;
                };
                let index = name.rsplit('_').next()?.parse().ok()?;
                Some((index, as_i64(row.get(property)?)?))
            })
            .collect::<Option<Vec<(usize, i64)>>>()?;

        in_instance_order(indexed)
    }

    pub fn power(&self) -> Option<Power> {
        let rows: Vec<BatteryStatus> = self.wmi.raw_query("SELECT * FROM BatteryStatus").ok()?;
        let battery = rows.first()?;

        let percent = self.cimv2.as_ref().and_then(|cimv2| {
            let rows: Vec<Win32Battery> = cimv2.raw_query("SELECT * FROM Win32_Battery").ok()?;
            rows.first()?.estimated_charge_remaining
        });

        Some(Power {
            on_mains: battery.power_online,
            charging: battery.charging,
            discharging: battery.discharging,
            volts: f64::from(battery.voltage) / 1000.0,
            percent,
        })
    }

    /// Hands the buttons to software, or back to the firmware. Returns whether it
    /// had to write.
    pub fn set_handover(&self, to_software: bool) -> Result<bool> {
        self.write(&map::HANDOVER, u8::from(to_software))
    }

    /// Reads one instance directly, without enumerating its window. Cheap enough
    /// to call every few seconds on a byte the program is watching.
    pub fn read_byte(&self, byte: &Byte) -> Option<i64> {
        let object = self.wmi.get_object(instance_path(byte)).ok()?;
        as_i64(&object.get_property(byte.property).ok()?)
    }

    /// Writes one byte. Returns whether it had to: a byte that already holds
    /// `value` is left alone, so a caller may repeat this every tick without
    /// hammering the controller.
    pub fn write(&self, byte: &Byte, value: u8) -> Result<bool> {
        let path = instance_path(byte);

        let object = self
            .wmi
            .get_object(&path)
            .with_context(|| format!("no such instance: {path}"))?;

        if let Ok(current) = object.get_property(byte.property) {
            if as_i64(&current) == Some(i64::from(value)) {
                return Ok(false);
            }
        }

        object
            .put_property(byte.property, Variant::UI1(value))
            .context("could not set the property on the local copy")?;
        self.wmi
            .put_instance(&object)
            .context("the instance update was rejected")?;

        // The controller can refuse silently, so the value is read back.
        let after = self.wmi.get_object(&path)?.get_property(byte.property)?;
        if as_i64(&after) != Some(i64::from(value)) {
            bail!("the write did not stick, reads back as {after:?}");
        }

        Ok(true)
    }

    /// Subscribes to the button events. The iterator blocks until one arrives,
    /// so a loop over it costs nothing while idle: no polling, no timer.
    pub fn events(&self) -> Result<impl Iterator<Item = wmi::WMIResult<Event>> + '_> {
        self.wmi.notification::<Event>().map_err(Into::into)
    }
}

/// The WMI object path of one byte. Each byte is its own instance of its
/// window's class, named `ACPI\PNP0C14\0_<index>`. A WMI object path treats the
/// backslash as an escape, so each one in the instance name is doubled.
fn instance_path(byte: &Byte) -> String {
    let name = format!(r"ACPI\PNP0C14\0_{}", byte.index);
    let escaped = name.replace('\\', r"\\");
    format!("{}.InstanceName=\"{escaped}\"", byte.class)
}

/// Lays the values out by instance index, or refuses if the indices are not
/// exactly `0..n`. Everything downstream addresses a window by position, so a
/// row that went missing must make the window unreadable rather than slide every
/// later value down by one — the fault that once made the voltage read as a
/// temperature.
fn in_instance_order(mut indexed: Vec<(usize, i64)>) -> Option<Vec<i64>> {
    indexed.sort_unstable();
    indexed
        .into_iter()
        .enumerate()
        .map(|(position, (index, value))| (position == index).then_some(value))
        .collect()
}

/// One pass over the windows. Everything is optional because a window can be
/// unreadable without that being fatal.
#[derive(Clone, Debug, Default)]
pub struct Ec {
    windows: Vec<(&'static str, Option<Vec<i64>>)>,
}

impl Ec {
    /// Builds a reading from values, for tests and for anything that needs an Ec
    /// without a machine to read it from.
    #[cfg(test)]
    pub const fn from_windows(windows: Vec<(&'static str, Option<Vec<i64>>)>) -> Self {
        Self { windows }
    }

    pub fn window(&self, class: &str) -> Option<&[i64]> {
        self.windows
            .iter()
            .find(|(name, _)| *name == class)
            .and_then(|(_, values)| values.as_deref())
    }

    pub fn windows(&self) -> impl Iterator<Item = (&'static str, Option<&[i64]>)> {
        self.windows
            .iter()
            .map(|(name, values)| (*name, values.as_deref()))
    }

    pub fn byte(&self, byte: &Byte) -> Option<i64> {
        self.window(byte.class)?.get(byte.index).copied()
    }

    pub fn bit(&self, byte: &Byte, mask: i64) -> Option<bool> {
        self.byte(byte).map(|value| value & mask != 0)
    }

    pub fn software_has_buttons(&self) -> Option<bool> {
        self.byte(&map::HANDOVER).map(|value| value == 1)
    }

    /// A big-endian word out of two bytes of a window, the high one optional.
    fn word(&self, high: &Byte, low: &Byte) -> Option<i64> {
        let low = self.byte(low)?;
        Some((self.byte(high).unwrap_or(0) << 8) | low)
    }

    /// The raw word of the mains adapter's input power; see
    /// [`map::ADAPTER_POWER_LOW`].
    pub fn adapter_power_raw(&self) -> Option<i64> {
        self.word(&map::ADAPTER_POWER_HIGH, &map::ADAPTER_POWER_LOW)
    }

    /// The raw word where a second fan's tachometer would be.
    pub fn second_fan_raw(&self) -> Option<i64> {
        self.word(&map::SECOND_FAN_HIGH, &map::SECOND_FAN_LOW)
    }

    /// The tachometer word: how long a turn of the fan takes, in the
    /// controller's units. Zero means no pulses are arriving.
    pub fn fan_period(&self) -> Option<i64> {
        let low = self.byte(&map::FAN_PERIOD)?;
        // The high byte sits in the same window, so it is there whenever the
        // low one is; a shorter window than expected just leaves it at zero.
        let high = self.byte(&map::FAN_PERIOD_HIGH).unwrap_or(0);
        Some((high << 8) | low)
    }

    /// Temperature points paired with the fan value the controller holds for
    /// each.
    pub fn curve(&self, class: &str) -> Vec<(i64, i64)> {
        let Some(window) = self.window(class) else {
            return Vec::new();
        };
        let temperatures = window.get(map::CURVE_TEMPERATURES).unwrap_or_default();
        let values = window.get(map::CURVE_VALUES).unwrap_or_default();
        temperatures
            .iter()
            .copied()
            .zip(values.iter().copied())
            .collect()
    }

    /// The controller's firmware version: 28 bytes of ASCII holding the name,
    /// then the build date and time run together.
    pub fn firmware(&self) -> Option<String> {
        let window = self.window(map::HANDOVER.class)?;
        let text: String = window
            .get(map::FIRMWARE_RANGE)?
            .iter()
            .filter_map(|value| u8::try_from(*value).ok())
            .filter(u8::is_ascii_graphic)
            .map(char::from)
            .collect();

        match text.len() {
            0 => None,
            28 => Some(format!(
                "{} · {} · {}",
                &text[..12],
                &text[12..20],
                &text[20..]
            )),
            _ => Some(text),
        }
    }
}

/// The windows are declared `UInt8` in the MOF but the batteries are wider and
/// the battery current is signed, so the integer kinds are flattened into the
/// widest signed form rather than assumed.
fn as_i64(value: &Variant) -> Option<i64> {
    Some(match value {
        Variant::UI1(n) => i64::from(*n),
        Variant::UI2(n) => i64::from(*n),
        Variant::UI4(n) => i64::from(*n),
        Variant::UI8(n) => i64::try_from(*n).ok()?,
        Variant::I1(n) => i64::from(*n),
        Variant::I2(n) => i64::from(*n),
        Variant::I4(n) => i64::from(*n),
        Variant::I8(n) => *n,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Ec {
        Ec::from_windows(vec![
            (
                "MSI_Software",
                Some(
                    [1, 3, 0, 0, 0, 0]
                        .into_iter()
                        .chain("1796EMS1.1040223201613:46:38".bytes().map(i64::from))
                        .collect(),
                ),
            ),
            ("MSI_AP", Some(vec![0, 20, 137, 0, 0, 0, 44, 0])),
            ("MSI_Device", Some(vec![0x49, 0x4B, 128, 192])),
            (
                "MSI_CPU",
                Some(vec![
                    13, 49, 0, 100, 0, 60, 65, 70, 75, 75, 75, 0, 50, 56, 66, 76, 76, 76, 0,
                ]),
            ),
            (
                "MSI_VGA",
                Some(vec![
                    13, 0, 0, 100, 0, 55, 60, 65, 70, 75, 75, 0, 50, 56, 66, 76, 86, 86,
                ]),
            ),
            (
                "MSI_Master_Battery",
                Some(vec![
                    5, 3924, 10800, 392, 192, 2200, 44, 3561, -2220, 1540, 10604, 3062, 0, 10, 5,
                    12300,
                ]),
            ),
        ])
    }

    #[test]
    fn builds_an_escaped_instance_path() {
        assert_eq!(
            instance_path(&map::HANDOVER),
            r#"MSI_Software.InstanceName="ACPI\\PNP0C14\\0_0""#
        );
        assert_eq!(
            instance_path(&map::ENHANCED_POINTS[1]),
            r#"MSI_CPU.InstanceName="ACPI\\PNP0C14\\0_17""#
        );
    }

    #[test]
    fn reads_named_bytes() {
        let ec = sample();
        assert_eq!(ec.software_has_buttons(), Some(true));
        assert_eq!(ec.byte(&map::CPU_TEMPERATURE), Some(49));
        assert_eq!(ec.byte(&map::GPU_TEMPERATURE), Some(0));
        assert_eq!(ec.fan_period(), Some(137));
    }

    #[test]
    fn the_fan_period_is_a_big_endian_word() {
        let ec = Ec::from_windows(vec![("MSI_AP", Some(vec![0, 20, 0x2C, 0x01]))]);
        assert_eq!(ec.fan_period(), Some(0x012C));
        // A window cut short still gives the low byte.
        let ec = Ec::from_windows(vec![("MSI_AP", Some(vec![0, 20, 137]))]);
        assert_eq!(ec.fan_period(), Some(137));
    }

    #[test]
    fn a_window_with_a_missing_instance_is_unreadable() {
        // Out of order is fine: enumeration order is not guaranteed.
        assert_eq!(
            in_instance_order(vec![(2, 30), (0, 10), (1, 20)]),
            Some(vec![10, 20, 30])
        );
        // A gap is not: the values after it would all sit one place too low.
        assert_eq!(in_instance_order(vec![(0, 10), (2, 30)]), None);
        assert_eq!(in_instance_order(vec![(1, 20), (2, 30)]), None);
        assert_eq!(in_instance_order(vec![(0, 10), (0, 11)]), None);
        assert_eq!(in_instance_order(Vec::new()), Some(Vec::new()));
    }

    #[test]
    fn keeps_the_negative_current() {
        // The bug this guards against: dropping a negative value shifted every
        // later index in the window, so the voltage read as a temperature.
        let ec = sample();
        assert_eq!(ec.byte(&map::battery::CURRENT), Some(-2220));
        assert_eq!(ec.byte(&map::battery::VOLTAGE), Some(10604));
        assert_eq!(ec.byte(&map::battery::TEMPERATURE), Some(3062));
    }

    #[test]
    fn decodes_the_firmware_string() {
        assert_eq!(
            sample().firmware().as_deref(),
            Some("1796EMS1.104 · 02232016 · 13:46:38")
        );
    }

    #[test]
    fn pairs_the_curve() {
        assert_eq!(
            sample().curve("MSI_CPU"),
            vec![(60, 50), (65, 56), (70, 66), (75, 76), (75, 76), (75, 76)]
        );
    }

    #[test]
    fn missing_windows_are_not_fatal() {
        let ec = Ec::default();
        assert_eq!(ec.software_has_buttons(), None);
        assert_eq!(ec.firmware(), None);
        assert_eq!(ec.curve("MSI_CPU"), Vec::new());
    }
}
