//! Свои сочетания клавиш из %APPDATA%\quintex\binds.toml. По умолчанию их нет:
//! виндовые клавиши остаются как есть.

use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_SPACE};

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Binds {
    pub launcher: Option<String>,
    pub settings: Option<String>,
    pub next_preset: Option<String>,
    pub quit: Option<String>,
}

const EXAMPLE: &str = "# Your own hotkeys. Nothing is set: only the Windows ones work.\n\
# Uncomment a line and restart Quintex.\n\
# launcher = \"alt+space\"\n\
# settings = \"ctrl+alt+e\"\n\
# next_preset = \"ctrl+alt+p\"\n\
# quit = \"ctrl+alt+q\"\n";

pub fn load() -> Binds {
    let path = crate::preset::data_dir().join("binds.toml");
    if !path.exists() {
        let _ = std::fs::write(&path, EXAMPLE);
    }
    let text = std::fs::read_to_string(path).unwrap_or_default();
    toml::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_default()
}

/// "ctrl+alt+e" -> модификаторы и код клавиши. Без модификатора не принимаем.
pub fn parse(s: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut key = None;
    for part in s.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "ctrl" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" => mods |= MOD_WIN,
            "space" if key.is_none() => key = Some(VK_SPACE.0 as u32),
            p if key.is_none() && p.len() == 1 && p.as_bytes()[0].is_ascii_alphanumeric() => {
                key = Some(p.as_bytes()[0].to_ascii_uppercase() as u32)
            }
            _ => return None,
        }
    }
    (mods.0 != 0).then_some((mods, key?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_combos_and_rejects_junk() {
        assert_eq!(parse("Ctrl+Alt+E"), Some((MOD_CONTROL | MOD_ALT, 'E' as u32)));
        assert_eq!(parse("alt+space"), Some((MOD_ALT, VK_SPACE.0 as u32)));
        for bad in ["e", "ctrl", "ctrl+f13", "ctrl+a+b", ""] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn example_file_binds_nothing() {
        let b: Binds = toml::from_str(EXAMPLE).unwrap();
        assert!(b.launcher.is_none() && b.settings.is_none() && b.next_preset.is_none() && b.quit.is_none());
    }
}
