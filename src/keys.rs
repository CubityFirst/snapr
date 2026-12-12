//! Single keys that work inside snapr's own windows, like the capture
//! overlay's tool letters and a pinned image's zoom keys (set under Settings
//! → Hotkeys → Keys in snapr's windows). Unlike global hotkeys they take no
//! modifiers. Each is stored as a key's name, winit's `KeyCode` as global
//! hotkeys name it (`KeyP`, `Equal`, `Digit0`), or empty for none.

use winit::event::KeyEvent;
use winit::keyboard::{Key, KeyCode, ModifiersState, PhysicalKey};

/// Whether a key pressed with `modifiers` can be one of these keys: not
/// with Ctrl, Alt or Super (Cmd) held, which are for shortcuts. Shift is
/// fine: `+` is Shift and `=` on many keyboards.
pub fn plain(modifiers: ModifiersState) -> bool {
    !(modifiers.control_key() || modifiers.alt_key() || modifiers.super_key())
}

/// The key a press counts as. A letter, digit, `=`/`+` or `-`/`_` counts by
/// what it types, so on an AZERTY or Dvorak keyboard the key marked A is A,
/// as Settings and the tooltips say. Any other key, including the letters
/// of a non-Latin layout, counts by where it is on the keyboard.
pub fn pressed(event: &KeyEvent) -> Option<KeyCode> {
    if let Key::Character(text) = &event.logical_key {
        let mut chars = text.chars();
        if let (Some(c), None) = (chars.next(), chars.next())
            && let Some(code) = from_char(c)
        {
            return Some(code);
        }
    }
    match event.physical_key {
        PhysicalKey::Code(code) => Some(code),
        PhysicalKey::Unidentified(_) => None,
    }
}

/// The key on a US keyboard that types `c`, for the characters that count
/// by what they type (see [`pressed`]).
fn from_char(c: char) -> Option<KeyCode> {
    use KeyCode::*;
    const LETTERS: [KeyCode; 26] = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO,
        KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    ];
    const DIGITS: [KeyCode; 10] =
        [Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9];
    let c = c.to_ascii_uppercase();
    Some(match c {
        'A'..='Z' => LETTERS[(c as u8 - b'A') as usize],
        '0'..='9' => DIGITS[(c as u8 - b'0') as usize],
        '=' | '+' => Equal,
        '-' | '_' => Minus,
        _ => return None,
    })
}

/// A key's name as it's stored, e.g. `KeyP`.
pub fn name(code: KeyCode) -> String {
    format!("{code:?}")
}

/// Whether pressing `code` is the key `binding` (a stored name; empty for
/// none). The number pad's keys count as their twins on the main keyboard:
/// a binding to `Equal` is also the pad's `+`, `Minus` its `-`, and `Digit0`
/// its `0`.
pub fn matches(binding: &str, code: KeyCode) -> bool {
    !binding.is_empty() && (binding == name(code) || numpad_twin(code).is_some_and(|t| binding == name(t)))
}

/// The main keyboard's key for a number pad key, if it has one.
fn numpad_twin(code: KeyCode) -> Option<KeyCode> {
    use KeyCode::*;
    Some(match code {
        Numpad0 => Digit0,
        Numpad1 => Digit1,
        Numpad2 => Digit2,
        Numpad3 => Digit3,
        Numpad4 => Digit4,
        Numpad5 => Digit5,
        Numpad6 => Digit6,
        Numpad7 => Digit7,
        Numpad8 => Digit8,
        Numpad9 => Digit9,
        NumpadAdd => Equal,
        NumpadSubtract => Minus,
        _ => return None,
    })
}

/// A stored key's name to show, e.g. `KeyP` as P and `Equal` as =; `None`
/// for no key.
pub fn label(binding: &str) -> Option<String> {
    let binding = binding.trim();
    if binding.is_empty() {
        return None;
    }
    if let Some(k) = binding.strip_prefix("Key").or_else(|| binding.strip_prefix("Digit")).filter(|k| k.len() == 1) {
        return Some(k.to_string());
    }
    let symbol = match binding {
        "Equal" => "=",
        "Minus" => "-",
        "BracketLeft" => "[",
        "BracketRight" => "]",
        "Backslash" | "IntlBackslash" => "\\",
        "Semicolon" => ";",
        "Quote" => "'",
        "Backquote" => "`",
        "Comma" => ",",
        "Period" => ".",
        "Slash" => "/",
        "NumpadAdd" => "Num +",
        "NumpadSubtract" => "Num -",
        "NumpadMultiply" => "Num *",
        "NumpadDivide" => "Num /",
        "NumpadDecimal" => "Num .",
        "ArrowUp" => "Up",
        "ArrowDown" => "Down",
        "ArrowLeft" => "Left",
        "ArrowRight" => "Right",
        _ => {
            if let Some(d) = binding.strip_prefix("Numpad").filter(|d| d.len() == 1) {
                return Some(format!("Num {d}"));
            }
            return Some(binding.to_string());
        }
    };
    Some(symbol.to_string())
}

/// Each of `bindings` shown, e.g. "P or F"; `None` if none has a key.
pub fn labels<'a>(bindings: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let shown: Vec<String> = bindings.into_iter().filter_map(label).collect();
    (!shown.is_empty()).then(|| shown.join(" or "))
}

/// Keys a recording can't take: Esc, Enter and the arrow keys are kept
/// for cancelling, confirming and nudging (Esc also stops recording), and
/// modifiers alone aren't keys.
pub fn recordable(code: KeyCode) -> bool {
    use KeyCode::*;
    !matches!(
        code,
        Escape
            | Enter
            | NumpadEnter
            | ArrowUp
            | ArrowDown
            | ArrowLeft
            | ArrowRight
            | ShiftLeft
            | ShiftRight
            | ControlLeft
            | ControlRight
            | AltLeft
            | AltRight
            | SuperLeft
            | SuperRight
            | CapsLock
            | NumLock
            | Fn
            | FnLock
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numpad_keys_count_as_their_twins() {
        assert!(matches("Equal", KeyCode::NumpadAdd));
        assert!(matches("Minus", KeyCode::NumpadSubtract));
        assert!(matches("Digit0", KeyCode::Numpad0));
        assert!(matches("Digit0", KeyCode::Digit0));
        assert!(matches("Numpad0", KeyCode::Numpad0));
        assert!(!matches("Digit0", KeyCode::Digit1));
        // Cleared, or bound elsewhere: the pad's key goes with it.
        assert!(!matches("", KeyCode::Numpad0));
        assert!(!matches("KeyZ", KeyCode::NumpadAdd));
        assert!(!matches("NumpadAdd", KeyCode::Equal));
    }

    #[test]
    fn characters_count_as_the_keys_that_type_them() {
        assert_eq!(from_char('a'), Some(KeyCode::KeyA));
        assert_eq!(from_char('Z'), Some(KeyCode::KeyZ));
        assert_eq!(from_char('7'), Some(KeyCode::Digit7));
        assert_eq!(from_char('+'), Some(KeyCode::Equal));
        assert_eq!(from_char('_'), Some(KeyCode::Minus));
        // A non-Latin letter: by where the key is instead.
        assert_eq!(from_char('ф'), None);
        assert_eq!(from_char('&'), None);
    }

    #[test]
    fn labels_read_as_the_keys() {
        assert_eq!(label("KeyP").as_deref(), Some("P"));
        assert_eq!(label("Digit0").as_deref(), Some("0"));
        assert_eq!(label("Equal").as_deref(), Some("="));
        assert_eq!(label("Numpad5").as_deref(), Some("Num 5"));
        assert_eq!(label("F3").as_deref(), Some("F3"));
        assert_eq!(label(""), None);
        assert_eq!(labels(["KeyP", "KeyF"]).as_deref(), Some("P or F"));
        assert_eq!(labels(["KeyP", ""]).as_deref(), Some("P"));
        assert_eq!(labels(["", ""]), None);
    }

    /// egui zooms a window's UI with Ctrl and +, - or 0 unless told not to;
    /// snapr turns that off where it would break the layout, and Settings can
    /// turn it off in the main window.
    #[test]
    fn egui_zooms_with_ctrl_plus_unless_turned_off() {
        let press = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        let frame = |ctx: &egui::Context, events| {
            // Nothing draws the textures: they're let go of, or a debug
            // build panics.
            let run = |input| ctx.run_ui(input, |_| {}).textures_delta.clear();
            run(egui::RawInput { events, ..Default::default() });
            // A new zoom is applied at the start of the next pass.
            run(egui::RawInput::default());
            ctx.zoom_factor()
        };
        let ctx = egui::Context::default();
        assert!(frame(&ctx, vec![press(egui::Key::Equals)]) > 1.0);
        assert_eq!(frame(&ctx, vec![press(egui::Key::Num0)]), 1.0);
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        assert_eq!(frame(&ctx, vec![press(egui::Key::Equals)]), 1.0);
    }

    #[test]
    fn names_are_the_hotkeys_names() {
        assert_eq!(name(KeyCode::KeyP), "KeyP");
        assert_eq!(name(KeyCode::Equal), "Equal");
        assert_eq!(name(KeyCode::Digit0), "Digit0");
    }
}
