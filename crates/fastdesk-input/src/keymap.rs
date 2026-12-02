use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, MAPVK_VK_TO_VSC, VK_0, VK_1, VK_2, VK_3, VK_4, VK_5, VK_6, VK_7, VK_8, VK_9,
    VK_A, VK_ADD, VK_APPS, VK_BACK, VK_BROWSER_BACK, VK_CAPITAL, VK_CONTROL, VK_DECIMAL, VK_DELETE,
    VK_DIVIDE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12, VK_F13, VK_F14, VK_F15,
    VK_F16, VK_F17, VK_F18, VK_F19, VK_F2, VK_F20, VK_F21, VK_F22, VK_F23, VK_F24, VK_F3, VK_F4,
    VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_INSERT, VK_LEFT, VK_LWIN, VK_MENU, VK_MULTIPLY,
    VK_NEXT, VK_NUMLOCK, VK_NUMPAD0, VK_NUMPAD1, VK_NUMPAD2, VK_NUMPAD3, VK_NUMPAD4, VK_NUMPAD5,
    VK_NUMPAD6, VK_NUMPAD7, VK_NUMPAD8, VK_NUMPAD9, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4,
    VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE,
    VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SCROLL, VK_SHIFT,
    VK_SNAPSHOT, VK_SPACE, VK_SUBTRACT, VK_TAB, VK_UP,
};

/// Resolves the Windows hardware scan code for a Virtual-Key code.
pub fn vk_to_scancode(vk: u16) -> u16 {
    unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) as u16 }
}

/// Returns true if the Virtual-Key requires `KEYEVENTF_EXTENDEDKEY`.
pub fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        x if x == VK_UP.0
            || x == VK_DOWN.0
            || x == VK_LEFT.0
            || x == VK_RIGHT.0
            || x == VK_INSERT.0
            || x == VK_DELETE.0
            || x == VK_HOME.0
            || x == VK_END.0
            || x == VK_PRIOR.0
            || x == VK_NEXT.0
            || x == VK_RCONTROL.0
            || x == VK_RMENU.0
            || x == VK_LWIN.0
            || x == VK_RWIN.0
            || x == VK_APPS.0
            || x == VK_SNAPSHOT.0
            || x == VK_NUMLOCK.0
            || x == VK_DIVIDE.0
            || x == VK_BROWSER_BACK.0
    )
}

/// Maps a Slint `KeyEvent.text` string to `(virtual_key, scan_code)`.
pub fn slint_key_to_vk(text: &str) -> Option<(u16, u16)> {
    slint_key_to_vk_with_modifiers(text, false, false)
}

/// Maps a Slint `KeyEvent.text` string + modifier state to `(virtual_key, scan_code)`.
pub fn slint_key_to_vk_with_modifiers(text: &str, ctrl: bool, shift: bool) -> Option<(u16, u16)> {
    let named_vk = match text {
        "LWin" | "Meta" => Some(VK_LWIN.0),
        "RWin" | "MetaR" => Some(VK_RWIN.0),
        "CapsLock" => Some(VK_CAPITAL.0),
        "NumLock" => Some(VK_NUMLOCK.0),
        "ScrollLock" => Some(VK_SCROLL.0),
        "PrintScreen" | "SysReq" | "Snapshot" => Some(VK_SNAPSHOT.0),
        "Pause" => Some(VK_PAUSE.0),
        "Menu" | "ContextMenu" => Some(VK_APPS.0),
        "Numpad0" => Some(VK_NUMPAD0.0),
        "Numpad1" => Some(VK_NUMPAD1.0),
        "Numpad2" => Some(VK_NUMPAD2.0),
        "Numpad3" => Some(VK_NUMPAD3.0),
        "Numpad4" => Some(VK_NUMPAD4.0),
        "Numpad5" => Some(VK_NUMPAD5.0),
        "Numpad6" => Some(VK_NUMPAD6.0),
        "Numpad7" => Some(VK_NUMPAD7.0),
        "Numpad8" => Some(VK_NUMPAD8.0),
        "Numpad9" => Some(VK_NUMPAD9.0),
        "NumpadAdd" => Some(VK_ADD.0),
        "NumpadSubtract" => Some(VK_SUBTRACT.0),
        "NumpadMultiply" => Some(VK_MULTIPLY.0),
        "NumpadDivide" => Some(VK_DIVIDE.0),
        "NumpadDecimal" => Some(VK_DECIMAL.0),
        "NumpadEnter" => Some(VK_RETURN.0),
        _ => None,
    };
    if let Some(vk) = named_vk {
        return Some((vk, vk_to_scancode(vk)));
    }

    let ch = text.chars().next()?;
    let vk = match ch {
        '\u{0008}' => {
            if ctrl {
                // On some backends Ctrl+H produces ASCII BS (0x08); keep Backspace if Ctrl isn't mapping H,
                // while Slint's winit backend sends Backspace as '\u{0008}' cleanly.
                VK_BACK.0
            } else {
                VK_BACK.0
            }
        }
        '\t' | '\u{0019}' => VK_TAB.0,
        '\n' | '\r' => VK_RETURN.0,
        '\u{001B}' => VK_ESCAPE.0,
        ' ' => VK_SPACE.0,
        '\u{007F}' | '\u{F728}' => VK_DELETE.0,
        // Slint 1.19 modifier and lock codes (i-slint-common for_each_keys!)
        '\u{0010}' => VK_SHIFT.0,
        '\u{0015}' => VK_RSHIFT.0,
        '\u{0011}' => VK_CONTROL.0,
        '\u{0016}' => VK_RCONTROL.0,
        '\u{0012}' => VK_MENU.0,
        '\u{0013}' => VK_RMENU.0,
        '\u{0014}' => VK_CAPITAL.0,
        '\u{0017}' => VK_LWIN.0,
        '\u{0018}' => VK_RWIN.0,
        // Unambiguous ASCII control bytes emitted for Ctrl+A..Ctrl+Z combos
        '\u{0001}'..='\u{0007}'
        | '\u{000B}'..='\u{000C}'
        | '\u{000E}'..='\u{000F}'
        | '\u{001A}' => VK_A.0 + (ch as u16 - 1),
        // Slint special keys (Unicode private use area)
        '\u{F700}' => VK_UP.0,
        '\u{F701}' => VK_DOWN.0,
        '\u{F702}' => VK_LEFT.0,
        '\u{F703}' => VK_RIGHT.0,
        '\u{F704}' => VK_F1.0,
        '\u{F705}' => VK_F2.0,
        '\u{F706}' => VK_F3.0,
        '\u{F707}' => VK_F4.0,
        '\u{F708}' => VK_F5.0,
        '\u{F709}' => VK_F6.0,
        '\u{F70A}' => VK_F7.0,
        '\u{F70B}' => VK_F8.0,
        '\u{F70C}' => VK_F9.0,
        '\u{F70D}' => VK_F10.0,
        '\u{F70E}' => VK_F11.0,
        '\u{F70F}' => VK_F12.0,
        '\u{F710}' => VK_F13.0,
        '\u{F711}' => VK_F14.0,
        '\u{F712}' => VK_F15.0,
        '\u{F713}' => VK_F16.0,
        '\u{F714}' => VK_F17.0,
        '\u{F715}' => VK_F18.0,
        '\u{F716}' => VK_F19.0,
        '\u{F717}' => VK_F20.0,
        '\u{F718}' => VK_F21.0,
        '\u{F719}' => VK_F22.0,
        '\u{F71A}' => VK_F23.0,
        '\u{F71B}' => VK_F24.0,
        '\u{F727}' => VK_INSERT.0,
        '\u{F729}' => VK_HOME.0,
        '\u{F72B}' => VK_END.0,
        '\u{F72C}' => VK_PRIOR.0,
        '\u{F72D}' => VK_NEXT.0,
        '\u{F72E}' | '\u{F731}' => VK_SNAPSHOT.0,
        '\u{F72F}' => VK_SCROLL.0,
        '\u{F730}' => VK_PAUSE.0,
        '\u{F735}' => VK_APPS.0,
        '\u{F748}' => VK_BROWSER_BACK.0,
        'a'..='z' => VK_A.0 + (ch as u16 - b'a' as u16),
        'A'..='Z' => VK_A.0 + (ch as u16 - b'A' as u16),
        '0' | ')' => VK_0.0,
        '1' | '!' => VK_1.0,
        '2' | '@' => VK_2.0,
        '3' | '#' => VK_3.0,
        '4' | '$' => VK_4.0,
        '5' | '%' => VK_5.0,
        '6' | '^' => VK_6.0,
        '7' | '&' => VK_7.0,
        '8' => VK_8.0,
        '*' => {
            if shift {
                VK_8.0
            } else {
                VK_MULTIPLY.0
            }
        }
        '9' | '(' => VK_9.0,
        '-' | '_' => VK_OEM_MINUS.0,
        '=' | '+' => VK_OEM_PLUS.0,
        '[' | '{' => VK_OEM_4.0,
        ']' | '}' => VK_OEM_6.0,
        '\\' | '|' => VK_OEM_5.0,
        ';' | ':' => VK_OEM_1.0,
        '\'' | '"' => VK_OEM_7.0,
        ',' | '<' => VK_OEM_COMMA.0,
        '.' | '>' => VK_OEM_PERIOD.0,
        '/' | '?' => VK_OEM_2.0,
        '`' | '~' => VK_OEM_3.0,
        _ => return None,
    };
    Some((vk, vk_to_scancode(vk)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_keys_and_scancodes() {
        let (vk_a, sc_a) = slint_key_to_vk("a").expect("map 'a'");
        assert_eq!(vk_a, VK_A.0);
        assert_ne!(sc_a, 0);

        let (vk_enter, sc_enter) = slint_key_to_vk("\n").expect("map enter");
        assert_eq!(vk_enter, VK_RETURN.0);
        assert_ne!(sc_enter, 0);

        let (vk_up, _) = slint_key_to_vk("\u{F700}").expect("map up");
        assert_eq!(vk_up, VK_UP.0);
        assert!(is_extended_vk(vk_up));
        assert!(!is_extended_vk(vk_a));
    }

    #[test]
    fn maps_windows_locks_printscreen_numpad_and_ctrl_combos() {
        let (vk_lwin, _) = slint_key_to_vk("\u{0017}").expect("map Meta/LWin");
        assert_eq!(vk_lwin, VK_LWIN.0);
        assert!(is_extended_vk(vk_lwin));

        let (vk_rwin, _) = slint_key_to_vk("\u{0018}").expect("map MetaR/RWin");
        assert_eq!(vk_rwin, VK_RWIN.0);
        assert!(is_extended_vk(vk_rwin));

        let (vk_caps, _) = slint_key_to_vk("\u{0014}").expect("map CapsLock");
        assert_eq!(vk_caps, VK_CAPITAL.0);

        let (vk_num, _) = slint_key_to_vk("NumLock").expect("map NumLock");
        assert_eq!(vk_num, VK_NUMLOCK.0);
        assert!(is_extended_vk(vk_num));

        let (vk_prtsc, _) = slint_key_to_vk("\u{F731}").expect("map PrintScreen/SysReq");
        assert_eq!(vk_prtsc, VK_SNAPSHOT.0);
        assert!(is_extended_vk(vk_prtsc));

        let (vk_mul, _) = slint_key_to_vk_with_modifiers("*", false, false).expect("map numpad *");
        assert_eq!(vk_mul, VK_MULTIPLY.0);
        let (vk_shift8, _) = slint_key_to_vk_with_modifiers("*", false, true).expect("map shift+8");
        assert_eq!(vk_shift8, VK_8.0);

        let (vk_ctrl_c, _) =
            slint_key_to_vk_with_modifiers("\u{0003}", true, false).expect("map Ctrl+C");
        assert_eq!(vk_ctrl_c, VK_A.0 + 2);

        let (vk_rctrl, _) = slint_key_to_vk("\u{0016}").expect("map ControlR");
        assert_eq!(vk_rctrl, VK_RCONTROL.0);
        assert!(is_extended_vk(vk_rctrl));
    }
}
