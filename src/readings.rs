//! Turning a reading into text. No WMI here, which is what makes it testable.
//!
//! The lines the user sees are in Russian; the console and the log stay in
//! English.

use std::fmt::Write as _;

use crate::ec::{map, Ec, Power};

/// How many lines the tray menu shows. Fixed, because a menu that changes shape
/// depending on what answered is harder to read than one with a gap in it: every
/// line falls back to a sentence of its own rather than disappearing.
pub const LINES: usize = 7;

/// How the lines fall into groups: heat, power, the machine. The tray puts a
/// separator between groups, so it needs no positions of its own.
pub const GROUPS: [usize; 3] = [2, 3, 2];

/// The readings as separate lines, each a phrase a person would say.
pub fn lines(ec: &Ec, power: Option<&Power>) -> [String; LINES] {
    [
        temperatures_line(ec),
        fan_line(ec),
        supply(ec, power).unwrap_or_else(|| no_data("Питание")),
        battery_line(ec, power),
        capacity_line(ec),
        devices_line(ec),
        buttons_line(ec),
    ]
}

fn no_data(label: &str) -> String {
    format!("{label}: нет данных")
}

/// Upper-cases the first letter, for a phrase that was assembled from parts and
/// may open with any of them.
fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// The processor and the discrete card, whichever of them read.
fn temperatures_line(ec: &Ec) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(value) = ec.byte(&map::CPU_TEMPERATURE) {
        parts.push(format!("процессор {value} °C"));
    }
    // The discrete card is powered down at idle, and then its temperature
    // reads zero rather than being absent.
    match ec.byte(&map::GPU_TEMPERATURE) {
        Some(0) => parts.push("видеокарта спит".to_string()),
        Some(value) => parts.push(format!("видеокарта {value} °C")),
        None => {}
    }

    if parts.is_empty() {
        no_data("Температуры")
    } else {
        capitalised(&parts.join(" · "))
    }
}

/// The fan in revolutions per minute, with Cooler Boost named when the speed
/// gives it away.
///
/// Three earlier versions of this line were wrong, each on evidence that looked
/// sufficient. One labelled the number with the `0x33` bit as "on the curve /
/// flat out". The next showed EC `0x71` as a duty with "Cooler Boost" at 86. The
/// third showed the tachometer raw and called it a speed in unknown units — it
/// is a period, so the line read highest when the fan was slowest. See
/// [`map::FAN_PERIOD`].
fn fan_line(ec: &Ec) -> String {
    match Fan::read(ec) {
        Fan::Turning {
            rpm,
            percent,
            boost,
        } => {
            let mut line = format!("Вентилятор {rpm} об/мин");
            if let Some(percent) = percent {
                let _ = write!(line, " · {percent} %");
            }
            if boost {
                line.push_str(" · Cooler Boost");
            }
            line
        }
        Fan::Stopped => "Вентилятор остановлен".to_string(),
        Fan::Unknown => no_data("Вентилятор"),
    }
}

/// What the fan is doing, as far as the controller says. One decision, shared by
/// the menu, the tooltip and the status screen, so they cannot disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fan {
    Turning {
        /// `480000 / period`, rounded to the nearest ten: `isw`, which uses a
        /// slightly different constant, puts its accuracy at fifty either way.
        rpm: i64,
        /// The curve's output for the present temperature, [`map::CURVE_OUTPUT`],
        /// when it read. Under Cooler Boost the fan runs faster than this says.
        percent: Option<i64>,
        /// Faster than the curve ever asks for. The controller has no readable
        /// boost flag — its register, `0x98`, is outside every window — so this
        /// is read off the speed, and lags the button by the few seconds the
        /// rotor takes to get there.
        boost: bool,
    },
    /// No pulses and the running bit clear: the controller stops the fan
    /// outright below the curve's first point.
    Stopped,
    /// Nothing that can be shown: the tachometer did not read, or read zero
    /// with the running bit still set — a fan caught between the two states.
    Unknown,
}

impl Fan {
    pub fn read(ec: &Ec) -> Self {
        // A missing tachometer and a zero are kept apart: only a zero may be
        // called stopped.
        match ec.fan_period() {
            Some(0) => match ec.bit(&map::FAN_AUTOMATIC, map::FAN_RUNNING_BIT) {
                Some(false) => Self::Stopped,
                _ => Self::Unknown,
            },
            Some(period) if period > 0 => Self::Turning {
                rpm: (map::FAN_RPM_NUMERATOR + period * 5) / (period * 10) * 10,
                percent: ec.byte(&map::CURVE_OUTPUT),
                boost: period <= map::FAN_BOOST_PERIOD,
            },
            _ => Self::Unknown,
        }
    }
}

/// A device name and the form of "выключен" that goes with it.
struct Listed {
    name: &'static str,
    gender: map::Gender,
    on: bool,
}

/// Only the parts the machine actually has, said briefly: all on in one phrase,
/// otherwise only what is off. Worth showing because these bits are the only
/// indication the machine gives that the camera or the touchpad has been
/// switched off underneath Windows.
fn devices_line(ec: &Ec) -> String {
    let mut listed: Vec<Listed> = Vec::new();

    if let (Some(state), Some(present)) =
        (ec.byte(&map::DEVICE_STATE), ec.byte(&map::DEVICE_PRESENT))
    {
        listed.extend(
            map::DEVICES
                .iter()
                .filter(|(mask, _, _)| present & mask != 0)
                .map(|(mask, name, gender)| Listed {
                    name,
                    gender: *gender,
                    on: state & mask != 0,
                }),
        );
    }

    // The touchpad sits in a byte of its own, with no presence bit beside it, so
    // it is read separately rather than through the mask table.
    if let Some(on) = ec.bit(&map::TOUCHPAD, map::TOUCHPAD_ON) {
        listed.push(Listed {
            name: "тачпад",
            gender: map::Gender::Masculine,
            on,
        });
    }

    describe_devices(&listed)
}

fn describe_devices(listed: &[Listed]) -> String {
    let off: Vec<&Listed> = listed.iter().filter(|device| !device.on).collect();

    match (listed, off.as_slice()) {
        ([], _) => no_data("Устройства"),
        ([only], []) => capitalised(&format!("{} вкл", only.name)),
        (_, []) => {
            let names: Vec<&str> = listed.iter().map(|device| device.name).collect();
            capitalised(&format!("{} включены", names.join(", ")))
        }
        (_, [one]) => match one.gender {
            map::Gender::Masculine => format!("Выключен {}", one.name),
            map::Gender::Feminine => format!("Выключена {}", one.name),
        },
        (_, many) => {
            let names: Vec<&str> = many.iter().map(|device| device.name).collect();
            format!("Выключены: {}", names.join(", "))
        }
    }
}

/// Whether the camera is powered, straight from the byte: the Fn key flips it in
/// the firmware too, so the menu's tick follows this and not the last click.
pub fn camera(ec: &Ec) -> Option<bool> {
    ec.bit(&map::DEVICE_STATE, map::CAMERA_BIT)
}

fn buttons_line(ec: &Ec) -> String {
    match ec.software_has_buttons() {
        Some(true) => "Кнопки обрабатывает программа".to_string(),
        Some(false) => "Кнопки у прошивки — события не приходят".to_string(),
        None => no_data("Кнопки"),
    }
}

/// What the battery is doing and how it is: the flow in or out, the voltage and
/// the temperature, each only if known. Straight from the controller, where the
/// kernel's own field names say what these are — the voltage in millivolts and
/// the temperature in tenths of a kelvin — with the Windows voltage as a
/// fallback. The current carries the sign that says which way the charge is
/// going.
fn battery_line(ec: &Ec, power: Option<&Power>) -> String {
    use map::battery as bat;

    let voltage = ec.byte(&bat::VOLTAGE);
    let mut parts: Vec<String> = Vec::new();

    if let (Some(current), Some(mv)) = (ec.byte(&bat::CURRENT).filter(|c| *c != 0), voltage) {
        let verb = if current < 0 {
            "отдаёт"
        } else {
            "получает"
        };
        parts.push(format!("{verb} {:.1} Вт", milliwatts(current, mv) / 1000.0));
    }
    match voltage {
        Some(mv) => parts.push(format!("{:.2} В", millivolts(mv))),
        None => parts.extend(power.map(|power| format!("{:.2} В", power.volts))),
    }
    if let Some(raw) = ec.byte(&bat::TEMPERATURE) {
        parts.push(format!("{:.0} °C", kelvin_tenths(raw)));
    }

    if parts.is_empty() {
        no_data("Батарея")
    } else {
        format!("Батарея {}", parts.join(" · "))
    }
}

/// What the pack holds when full, against what it held when new.
fn capacity_line(ec: &Ec) -> String {
    use map::battery as bat;

    let Some(full) = ec.byte(&bat::FULL).filter(|full| *full > 0) else {
        return no_data("Ёмкость");
    };
    // A pack can report slightly more than its design figure; that is not
    // negative wear.
    match ec.byte(&bat::DESIGN).filter(|design| *design > 0) {
        Some(design) => {
            let worn = (100 - full * 100 / design).max(0);
            format!("Ёмкость {full} из {design} мА·ч · износ {worn} %")
        }
        None => format!("Ёмкость {full} мА·ч"),
    }
}

/// The source, the charge and the time left, as one phrase; `None` when nothing
/// is known. The menu and the tooltip share it, so they cannot disagree.
///
/// The source is Windows first, the controller's own bit when Windows has no
/// answer. The percentage comes from the controller, which Windows agrees with
/// to within a point.
fn supply(ec: &Ec, power: Option<&Power>) -> Option<String> {
    use map::battery as bat;

    let on_mains = power
        .map(|power| power.on_mains)
        .or_else(|| ec.bit(&map::POWER_STATE, map::ON_MAINS_BIT));
    let percent = ec
        .byte(&bat::PERCENT)
        .or_else(|| power.and_then(|p| p.percent).map(i64::from));
    let charging = ec
        .bit(&bat::FLAGS, bat::CHARGING)
        .or_else(|| power.map(|power| power.charging))
        .unwrap_or(false);

    let mut parts: Vec<String> = Vec::new();
    match on_mains {
        Some(true) => parts.push(adapter_watts(ec, on_mains).map_or_else(
            || "От сети".to_string(),
            |watts| format!("От сети {watts} Вт"),
        )),
        Some(false) => parts.push("От батареи".to_string()),
        None => {}
    }
    if let Some(percent) = percent {
        // Lower case after the source, a capital when it opens the line.
        let word = if parts.is_empty() {
            "Заряд"
        } else {
            "заряд"
        };
        parts.push(if charging {
            format!("{word} {percent} %, заряжается")
        } else {
            format!("{word} {percent} %")
        });
    }
    if let Some(lasts) = lasts(ec) {
        parts.push(lasts);
    }

    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The adapter's input power in watts, whole, from the raw word: the vendor's
/// `N / 331 * 10 * 19.5` is N × 195 / 331. Only on mains — on battery the word
/// reads about 2, which is noise — and not when it reads zero.
fn adapter_watts(ec: &Ec, on_mains: Option<bool>) -> Option<i64> {
    if on_mains != Some(true) {
        return None;
    }
    watts_from_word(ec.adapter_power_raw()?)
}

fn watts_from_word(raw: i64) -> Option<i64> {
    (raw > 0).then(|| (raw * 195 + 165) / 331)
}

/// How long the battery will last at the present draw, in words.
///
/// Only while discharging: the remaining capacity over the current is an honest
/// figure. The time to full is not this simple — the charger tapers the current
/// towards the end — so none is given.
fn lasts(ec: &Ec) -> Option<String> {
    use map::battery as bat;

    let current = ec.byte(&bat::CURRENT).filter(|current| *current < 0)?;
    let left = ec.byte(&bat::LEFT).filter(|left| *left > 0)?;
    let minutes = left * 60 / -current;
    Some(format!(
        "хватит на {} ч {:02} мин",
        minutes / 60,
        minutes % 60
    ))
}

/// The machine in a few short lines of Russian, for a person: the tooltip over
/// the icon and the toast a free button shows. What did not read is left out
/// rather than filled in — there is no fixed shape to keep here, unlike the menu.
///
/// Kept short on purpose: Windows cuts a tooltip at 127 characters.
pub fn brief(ec: &Ec, power: Option<&Power>) -> String {
    let mut lines: Vec<String> = Vec::new();

    let mut heat: Vec<String> = Vec::new();
    if let Some(value) = ec.byte(&map::CPU_TEMPERATURE) {
        heat.push(format!("CPU {value} °C"));
    }
    match ec.byte(&map::GPU_TEMPERATURE) {
        Some(0) => heat.push("GPU спит".to_string()),
        Some(value) => heat.push(format!("GPU {value} °C")),
        None => {}
    }
    if !heat.is_empty() {
        lines.push(heat.join(" · "));
    }

    // Without the curve's percentage: the tooltip has 127 characters to share.
    match Fan::read(ec) {
        Fan::Turning {
            rpm, boost: true, ..
        } => {
            lines.push(format!("Вентилятор {rpm} об/мин · Cooler Boost"));
        }
        Fan::Turning {
            rpm, boost: false, ..
        } => lines.push(format!("Вентилятор {rpm} об/мин")),
        Fan::Stopped => lines.push("Вентилятор остановлен".to_string()),
        Fan::Unknown => {}
    }

    lines.extend(supply(ec, power));

    if lines.is_empty() {
        "Нет показаний".to_string()
    } else {
        lines.join("\n")
    }
}

/// The size of the flow in or out of the pack, without its sign.
fn milliwatts(current_ma: i64, millivolts: i64) -> f64 {
    let product = current_ma
        .unsigned_abs()
        .saturating_mul(millivolts.unsigned_abs())
        / 1000;
    f64::from(u32::try_from(product).unwrap_or(u32::MAX))
}

/// EC words are 16-bit, so the conversions go through `f64` without a narrowing
/// cast: a reading wider than expected should look wrong, not silently wrap.
fn millivolts(value: i64) -> f64 {
    f64::from(i32::try_from(value).unwrap_or(i32::MAX)) / 1000.0
}

fn kelvin_tenths(value: i64) -> f64 {
    f64::from(i32::try_from(value).unwrap_or(i32::MAX)) / 10.0 - 273.15
}

/// The machine in one line of English, for the log and the status screen.
pub fn summary(ec: &Ec, power: Option<&Power>) -> String {
    let mut facts = Vec::new();

    if let Some(value) = ec.byte(&map::CPU_TEMPERATURE) {
        facts.push(format!("CPU ~{value}C"));
    }

    facts.push(match Fan::read(ec) {
        Fan::Turning {
            rpm, boost: true, ..
        } => format!("fan {rpm}rpm boost"),
        Fan::Turning {
            rpm, boost: false, ..
        } => format!("fan {rpm}rpm"),
        Fan::Stopped => "fan stopped".to_string(),
        Fan::Unknown => "fan —".to_string(),
    });

    if let Some(power) = power {
        facts.push(
            if power.on_mains {
                "on mains"
            } else {
                "on battery"
            }
            .to_string(),
        );
        if power.charging {
            facts.push("charging".to_string());
        } else if power.discharging {
            facts.push("discharging".to_string());
        }
        facts.push(format!("{:.2}V", power.volts));
        if let Some(percent) = power.percent {
            facts.push(format!("{percent}%"));
        }
    }

    if facts.is_empty() {
        "no readings".to_string()
    } else {
        facts.join("  ")
    }
}

/// The mains adapter's input power for the status screen: the raw word and the
/// watts it works out to, or why there are none.
pub fn adapter_report(ec: &Ec, power: Option<&Power>) -> String {
    let Some(raw) = ec.adapter_power_raw() else {
        return "—".to_string();
    };
    let on_mains = power
        .map(|power| power.on_mains)
        .or_else(|| ec.bit(&map::POWER_STATE, map::ON_MAINS_BIT));
    match (on_mains, watts_from_word(raw)) {
        (Some(true), Some(watts)) => format!("raw {raw}, {watts} W"),
        (Some(true), None) => format!("raw {raw}, 0 W"),
        (Some(false), _) => format!("raw {raw}, on battery: not meaningful"),
        (None, _) => format!("raw {raw}"),
    }
}

/// The word where a second fan's tachometer would be, for the status screen.
pub fn second_fan_report(ec: &Ec) -> String {
    match ec.second_fan_raw() {
        None => "—".to_string(),
        Some(0) => "raw 0, no second fan".to_string(),
        Some(raw) => format!("raw {raw}"),
    }
}

/// Every byte raw, for correlating a press with whatever the controller changed
/// at that moment. This dump is what identifying the remaining buttons and bytes
/// will be done from.
pub fn dump(ec: &Ec) -> String {
    let mut out = String::new();

    for (class, values) in ec.windows() {
        if !out.is_empty() {
            out.push_str("  ");
        }
        match values {
            Some(values) => {
                let _ = write!(out, "{class}=[");
                for (position, value) in values.iter().enumerate() {
                    let separator = if position == 0 { "" } else { " " };
                    let _ = write!(out, "{separator}{value:02X}");
                }
                out.push(']');
            }
            None => {
                let _ = write!(out, "{class}=<unreadable>");
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ec() -> Ec {
        Ec::from_windows(vec![
            ("MSI_Software", Some(vec![1])),
            ("MSI_AP", Some(vec![0, 20, 137])),
            // Bluetooth, camera and WLAN present, the camera switched off.
            ("MSI_Device", Some(vec![0x49, 0x4B, 0x80])),
            // [0] bit 1 set: Turbo. [1] bit 0 clear: not ECO.
            ("MSI_System", Some(vec![0b010, 0b10])),
            // Running bit set, temperature 52, curve output 50, then the curve.
            (
                "MSI_CPU",
                Some(vec![
                    13, 52, 50, 100, 0, 60, 65, 70, 75, 75, 75, 0, 50, 56, 66, 76, 76, 76,
                ]),
            ),
            // Card asleep: temperature and fan both zero.
            ("MSI_VGA", Some(vec![13, 0, 0, 100])),
            (
                "MSI_Master_Battery",
                Some(vec![
                    5, 3924, 0, 0, 0, 0, 58, 3532, -1952, 2040, 11420, 3092,
                ]),
            ),
        ])
    }

    fn on_battery() -> Power {
        Power {
            on_mains: false,
            charging: false,
            discharging: true,
            volts: 11.42,
            percent: Some(58),
        }
    }

    #[test]
    fn the_menu_has_a_fixed_shape() {
        assert_eq!(GROUPS.iter().sum::<usize>(), LINES);
        assert_eq!(lines(&ec(), Some(&on_battery())).len(), LINES);
    }

    #[test]
    fn reads_like_a_person_would_say_it() {
        assert_eq!(
            lines(&ec(), Some(&on_battery())),
            [
                "Процессор 52 °C · видеокарта спит",
                "Вентилятор 3500 об/мин · 50 %",
                "От батареи · заряд 58 % · хватит на 1 ч 02 мин",
                "Батарея отдаёт 22.3 Вт · 11.42 В · 36 °C",
                "Ёмкость 3532 из 3924 мА·ч · износ 10 %",
                "Выключена камера",
                "Кнопки обрабатывает программа",
            ]
        );
    }

    #[test]
    fn an_empty_reading_gives_seven_fallbacks() {
        assert_eq!(
            lines(&Ec::default(), None),
            [
                "Температуры: нет данных",
                "Вентилятор: нет данных",
                "Питание: нет данных",
                "Батарея: нет данных",
                "Ёмкость: нет данных",
                "Устройства: нет данных",
                "Кнопки: нет данных",
            ]
        );
    }

    #[test]
    fn temperatures_tell_a_sleeping_card_from_an_awake_one() {
        let temps = |cpu: Option<i64>, gpu: Option<i64>| {
            let mut windows = Vec::new();
            if let Some(cpu) = cpu {
                windows.push(("MSI_CPU", Some(vec![0, cpu])));
            }
            if let Some(gpu) = gpu {
                windows.push(("MSI_VGA", Some(vec![0, gpu])));
            }
            temperatures_line(&Ec::from_windows(windows))
        };
        assert_eq!(
            temps(Some(52), Some(0)),
            "Процессор 52 °C · видеокарта спит"
        );
        assert_eq!(
            temps(Some(52), Some(61)),
            "Процессор 52 °C · видеокарта 61 °C"
        );
        // Missing parts are left out, and the line still opens with a capital.
        assert_eq!(temps(Some(52), None), "Процессор 52 °C");
        assert_eq!(temps(None, Some(61)), "Видеокарта 61 °C");
        assert_eq!(temps(None, None), "Температуры: нет данных");
    }

    #[test]
    fn the_supply_line_follows_brief() {
        let battery =
            |values: Vec<i64>| Ec::from_windows(vec![("MSI_Master_Battery", Some(values))]);

        // Charging, from the controller alone.
        let ec = battery(vec![3, 3924, 0, 0, 0, 0, 80, 3656, 1888, 2917, 12105, 3062]);
        assert_eq!(supply(&ec, None).as_deref(), Some("Заряд 80 %, заряжается"));
        let mains = Power {
            on_mains: true,
            charging: false,
            discharging: false,
            volts: 12.1,
            percent: None,
        };
        assert_eq!(
            supply(&ec, Some(&mains)).as_deref(),
            Some("От сети · заряд 80 %, заряжается")
        );

        // Full and idle.
        let ec = battery(vec![9, 3924, 0, 0, 0, 0, 97, 3600, 0, 3600, 12250, 3062]);
        assert_eq!(
            supply(&ec, Some(&mains)).as_deref(),
            Some("От сети · заряд 97 %")
        );

        // On battery, with the time left.
        assert_eq!(
            supply(&self::ec(), Some(&on_battery())).as_deref(),
            Some("От батареи · заряд 58 % · хватит на 1 ч 02 мин")
        );
        assert_eq!(supply(&Ec::default(), None), None);
    }

    #[test]
    fn the_adapter_power_shows_on_mains_only() {
        let mains = Power {
            on_mains: true,
            charging: true,
            discharging: false,
            volts: 12.1,
            percent: None,
        };
        let ec = |raw: i64| {
            Ec::from_windows(vec![
                (
                    "MSI_AP",
                    Some(vec![0, 20, 137, 0, 0, 0, raw & 0xFF, raw >> 8]),
                ),
                (
                    "MSI_Master_Battery",
                    Some(vec![3, 3924, 0, 0, 0, 0, 68, 3656, 1888, 2917, 12105, 3062]),
                ),
            ])
        };
        // 89 measured as 52 W with the battery taking 22.8 W.
        assert_eq!(
            supply(&ec(89), Some(&mains)).as_deref(),
            Some("От сети 52 Вт · заряд 68 %, заряжается")
        );
        // The word is big-endian: 0x0159 = 345, 203 W.
        assert_eq!(
            supply(&ec(0x0159), Some(&mains)).as_deref(),
            Some("От сети 203 Вт · заряд 68 %, заряжается")
        );
        // Zero is not shown as a power.
        assert_eq!(
            supply(&ec(0), Some(&mains)).as_deref(),
            Some("От сети · заряд 68 %, заряжается")
        );
        // On battery the word is noise.
        assert_eq!(
            supply(&ec(2), Some(&on_battery())).as_deref(),
            Some("От батареи · заряд 68 %, заряжается")
        );
        // Not readable: nothing added.
        assert_eq!(
            supply(&Ec::default(), Some(&mains)).as_deref(),
            Some("От сети")
        );
    }

    #[test]
    fn the_tooltip_stays_short_in_the_worst_case() {
        let ec = Ec::from_windows(vec![
            ("MSI_AP", Some(vec![0, 20, 75, 0, 0, 0, 0xFF, 0x03])),
            ("MSI_Power", Some(vec![0x03])),
            ("MSI_CPU", Some(vec![0x0D, 100])),
            ("MSI_VGA", Some(vec![0x0D, 100])),
            (
                "MSI_Master_Battery",
                Some(vec![
                    3, 3924, 0, 0, 0, 0, 100, 3656, 1888, 2917, 12105, 3062,
                ]),
            ),
        ]);
        let text = brief(&ec, None);
        assert!(text.contains("От сети 603 Вт"));
        assert!("msi-hotkeys\n".chars().count() + text.chars().count() <= 127);
    }

    #[test]
    fn the_status_reports_say_what_the_words_are() {
        let ap = |values: Vec<i64>| Ec::from_windows(vec![("MSI_AP", Some(values))]);
        let mains = Power {
            on_mains: true,
            charging: true,
            discharging: false,
            volts: 12.1,
            percent: None,
        };
        let ec = ap(vec![0, 20, 137, 0, 0, 0, 89, 0]);
        assert_eq!(adapter_report(&ec, Some(&mains)), "raw 89, 52 W");
        assert_eq!(
            adapter_report(&ec, Some(&on_battery())),
            "raw 89, on battery: not meaningful"
        );
        assert_eq!(adapter_report(&ec, None), "raw 89");
        assert_eq!(adapter_report(&Ec::default(), None), "—");
        assert_eq!(second_fan_report(&ec), "raw 0, no second fan");
        assert_eq!(
            second_fan_report(&ap(vec![0, 20, 137, 0, 0x2C, 0x01])),
            "raw 300"
        );
        assert_eq!(second_fan_report(&Ec::default()), "—");
    }

    #[test]
    fn the_camera_follows_the_byte() {
        let device = |state: i64| Ec::from_windows(vec![("MSI_Device", Some(vec![state]))]);
        assert_eq!(camera(&device(0x4B)), Some(true));
        assert_eq!(camera(&device(0x49)), Some(false));
        assert_eq!(camera(&Ec::default()), None);
    }

    #[test]
    fn the_power_source_falls_back_to_the_controller() {
        let ec = Ec::from_windows(vec![("MSI_Power", Some(vec![0x03, 0x20, 0x0E]))]);
        assert_eq!(supply(&ec, None).as_deref(), Some("От сети"));
        let ec = Ec::from_windows(vec![("MSI_Power", Some(vec![0x02, 0x20, 0x0E]))]);
        assert_eq!(supply(&ec, None).as_deref(), Some("От батареи"));
        // Windows, when it answers, is the one believed.
        assert_eq!(
            supply(&ec, Some(&on_battery())).as_deref(),
            Some("От батареи · заряд 58 %")
        );
    }

    #[test]
    fn the_battery_line_says_which_way_the_charge_flows() {
        let battery = |current: i64| {
            Ec::from_windows(vec![(
                "MSI_Master_Battery",
                Some(vec![
                    3, 3924, 0, 0, 0, 0, 80, 3656, current, 2917, 12105, 3062,
                ]),
            )])
        };
        assert_eq!(
            battery_line(&battery(1888), None),
            "Батарея получает 22.9 Вт · 12.11 В · 33 °C"
        );
        assert_eq!(
            battery_line(&battery(-1888), None),
            "Батарея отдаёт 22.9 Вт · 12.11 В · 33 °C"
        );
        // No current: nothing flows, and nothing is said about it.
        assert_eq!(battery_line(&battery(0), None), "Батарея 12.11 В · 33 °C");
    }

    #[test]
    fn the_battery_voltage_falls_back_to_windows() {
        assert_eq!(
            battery_line(&Ec::default(), Some(&on_battery())),
            "Батарея 11.42 В"
        );
        // A current without a voltage has no power to report.
        let ec = Ec::from_windows(vec![(
            "MSI_Master_Battery",
            Some(vec![5, 3924, 0, 0, 0, 0, 58, 3532, -1952, 2040]),
        )]);
        assert_eq!(battery_line(&ec, None), "Батарея: нет данных");
    }

    #[test]
    fn capacity_is_measured_against_the_design() {
        let battery =
            |values: Vec<i64>| Ec::from_windows(vec![("MSI_Master_Battery", Some(values))]);
        // Design missing or zero: only the figure itself.
        let ec = battery(vec![9, 0, 0, 0, 0, 0, 100, 3600]);
        assert_eq!(capacity_line(&ec), "Ёмкость 3600 мА·ч");
        let ec = battery(vec![9, 3924, 0, 0, 0, 0, 100, 3600]);
        assert_eq!(capacity_line(&ec), "Ёмкость 3600 из 3924 мА·ч · износ 9 %");
        // A pack reporting more than its design capacity has not un-worn.
        let ec = battery(vec![9, 3500, 0, 0, 0, 0, 100, 3600]);
        assert_eq!(capacity_line(&ec), "Ёмкость 3600 из 3500 мА·ч · износ 0 %");
        // Full capacity missing.
        let ec = battery(vec![9, 3924]);
        assert_eq!(capacity_line(&ec), "Ёмкость: нет данных");
    }

    #[test]
    fn devices_are_named_by_what_is_off() {
        let devices = |state: i64, touchpad: i64| {
            devices_line(&Ec::from_windows(vec![(
                "MSI_Device",
                Some(vec![state, 0x4B, touchpad]),
            )]))
        };
        // Bluetooth, camera and WLAN are present; the touchpad has no presence bit.
        assert_eq!(
            devices(0x4B, 0x80),
            "Bluetooth, камера, WLAN, тачпад включены"
        );
        assert_eq!(devices(0x49, 0x80), "Выключена камера");
        assert_eq!(devices(0x4A, 0x80), "Выключен Bluetooth");
        assert_eq!(devices(0x43, 0x80), "Выключен WLAN");
        assert_eq!(devices(0x4B, 0x00), "Выключен тачпад");
        assert_eq!(devices(0x49, 0x00), "Выключены: камера, тачпад");
    }

    #[test]
    fn a_device_without_a_presence_byte_is_still_reported() {
        // The devices bytes missing must not hide the touchpad.
        let ec = Ec::from_windows(vec![("MSI_Device", Some(vec![]))]);
        assert_eq!(devices_line(&ec), "Устройства: нет данных");
        let ec = Ec::from_windows(vec![("MSI_Device", Some(vec![0x49, 0x4B, 0x80]))]);
        assert!(devices_line(&ec).starts_with("Выключена"));

        // Only the touchpad readable: the state and presence bytes are zero.
        let touchpad = |byte: i64| {
            devices_line(&Ec::from_windows(vec![(
                "MSI_Device",
                Some(vec![0, 0, byte]),
            )]))
        };
        assert_eq!(touchpad(0x80), "Тачпад вкл");
        assert_eq!(touchpad(0x00), "Выключен тачпад");
    }

    #[test]
    fn the_buttons_line_has_three_states() {
        let buttons =
            |value: i64| buttons_line(&Ec::from_windows(vec![("MSI_Software", Some(vec![value]))]));
        assert_eq!(buttons(1), "Кнопки обрабатывает программа");
        assert_eq!(buttons(0), "Кнопки у прошивки — события не приходят");
        assert_eq!(buttons_line(&Ec::default()), "Кнопки: нет данных");
    }

    fn fan(period: i64, state: i64) -> Ec {
        Ec::from_windows(vec![
            ("MSI_AP", Some(vec![0, 20, period, 0])),
            ("MSI_CPU", Some(vec![state, 45, 86, 100])),
        ])
    }

    #[test]
    fn the_fan_is_reported_in_rpm() {
        // The steps recorded under load on 2026-12-20: the curve's 50, 76 and
        // 86 %. A smaller period is a faster fan.
        assert_eq!(fan_line(&fan(137, 0x0D)), "Вентилятор 3500 об/мин · 86 %");
        assert_eq!(fan_line(&fan(105, 0x0D)), "Вентилятор 4570 об/мин · 86 %");
        assert_eq!(fan_line(&fan(93, 0x0D)), "Вентилятор 5160 об/мин · 86 %");
        // Starting from rest the rotor is still slow, and that is a reading,
        // not a glitch.
        assert_eq!(fan_line(&fan(202, 0x0D)), "Вентилятор 2380 об/мин · 86 %");
        // Without the curve output the percentage is left out.
        let ec = Ec::from_windows(vec![
            ("MSI_AP", Some(vec![0, 20, 137, 0])),
            ("MSI_CPU", Some(vec![0x0D, 45])),
        ]);
        assert_eq!(fan_line(&ec), "Вентилятор 3500 об/мин");
    }

    #[test]
    fn cooler_boost_is_read_off_the_speed() {
        // Faster than the curve's top step, whatever the curve output says.
        assert_eq!(
            fan_line(&fan(75, 0x0D)),
            "Вентилятор 6400 об/мин · 86 % · Cooler Boost"
        );
        assert_eq!(summary(&fan(75, 0x0D), None), "CPU ~45C  fan 6400rpm boost");
        assert_eq!(
            fan_line(&fan(77, 0x0D)),
            "Вентилятор 6230 об/мин · 86 % · Cooler Boost"
        );
        // Neither the top of the factory curve nor a curve written to 100 %
        // reaches it.
        assert_eq!(fan_line(&fan(93, 0x0D)), "Вентилятор 5160 об/мин · 86 %");
        assert_eq!(fan_line(&fan(80, 0x0D)), "Вентилятор 6000 об/мин · 86 %");
    }

    #[test]
    fn a_stopped_fan_is_told_from_a_missing_reading() {
        // No pulses with the running bit still set: between states, no reading.
        assert_eq!(fan_line(&fan(0, 0x0D)), "Вентилятор: нет данных");

        // With the running bit clear it is a stopped fan, and says so.
        assert_eq!(fan_line(&fan(0, 0x05)), "Вентилятор остановлен");
        assert_eq!(summary(&fan(0, 0x05), None), "CPU ~45C  fan stopped");

        // A tachometer that never read is not a stopped fan, whatever the
        // running bit says.
        let ec = Ec::from_windows(vec![("MSI_AP", None), ("MSI_CPU", Some(vec![0x05, 45]))]);
        assert_eq!(fan_line(&ec), "Вентилятор: нет данных");
        assert_eq!(summary(&ec, None), "CPU ~45C  fan —");
    }

    #[test]
    fn the_brief_reads_like_a_sentence_not_a_log() {
        assert_eq!(
            brief(&ec(), Some(&on_battery())),
            "CPU 52 °C · GPU спит\n\
             Вентилятор 3500 об/мин\n\
             От батареи · заряд 58 % · хватит на 1 ч 02 мин"
        );

        // On the mains and charging, with the card awake and boost running.
        let ec = Ec::from_windows(vec![
            ("MSI_AP", Some(vec![0, 20, 75, 0, 0, 0, 89, 0])),
            ("MSI_Power", Some(vec![0x03])),
            ("MSI_CPU", Some(vec![0x0D, 71])),
            ("MSI_VGA", Some(vec![0x0D, 64])),
            (
                "MSI_Master_Battery",
                Some(vec![3, 3924, 0, 0, 0, 0, 80, 3656, 1888, 2917, 12105, 3062]),
            ),
        ]);
        let text = brief(&ec, None);
        assert_eq!(
            text,
            "CPU 71 °C · GPU 64 °C\n\
             Вентилятор 6400 об/мин · Cooler Boost\n\
             От сети 52 Вт · заряд 80 %, заряжается"
        );
        // Windows cuts a tooltip at 127 characters, name included.
        assert!("msi-hotkeys\n".chars().count() + text.chars().count() <= 127);

        // Nothing read: one honest line. A percentage alone opens its line
        // with a capital.
        assert_eq!(brief(&Ec::default(), None), "Нет показаний");
        let ec = Ec::from_windows(vec![(
            "MSI_Master_Battery",
            Some(vec![9, 0, 0, 0, 0, 0, 97]),
        )]);
        assert_eq!(brief(&ec, None), "Заряд 97 %");
    }

    #[test]
    fn summarises_in_one_line() {
        assert_eq!(
            summary(&ec(), Some(&on_battery())),
            "CPU ~52C  fan 3500rpm  on battery  discharging  11.42V  58%"
        );
        assert_eq!(summary(&Ec::default(), None), "fan —");
    }

    #[test]
    fn dumps_unreadable_windows_as_such() {
        let ec = Ec::from_windows(vec![("MSI_CPU", Some(vec![1, 255])), ("MSI_VGA", None)]);
        assert_eq!(dump(&ec), "MSI_CPU=[01 FF]  MSI_VGA=<unreadable>");
    }
}
