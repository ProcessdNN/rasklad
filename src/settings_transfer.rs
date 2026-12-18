//! Versioned, portable settings. This module never touches the OS or disk.

mod compact;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::config::{AutostartMethod, CapsCombo, Config};
use crate::hotkey::Hotkey;

const PREFIX: &str = "rasklad:1:";
pub(crate) const MAX_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Transfer {
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "present")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "hotkey")]
    pub hotkey: Option<Hotkey>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "caps_combo"
    )]
    pub caps_combo: Option<CapsCombo>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "autostart",
        serialize_with = "stable_key"
    )]
    pub autostart: Option<AutostartMethod>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "present")]
    pub start_minimized: Option<bool>,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

// Keep the existing hotkey shape and modifier defaults, but reject unknown
// keys in the transfer without changing how older local settings are loaded.
#[derive(Deserialize)]
#[serde(remote = "Hotkey", deny_unknown_fields)]
struct WireHotkey {
    vk: u32,
    #[serde(default)]
    ctrl: bool,
    #[serde(default)]
    alt: bool,
    #[serde(default)]
    shift: bool,
    #[serde(default)]
    win: bool,
}

fn hotkey<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Hotkey>, D::Error> {
    // A derived struct also accepts a sequence; require the serde object shape.
    struct Object;
    impl<'de> serde::de::Visitor<'de> for Object {
        type Value = Hotkey;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a hotkey object")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<Hotkey, M::Error> {
            WireHotkey::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Object).map(Some)
}

fn caps_combo<'de, D: Deserializer<'de>>(d: D) -> Result<Option<CapsCombo>, D::Error> {
    let kind = String::deserialize(d)?;
    CapsCombo::deserialize(serde::de::value::StringDeserializer::<D::Error>::new(kind)).map(Some)
}

fn autostart<'de, D: Deserializer<'de>>(d: D) -> Result<Option<AutostartMethod>, D::Error> {
    let key = String::deserialize(d)?;
    AutostartMethod::from_key(&key)
        .map(Some)
        .ok_or_else(|| serde::de::Error::custom("unknown autostart method"))
}

fn stable_key<S: Serializer>(method: &Option<AutostartMethod>, s: S) -> Result<S::Ok, S::Error> {
    method.map(AutostartMethod::key).serialize(s)
}

/// A Windows change is needed only for a new method or a different launch
/// argument on a configured entry. A preference while Off only affects config.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AutostartUpdate {
    pub previous: AutostartMethod,
    pub method: AutostartMethod,
    pub start_minimized: bool,
}

impl AutostartUpdate {
    pub(crate) fn between(current: &Config, next: &Config) -> Option<Self> {
        (current.autostart != next.autostart
            || (next.autostart != AutostartMethod::None
                && current.start_minimized != next.start_minimized))
            .then_some(Self {
                previous: current.autostart,
                method: next.autostart,
                start_minimized: next.start_minimized,
            })
    }

    pub(crate) fn requires_task_removal_first(self) -> bool {
        self.previous == AutostartMethod::ScheduledTask
            && matches!(
                self.method,
                AutostartMethod::RegistryRun | AutostartMethod::StartupFolder
            )
    }

    pub(crate) fn needs_admin(self) -> bool {
        self.previous.requires_admin() || self.method.requires_admin()
    }
}

impl Transfer {
    pub(crate) fn apply(&self, current: &Config) -> Config {
        let mut next = current.clone();
        next.enabled = self.enabled.unwrap_or(current.enabled);
        next.hotkey = self.hotkey.unwrap_or(current.hotkey);
        next.caps_combo = self.caps_combo.unwrap_or(current.caps_combo);
        next.autostart = self.autostart.unwrap_or(current.autostart);
        next.start_minimized = self.start_minimized.unwrap_or(current.start_minimized);
        next
    }

    pub(crate) fn changes(&self, current: &Config) -> bool {
        self.apply(current) != *current
    }

    fn validate(&self) -> Result<(), &'static str> {
        if *self == Self::default() {
            return Err("Select at least one setting.");
        }
        if let Some(hotkey) = self.hotkey {
            if !(1..=254).contains(&hotkey.vk) || hotkey.validate().is_err() {
                return Err("Invalid hotkey.");
            }
        }
        Ok(())
    }
}

/// Parsing the input never changes the current configuration.
#[derive(Default)]
pub(crate) struct Preview(Option<Result<Transfer, String>>);

impl Preview {
    pub(crate) fn update(&mut self, input: &str, too_large: bool) {
        self.0 = if too_large {
            Some(Err("Settings text exceeds 4096 bytes.".into()))
        } else if input.is_empty() {
            None
        } else {
            Some(decode(input))
        };
    }

    pub(crate) fn data(&self) -> Option<Transfer> {
        self.0.as_ref()?.as_ref().ok().copied()
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.0.as_ref()?.as_ref().err().map(String::as_str)
    }
}

pub(crate) fn decode(input: &str) -> Result<Transfer, String> {
    if input.len() > MAX_BYTES {
        return Err("Settings text exceeds 4096 bytes.".into());
    }
    if input.contains(['\r', '\n']) {
        return Err("Paste a single line of settings.".into());
    }
    let tail = input
        .strip_prefix("rasklad:")
        .ok_or("This is not a Rasklad settings line.")?;
    let (version, payload) = tail
        .split_once(':')
        .ok_or("The settings line is missing its version or payload.")?;
    match version {
        "1" => {
            if !payload.trim_start().starts_with('{') {
                return Err("Expected a JSON settings object.".into());
            }
            let data: Transfer =
                serde_json::from_str(payload).map_err(|e| describe_error(&e, payload))?;
            data.validate()?;
            Ok(data)
        }
        "2" => compact::decode(payload).map_err(String::from),
        _ => Err("Unsupported settings version. This build reads versions 1 and 2.".into()),
    }
}

fn describe_error(error: &serde_json::Error, payload: &str) -> String {
    // Invalid settings are never applied, including the recognized fields.
    // Keep the error single-line and bounded even for arbitrary pasted text.
    fn printable(text: &str, limit: usize) -> String {
        text.chars()
            .take(limit)
            .map(|c| {
                if c.is_ascii_graphic() || c == ' ' {
                    c
                } else {
                    '?'
                }
            })
            .collect()
    }
    let detail = printable(&error.to_string(), 160);
    let mut message = format!("Invalid settings: {detail}.");
    if error.is_data() && !detail.starts_with("duplicate field") {
        if let Ok(serde_json::Value::Object(fields)) = serde_json::from_str(payload) {
            let mut recognized = Vec::new();
            let mut unread = Vec::new();
            for (name, value) in fields {
                let field =
                    serde_json::Value::Object([(name.clone(), value)].into_iter().collect());
                let valid = serde_json::from_value::<Transfer>(field)
                    .is_ok_and(|data| data.validate().is_ok());
                if valid {
                    recognized.push(name);
                } else if unread.len() < 5 {
                    unread.push(printable(&name, 32));
                }
            }
            if !unread.is_empty() {
                message.push_str(&format!(" Cannot read: {}.", unread.join(", ")));
            }
            if !recognized.is_empty() {
                message.push_str(&format!(
                    " Recognized: {}. Nothing applied.",
                    recognized.join(", ")
                ));
            }
        }
    }
    message
}

pub(crate) fn encode_compact(data: &Transfer) -> Result<String, &'static str> {
    compact::encode(data)
}

pub(crate) fn encode(data: &Transfer) -> Result<String, &'static str> {
    data.validate()?;
    let json = serde_json::to_string(data).map_err(|_| "Could not encode settings.")?;
    Ok(format!("{PREFIX}{json}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_examples_are_short_and_preserve_unselected_fields() {
        let json = r#"rasklad:1:{"enabled":false,"caps_combo":"Shift"}"#;
        let data = decode(json).unwrap();
        assert_eq!(encode_compact(&data), Ok("rasklad:2:120000".into()));
        assert_eq!(decode("rasklad:2:120000"), Ok(data));
        let full = Transfer {
            enabled: Some(true),
            hotkey: Some(Hotkey::default()),
            caps_combo: Some(CapsCombo::Win),
            autostart: Some(AutostartMethod::None),
            start_minimized: Some(true),
        };
        assert_eq!(encode_compact(&full).unwrap(), "rasklad:2:a51014");
        assert_eq!(decode("rasklad:2:a51014"), Ok(full));
        assert!(encode_compact(&full).unwrap().len() < encode(&full).unwrap().len());
        assert_eq!(
            decode("rasklad:2:000014").unwrap().hotkey,
            Some(Hotkey::default())
        );
        assert!(encode_compact(&Transfer::default()).is_err());
    }

    #[test]
    fn compact_round_trips_switches_methods_and_modifier_bits() {
        let caps = CapsCombo::ALL.into_iter().map(Some).chain([None]);
        let methods = AutostartMethod::ALL
            .into_iter()
            .chain([AutostartMethod::None])
            .map(Some)
            .chain([None]);
        for caps_combo in caps {
            for autostart in methods.clone() {
                for enabled in [None, Some(false), Some(true)] {
                    for start_minimized in [None, Some(false), Some(true)] {
                        for mods in 0..16 {
                            let data = Transfer {
                                enabled,
                                caps_combo,
                                autostart,
                                start_minimized,
                                hotkey: Some(Hotkey {
                                    vk: 0x70,
                                    ctrl: mods & 1 != 0,
                                    alt: mods & 2 != 0,
                                    shift: mods & 4 != 0,
                                    win: mods & 8 != 0,
                                }),
                            };
                            let line = encode_compact(&data).unwrap();
                            assert_eq!(line.len(), 16);
                            assert_eq!(decode(&line), Ok(data));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn invalid_paste_replaces_the_previous_preview_without_applying_it() {
        let mut preview = Preview::default();
        for bad in [
            "000000", "300000", "c00000", "060000", "005000", "000100", "0000ff", "000011",
            "000041", "00001", "0000140", "+00014", "00 014", "eé000",
        ] {
            preview.update("rasklad:2:120000", false);
            assert!(preview.data().is_some());
            preview.update(&format!("rasklad:2:{bad}"), false);
            assert!(preview.data().is_none(), "{bad}");
            assert!(preview.error().is_some());
        }
        preview.update("rasklad:2:120000", true);
        assert!(preview.data().is_none());
        assert!(preview.error().unwrap().contains("4096"));
        preview.update("", false);
        assert!(preview.data().is_none() && preview.error().is_none());
        preview.update("rasklad:9:120000", false);
        assert!(preview
            .error()
            .unwrap()
            .contains("Unsupported settings version"));
        preview.update("120000", false);
        assert!(preview.error().unwrap().contains("not a Rasklad"));
        preview.update(
            r#"rasklad:1:{"caps_combo":"Shift","autostart":"broken"}"#,
            false,
        );
        assert!(preview.data().is_none());
        let message = preview.error().unwrap();
        assert!(message.contains("Cannot read: autostart"));
        assert!(message.contains("Recognized: caps_combo"));
    }

    #[test]
    fn matching_settings_are_not_changes() {
        let cfg = Config::default();
        assert!(!Transfer::default().changes(&cfg));
        let mut selection = Transfer {
            enabled: Some(cfg.enabled),
            ..Transfer::default()
        };
        assert!(!selection.changes(&cfg));
        selection.enabled = Some(!cfg.enabled);
        assert!(selection.changes(&cfg));
    }

    #[test]
    fn a_scheduled_task_must_be_removed_before_a_per_user_replacement() {
        let make = |method| AutostartUpdate {
            previous: AutostartMethod::ScheduledTask,
            method,
            start_minimized: false,
        };
        assert!(make(AutostartMethod::RegistryRun).requires_task_removal_first());
        assert!(make(AutostartMethod::StartupFolder).requires_task_removal_first());
        assert!(!make(AutostartMethod::None).requires_task_removal_first());
        assert!(!make(AutostartMethod::ScheduledTask).requires_task_removal_first());
    }

    #[test]
    fn round_trips_full_and_partial_settings() {
        for method in AutostartMethod::ALL
            .into_iter()
            .chain([AutostartMethod::None])
        {
            let full = Transfer {
                enabled: Some(false),
                hotkey: Some(Hotkey {
                    vk: 65,
                    ctrl: true,
                    ..Hotkey::default()
                }),
                caps_combo: Some(CapsCombo::Alt),
                autostart: Some(method),
                start_minimized: Some(false),
            };
            let encoded = encode(&full).unwrap();
            assert!(encoded.contains(&format!(r#""autostart":"{}""#, method.key())));
            assert_eq!(decode(&encoded), Ok(full));
        }
        let text = r#"rasklad:1:{"enabled":false,"autostart":"none"}"#;
        let subset = decode(text).unwrap();
        assert_eq!(encode(&subset).unwrap(), text);
        let current = Config {
            autostart: AutostartMethod::RegistryRun,
            caps_combo: CapsCombo::Shift,
            ..Config::default()
        };
        assert_eq!(
            subset.apply(&current),
            Config {
                enabled: false,
                autostart: AutostartMethod::None,
                ..current.clone()
            }
        );
        assert_eq!(Transfer::default().apply(&current), current);
    }

    #[test]
    fn rejects_bad_format_and_fields() {
        for json in [
            "{}",
            "[]",
            "[false]",
            "null",
            r#"{"enabled":true}{}"#,
            r#"{"enabled":null}"#,
            r#"{"enabled":"false"}"#,
            r#"{"enabled":true,"enabled":false}"#,
            r#"{"start_minimized":null}"#,
            r#"{"start_minimized":0}"#,
            r#"{"caps_combo":null}"#,
            r#"{"caps_combo":"alt"}"#,
            r#"{"caps_combo":false}"#,
            r#"{"caps_combo":{"Alt":null}}"#,
            r#"{"autostart":null}"#,
            r#"{"autostart":false}"#,
            r#"{"autostart":"ScheduledTask"}"#,
            r#"{"autostart":"task","path":"anything"}"#,
            r#"{"hotkey":null}"#,
            r#"{"hotkey":{}}"#,
            r#"{"hotkey":{"vk":"20"}}"#,
            r#"{"hotkey":{"vk":20,"vk":112}}"#,
            r#"{"hotkey":{"vk":20,"ctrl":true,"ctrl":false}}"#,
            r#"{"hotkey":{"vk":20,"ctrl":null}}"#,
            r#"{"hotkey":{"vk":20,"other":true}}"#,
            r#"{"hotkey":[20,true,false,false,false]}"#,
        ] {
            assert!(decode(&format!("{PREFIX}{json}")).is_err(), "{json}");
        }
        for text in [
            r#"rasklad:2:{"enabled":false}"#,
            r#"rasklad:01:{"enabled":false}"#,
            r#"{"enabled":false}"#,
            "rasklad:1:{\n\"enabled\":false}",
            "rasklad:1:{\"enabled\":false}\r",
        ] {
            assert!(decode(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn only_effective_windows_changes_require_an_entry_update() {
        let minimized = Transfer {
            start_minimized: Some(false),
            ..Transfer::default()
        };
        let off = Config::default();
        let task = Config {
            autostart: AutostartMethod::ScheduledTask,
            ..off.clone()
        };

        assert_eq!(AutostartUpdate::between(&off, &minimized.apply(&off)), None);
        assert!(AutostartUpdate::between(&task, &minimized.apply(&task))
            .unwrap()
            .needs_admin());

        let unchanged = Transfer {
            autostart: Some(task.autostart),
            ..Transfer::default()
        };
        assert_eq!(
            AutostartUpdate::between(&task, &unchanged.apply(&task)),
            None
        );

        let turn_off = Transfer {
            autostart: Some(AutostartMethod::None),
            ..Transfer::default()
        };
        assert!(AutostartUpdate::between(&task, &turn_off.apply(&task))
            .unwrap()
            .needs_admin());
        assert_eq!(AutostartUpdate::between(&off, &turn_off.apply(&off)), None);
    }

    #[test]
    fn checks_length_in_bytes_and_validates_hotkeys() {
        let mut text = r#"rasklad:1:{"hotkey":{"vk":20}}"#.to_string();
        text.push_str(&" ".repeat(MAX_BYTES - text.len()));
        assert_eq!(decode(&text).unwrap().hotkey, Some(Hotkey::default()));
        text.push(' ');
        assert_eq!(
            decode(&text),
            Err("Settings text exceeds 4096 bytes.".into())
        );
        let multibyte = format!(r#"{PREFIX}{{"unknown":"{}"}}"#, "é".repeat(MAX_BYTES / 2));
        assert_eq!(
            decode(&multibyte),
            Err("Settings text exceeds 4096 bytes.".into())
        );
        for vk in [0, 17, 91, 255, 256, u32::MAX] {
            let text = format!(r#"{PREFIX}{{"hotkey":{{"vk":{vk},"ctrl":true}}}}"#);
            assert!(decode(&text).is_err(), "{vk}");
        }
        assert!(decode(r#"rasklad:1:{"hotkey":{"vk":65}}"#).is_err());
        for vk in [1, 254] {
            let text = format!(r#"{PREFIX}{{"hotkey":{{"vk":{vk},"ctrl":true}}}}"#);
            assert!(decode(&text).is_ok(), "{vk}");
        }
        assert!(encode(&Transfer::default()).is_err());
        assert!(encode(&Transfer {
            hotkey: Some(Hotkey {
                vk: 255,
                ctrl: true,
                ..Hotkey::default()
            }),
            ..Transfer::default()
        })
        .is_err());
    }
}
