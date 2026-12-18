//! Six hexadecimal digits: switches, caps combo, autostart, modifiers, key byte.
//! Zero means absent in each slot. The two switches use 1 for off and 2 for on.

use super::{AutostartMethod, CapsCombo, Hotkey, Transfer};

const CAPS: [CapsCombo; 5] = [
    CapsCombo::Off,
    CapsCombo::Shift,
    CapsCombo::Ctrl,
    CapsCombo::Alt,
    CapsCombo::Win,
];
const START: [AutostartMethod; 4] = [
    AutostartMethod::None,
    AutostartMethod::RegistryRun,
    AutostartMethod::StartupFolder,
    AutostartMethod::ScheduledTask,
];

fn switch(value: Option<bool>) -> u8 {
    value.map_or(0, |v| 1 + u8::from(v))
}

fn read_switch(n: u32) -> Result<Option<bool>, &'static str> {
    match n {
        0 => Ok(None),
        1 => Ok(Some(false)),
        2 => Ok(Some(true)),
        _ => Err("Invalid switch value in compact code."),
    }
}

fn index<T: PartialEq>(choices: &[T], value: Option<T>) -> Result<usize, &'static str> {
    match value {
        None => Ok(0),
        Some(value) => choices
            .iter()
            .position(|v| *v == value)
            .map(|i| i + 1)
            .ok_or("This setting has no compact representation."),
    }
}

fn choice<T: Copy>(choices: &[T], digit: u32) -> Option<Option<T>> {
    match digit.checked_sub(1) {
        None => Some(None),
        Some(i) => choices.get(i as usize).copied().map(Some),
    }
}

pub(super) fn encode(data: &Transfer) -> Result<String, &'static str> {
    data.validate()?;
    let switches = switch(data.enabled) | switch(data.start_minimized) << 2;
    let caps = index(&CAPS, data.caps_combo)?;
    let start = index(&START, data.autostart)?;
    let (mods, vk) = data.hotkey.map_or((0, 0), |h| {
        let bits =
            u8::from(h.ctrl) | u8::from(h.alt) << 1 | u8::from(h.shift) << 2 | u8::from(h.win) << 3;
        (bits, h.vk)
    });
    Ok(format!(
        "rasklad:2:{switches:x}{caps:x}{start:x}{mods:x}{vk:02x}"
    ))
}

pub(super) fn decode(payload: &str) -> Result<Transfer, &'static str> {
    if payload.len() != 6 || !payload.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("The compact code needs six hexadecimal digits.");
    }
    let bits = u32::from_str_radix(payload, 16).map_err(|_| "Invalid compact code.")?;
    let switches = bits >> 20;
    let mods = bits >> 8 & 15;
    let vk = bits & 255;
    if vk == 0 && mods != 0 {
        return Err("The compact hotkey has modifiers but no key.");
    }
    let data = Transfer {
        enabled: read_switch(switches & 3)?,
        start_minimized: read_switch(switches >> 2)?,
        caps_combo: choice(&CAPS, bits >> 16 & 15).ok_or("Unknown compact Caps combo.")?,
        autostart: choice(&START, bits >> 12 & 15).ok_or("Unknown compact autostart method.")?,
        hotkey: (vk != 0).then_some(Hotkey {
            vk,
            ctrl: mods & 1 != 0,
            alt: mods & 2 != 0,
            shift: mods & 4 != 0,
            win: mods & 8 != 0,
        }),
    };
    data.validate()?;
    Ok(data)
}
