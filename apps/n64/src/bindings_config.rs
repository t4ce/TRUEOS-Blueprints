use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    player1: PlayerOne,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayerOne {
    stick_up: String,
    stick_down: String,
    stick_left: String,
    stick_right: String,
    button_a: String,
    button_b: String,
    button_z: String,
    button_start: String,
    button_l: String,
    button_r: String,
    c_up: String,
    c_down: String,
    c_left: String,
    c_right: String,
    dpad_up: String,
    dpad_down: String,
    dpad_left: String,
    dpad_right: String,
}

pub fn parse(json: &str) -> Result<Vec<(&'static str, Option<u8>)>, String> {
    let config: Config = serde_json::from_str(json).map_err(|error| error.to_string())?;
    let player = config.player1;
    [
        ("stick_up", player.stick_up),
        ("stick_down", player.stick_down),
        ("stick_left", player.stick_left),
        ("stick_right", player.stick_right),
        ("button_a", player.button_a),
        ("button_b", player.button_b),
        ("button_z", player.button_z),
        ("button_start", player.button_start),
        ("button_l", player.button_l),
        ("button_r", player.button_r),
        ("c_up", player.c_up),
        ("c_down", player.c_down),
        ("c_left", player.c_left),
        ("c_right", player.c_right),
        ("dpad_up", player.dpad_up),
        ("dpad_down", player.dpad_down),
        ("dpad_left", player.dpad_left),
        ("dpad_right", player.dpad_right),
    ]
    .into_iter()
    .map(|(name, key)| {
        key_usage(&key)
            .map(|usage| (name, usage))
            .ok_or_else(|| format!("player1.{name}: unsupported key {key:?}"))
    })
    .collect()
}

fn key_usage(key: &str) -> Option<Option<u8>> {
    let lower = key.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let usage = match bytes {
        [b'a'..=b'z'] => bytes[0] - b'a' + 0x04,
        [b'1'..=b'9'] => bytes[0] - b'1' + 0x1e,
        [b'0'] => 0x27,
        _ => match lower.as_str() {
            "none" => return Some(None),
            "enter" => 0x28,
            "backspace" => 0x2a,
            "tab" => 0x2b,
            "space" => 0x2c,
            "arrowright" => 0x4f,
            "arrowleft" => 0x50,
            "arrowdown" => 0x51,
            "arrowup" => 0x52,
            "leftctrl" => 0xe0,
            "leftshift" => 0xe1,
            "leftalt" => 0xe2,
            "leftgui" => 0xe3,
            "rightctrl" => 0xe4,
            "rightshift" => 0xe5,
            "rightalt" => 0xe6,
            "rightgui" => 0xe7,
            _ if lower.starts_with("hid:0x") => {
                let hex = lower.strip_prefix("hid:0x")?;
                if hex.len() != 2 {
                    return None;
                }
                let usage = u8::from_str_radix(hex, 16).ok()?;
                if !(0x04..=0xe7).contains(&usage) || usage == 0x29 {
                    return None;
                }
                usage
            }
            _ if lower.starts_with('f') => {
                let number: u8 = lower[1..].parse().ok()?;
                if !(1..=12).contains(&number) {
                    return None;
                }
                0x3a + number - 1
            }
            _ => return None,
        },
    };
    Some(Some(usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{"player1": {
        "stick_up": "W", "stick_down": "S", "stick_left": "A", "stick_right": "D",
        "button_a": "Space", "button_b": "I", "button_z": "Z", "button_start": "Enter",
        "button_l": "U", "button_r": "O",
        "c_up": "K", "c_down": "J", "c_left": "H", "c_right": "L",
        "dpad_up": "ArrowUp", "dpad_down": "ArrowDown",
        "dpad_left": "ArrowLeft", "dpad_right": "ArrowRight"
    }}"#;

    #[test]
    fn parses_and_customizes_bindings() {
        let defaults = parse(FIXTURE).unwrap();
        assert_eq!(defaults.len(), 18);
        assert!(defaults.contains(&("button_a", Some(0x2c))));
        assert!(defaults.contains(&("dpad_up", Some(0x52))));
        let custom = FIXTURE
            .replace("\"button_a\": \"Space\"", "\"button_a\": \"F4\"")
            .replace("\"stick_up\": \"W\"", "\"stick_up\": \"None\"")
            .replace("\"button_b\": \"I\"", "\"button_b\": \"HID:0x2d\"");
        let bindings = parse(&custom).unwrap();
        assert!(bindings.contains(&("button_a", Some(0x3d))));
        assert!(bindings.contains(&("stick_up", None)));
        assert!(bindings.contains(&("button_b", Some(0x2d))));
    }

    #[test]
    fn rejects_invalid_missing_duplicate_and_unknown_bindings() {
        for json in [
            FIXTURE.replace("\"Space\"", "\"Esc\""),
            FIXTURE.replace("\"Space\"", "\"HID:0x29\""),
            FIXTURE.replace("\"Space\"", "\"HID:0x100\""),
            FIXTURE.replace("\"button_a\": \"Space\",", ""),
            FIXTURE.replace(
                "\"button_a\": \"Space\",",
                "\"button_a\": \"Space\", \"button_a\": \"I\",",
            ),
            FIXTURE.replace("\"button_a\"", "\"button_aa\""),
        ] {
            assert!(parse(&json).is_err());
        }
        let error = parse(&FIXTURE.replace("\"Space\"", "\"Esc\"")).unwrap_err();
        assert!(error.contains("player1.button_a") && error.contains("Esc"));
    }
}
