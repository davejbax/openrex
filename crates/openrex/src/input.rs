//! Turning winit keyboard events into Rex key events.
//!
//! Rex encodes keys on the server, where the terminal knows its keyboard
//! modes (legacy, application cursor keys, the kitty protocol). The client
//! reports the physical key (a W3C `KeyboardEvent.code` in snake_case), the
//! modifiers, the text the layout produced, and the key's unshifted
//! character, as `client.key` documents.

use rex_client::KeyEvent;
use winit::event::ElementState;
use winit::keyboard::{Key, KeyCode, ModifiersState};

/// The parts of a winit key event this module needs, so it can be tested
/// without constructing winit events.
pub struct RawKey<'a> {
    pub code: Option<KeyCode>,
    pub state: ElementState,
    pub repeat: bool,
    pub text: Option<&'a str>,
    /// The key's logical value with no modifiers applied.
    pub unmodified: Option<&'a Key>,
    pub mods: ModifiersState,
    /// Whether the right-hand key of each modifier pair is held:
    /// shift, ctrl, alt, super.
    pub right_side: [bool; 4],
}

pub fn physical_key_name(code: KeyCode) -> &'static str {
    use KeyCode::*;
    match code {
        Backquote => "backquote",
        Backslash => "backslash",
        BracketLeft => "bracket_left",
        BracketRight => "bracket_right",
        Comma => "comma",
        Digit0 => "digit_0",
        Digit1 => "digit_1",
        Digit2 => "digit_2",
        Digit3 => "digit_3",
        Digit4 => "digit_4",
        Digit5 => "digit_5",
        Digit6 => "digit_6",
        Digit7 => "digit_7",
        Digit8 => "digit_8",
        Digit9 => "digit_9",
        Equal => "equal",
        IntlBackslash => "intl_backslash",
        IntlRo => "intl_ro",
        IntlYen => "intl_yen",
        KeyA => "key_a",
        KeyB => "key_b",
        KeyC => "key_c",
        KeyD => "key_d",
        KeyE => "key_e",
        KeyF => "key_f",
        KeyG => "key_g",
        KeyH => "key_h",
        KeyI => "key_i",
        KeyJ => "key_j",
        KeyK => "key_k",
        KeyL => "key_l",
        KeyM => "key_m",
        KeyN => "key_n",
        KeyO => "key_o",
        KeyP => "key_p",
        KeyQ => "key_q",
        KeyR => "key_r",
        KeyS => "key_s",
        KeyT => "key_t",
        KeyU => "key_u",
        KeyV => "key_v",
        KeyW => "key_w",
        KeyX => "key_x",
        KeyY => "key_y",
        KeyZ => "key_z",
        Minus => "minus",
        Period => "period",
        Quote => "quote",
        Semicolon => "semicolon",
        Slash => "slash",
        AltLeft => "alt_left",
        AltRight => "alt_right",
        Backspace => "backspace",
        CapsLock => "caps_lock",
        ContextMenu => "context_menu",
        ControlLeft => "control_left",
        ControlRight => "control_right",
        Enter => "enter",
        SuperLeft => "meta_left",
        SuperRight => "meta_right",
        ShiftLeft => "shift_left",
        ShiftRight => "shift_right",
        Space => "space",
        Tab => "tab",
        Convert => "convert",
        KanaMode => "kana_mode",
        NonConvert => "non_convert",
        Delete => "delete",
        End => "end",
        Help => "help",
        Home => "home",
        Insert => "insert",
        PageDown => "page_down",
        PageUp => "page_up",
        ArrowDown => "arrow_down",
        ArrowLeft => "arrow_left",
        ArrowRight => "arrow_right",
        ArrowUp => "arrow_up",
        NumLock => "num_lock",
        Numpad0 => "numpad_0",
        Numpad1 => "numpad_1",
        Numpad2 => "numpad_2",
        Numpad3 => "numpad_3",
        Numpad4 => "numpad_4",
        Numpad5 => "numpad_5",
        Numpad6 => "numpad_6",
        Numpad7 => "numpad_7",
        Numpad8 => "numpad_8",
        Numpad9 => "numpad_9",
        NumpadAdd => "numpad_add",
        NumpadBackspace => "numpad_backspace",
        NumpadClear => "numpad_clear",
        NumpadClearEntry => "numpad_clear_entry",
        NumpadComma => "numpad_comma",
        NumpadDecimal => "numpad_decimal",
        NumpadDivide => "numpad_divide",
        NumpadEnter => "numpad_enter",
        NumpadEqual => "numpad_equal",
        NumpadMemoryAdd => "numpad_memory_add",
        NumpadMemoryClear => "numpad_memory_clear",
        NumpadMemoryRecall => "numpad_memory_recall",
        NumpadMemoryStore => "numpad_memory_store",
        NumpadMemorySubtract => "numpad_memory_subtract",
        NumpadMultiply => "numpad_multiply",
        NumpadParenLeft => "numpad_paren_left",
        NumpadParenRight => "numpad_paren_right",
        NumpadSubtract => "numpad_subtract",
        Escape => "escape",
        F1 => "f1",
        F2 => "f2",
        F3 => "f3",
        F4 => "f4",
        F5 => "f5",
        F6 => "f6",
        F7 => "f7",
        F8 => "f8",
        F9 => "f9",
        F10 => "f10",
        F11 => "f11",
        F12 => "f12",
        F13 => "f13",
        F14 => "f14",
        F15 => "f15",
        F16 => "f16",
        F17 => "f17",
        F18 => "f18",
        F19 => "f19",
        F20 => "f20",
        F21 => "f21",
        F22 => "f22",
        F23 => "f23",
        F24 => "f24",
        F25 => "f25",
        Fn => "fn",
        FnLock => "fn_lock",
        PrintScreen => "print_screen",
        ScrollLock => "scroll_lock",
        Pause => "pause",
        BrowserBack => "browser_back",
        BrowserFavorites => "browser_favorites",
        BrowserForward => "browser_forward",
        BrowserHome => "browser_home",
        BrowserRefresh => "browser_refresh",
        BrowserSearch => "browser_search",
        BrowserStop => "browser_stop",
        Eject => "eject",
        LaunchApp1 => "launch_app_1",
        LaunchApp2 => "launch_app_2",
        LaunchMail => "launch_mail",
        MediaPlayPause => "media_play_pause",
        MediaSelect => "media_select",
        MediaStop => "media_stop",
        MediaTrackNext => "media_track_next",
        MediaTrackPrevious => "media_track_previous",
        Power => "power",
        Sleep => "sleep",
        AudioVolumeDown => "audio_volume_down",
        AudioVolumeMute => "audio_volume_mute",
        AudioVolumeUp => "audio_volume_up",
        WakeUp => "wake_up",
        Copy => "copy",
        Cut => "cut",
        Paste => "paste",
        _ => "unidentified",
    }
}

/// Modifiers in Rex's spelling, joined with `+` in its canonical order.
pub fn mods_string(m: ModifiersState, right_side: [bool; 4]) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if m.shift_key() {
        parts.push("shift");
    }
    if m.control_key() {
        parts.push("ctrl");
    }
    if m.alt_key() {
        parts.push("alt");
    }
    if m.super_key() {
        parts.push("super");
    }
    let names = ["shift_side", "ctrl_side", "alt_side", "super_side"];
    let held = [m.shift_key(), m.control_key(), m.alt_key(), m.super_key()];
    for i in 0..4 {
        if held[i] && right_side[i] {
            parts.push(names[i]);
        }
    }
    parts.join("+")
}

fn is_modifier_key(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::ShiftLeft
            | KeyCode::ShiftRight
            | KeyCode::ControlLeft
            | KeyCode::ControlRight
            | KeyCode::AltLeft
            | KeyCode::AltRight
            | KeyCode::SuperLeft
            | KeyCode::SuperRight
            | KeyCode::CapsLock
            | KeyCode::NumLock
    )
}

/// Build the Rex key event for a winit key event, or None for events that
/// shouldn't be sent (such as releases).
pub fn to_rex_key(k: &RawKey) -> Option<KeyEvent> {
    if k.state == ElementState::Released {
        // Rex's terminals only need presses and repeats unless a program
        // asked for release events, which we don't support yet.
        return None;
    }
    let code = k.code?;
    if is_modifier_key(code) {
        return None;
    }
    let key = physical_key_name(code).to_string();

    // winit reports control characters as text (Ctrl+C gives "\x03", Enter
    // gives "\r"). Rex wants the text a key types, and encodes control keys
    // itself from the key and modifiers, so drop them.
    let text: String = k
        .text
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .collect();

    let unshifted = match k.unmodified {
        Some(Key::Character(s)) => {
            let mut it = s.chars();
            match (it.next(), it.next()) {
                (Some(c), None) => c.to_lowercase().next().unwrap_or(c) as u32,
                _ => 0,
            }
        }
        Some(Key::Named(winit::keyboard::NamedKey::Space)) => ' ' as u32,
        _ => 0,
    };

    // Modifiers the layout used to produce the text: shift for a capital or
    // shifted symbol, and AltGr (Ctrl+Alt on Windows) for third-level
    // characters.
    let mut consumed = ModifiersState::empty();
    if !text.is_empty() {
        let first = text.chars().next().unwrap() as u32;
        if k.mods.shift_key() && first != unshifted {
            consumed |= ModifiersState::SHIFT;
        }
        if k.mods.control_key() && k.mods.alt_key() {
            consumed |= ModifiersState::CONTROL | ModifiersState::ALT;
        }
    }
    let consumed_mods = mods_string(consumed, [false; 4]);

    // A dead key (such as ' on US-International) starts a composition; the
    // next key carries the composed text.
    let composing = matches!(k.unmodified, Some(Key::Dead(_)));

    Some(KeyEvent {
        key,
        mods: mods_string(k.mods, k.right_side),
        consumed_mods,
        text,
        unshifted_codepoint: unshifted,
        composing,
        action: if k.repeat { "repeat" } else { "press" }.to_string(),
    })
}

/// Committed IME text, sent as plain typing.
pub fn text_key(text: &str) -> KeyEvent {
    KeyEvent {
        key: "unidentified".into(),
        mods: String::new(),
        consumed_mods: String::new(),
        text: text.to_string(),
        unshifted_codepoint: 0,
        composing: false,
        action: "press".into(),
    }
}

/// A press of the up or down arrow key, with no modifiers.
pub fn arrow_key(up: bool) -> KeyEvent {
    KeyEvent {
        key: if up { "arrow_up" } else { "arrow_down" }.into(),
        mods: String::new(),
        consumed_mods: String::new(),
        text: String::new(),
        unshifted_codepoint: 0,
        composing: false,
        action: "press".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw<'a>(code: KeyCode, text: Option<&'a str>, unmod: &'a Key, mods: ModifiersState) -> RawKey<'a> {
        RawKey {
            code: Some(code),
            state: ElementState::Pressed,
            repeat: false,
            text,
            unmodified: Some(unmod),
            mods,
            right_side: [false; 4],
        }
    }

    #[test]
    fn plain_and_shifted_letters() {
        let a = Key::Character("a".into());
        let k = to_rex_key(&raw(KeyCode::KeyA, Some("a"), &a, ModifiersState::empty())).unwrap();
        assert_eq!((k.key.as_str(), k.text.as_str(), k.unshifted_codepoint), ("key_a", "a", 97));
        assert_eq!(k.mods, "");
        let k = to_rex_key(&raw(KeyCode::KeyA, Some("A"), &a, ModifiersState::SHIFT)).unwrap();
        assert_eq!((k.mods.as_str(), k.consumed_mods.as_str(), k.text.as_str()), ("shift", "shift", "A"));
    }

    #[test]
    fn control_keys_drop_control_text() {
        let c = Key::Character("c".into());
        let k = to_rex_key(&raw(KeyCode::KeyC, Some("\u{3}"), &c, ModifiersState::CONTROL)).unwrap();
        assert_eq!((k.mods.as_str(), k.text.as_str(), k.unshifted_codepoint), ("ctrl", "", 99));
        let enter = Key::Named(winit::keyboard::NamedKey::Enter);
        let k = to_rex_key(&raw(KeyCode::Enter, Some("\r"), &enter, ModifiersState::empty())).unwrap();
        assert_eq!((k.key.as_str(), k.text.as_str()), ("enter", ""));
    }

    #[test]
    fn modifiers_alone_and_releases_are_skipped() {
        let s = Key::Named(winit::keyboard::NamedKey::Shift);
        assert!(to_rex_key(&raw(KeyCode::ShiftLeft, None, &s, ModifiersState::SHIFT)).is_none());
        let a = Key::Character("a".into());
        let mut r = raw(KeyCode::KeyA, Some("a"), &a, ModifiersState::empty());
        r.state = ElementState::Released;
        assert!(to_rex_key(&r).is_none());
    }

    #[test]
    fn mod_order_and_sides() {
        let m = ModifiersState::SHIFT | ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SUPER;
        assert_eq!(mods_string(m, [false, true, false, false]), "shift+ctrl+alt+super+ctrl_side");
    }

    #[test]
    fn altgr_is_consumed() {
        // German layout: AltGr+Q types '@'.
        let q = Key::Character("q".into());
        let k = to_rex_key(&raw(
            KeyCode::KeyQ,
            Some("@"),
            &q,
            ModifiersState::CONTROL | ModifiersState::ALT,
        ))
        .unwrap();
        assert_eq!(k.text, "@");
        assert_eq!(k.consumed_mods, "ctrl+alt");
    }
}
