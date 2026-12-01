use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, MAPVK_VK_TO_VSC, VK_0, VK_1, VK_2, VK_3, VK_4, VK_5, VK_6, VK_7, VK_8, VK_9,
    VK_A, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11,
    VK_F12, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_INSERT, VK_LEFT,
    VK_LWIN, VK_MENU, VK_NEXT, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6,
    VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RCONTROL,
    VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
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
    )
}

/// Maps a Slint `KeyEvent.text` string to `(virtual_key, scan_code)`.
pub fn slint_key_to_vk(text: &str) -> Option<(u16, u16)> {
    let ch = text.chars().next()?;
    let vk = match ch {
        '\u{0008}' => VK_BACK.0,
        '\t' => VK_TAB.0,
        '\n' | '\r' => VK_RETURN.0,
        '\u{001B}' => VK_ESCAPE.0,
        ' ' => VK_SPACE.0,
        '\u{007F}' => VK_DELETE.0,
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
        '\u{F727}' => VK_INSERT.0,
        '\u{F728}' => VK_DELETE.0,
        '\u{F729}' => VK_HOME.0,
        '\u{F72B}' => VK_END.0,
        '\u{F72C}' => VK_PRIOR.0,
        '\u{F72D}' => VK_NEXT.0,
        '\u{0010}' | '\u{F710}' => VK_SHIFT.0,
        '\u{F711}' => VK_RSHIFT.0,
        '\u{0011}' | '\u{F712}' => VK_CONTROL.0,
        '\u{F713}' => VK_RCONTROL.0,
        '\u{0012}' | '\u{F714}' => VK_MENU.0,
        '\u{F715}' => VK_RMENU.0,
        'a'..='z' => VK_A.0 + (ch as u16 - b'a' as u16),
        'A'..='Z' => VK_A.0 + (ch as u16 - b'A' as u16),
        '0' => VK_0.0,
        '1' => VK_1.0,
        '2' => VK_2.0,
        '3' => VK_3.0,
        '4' => VK_4.0,
        '5' => VK_5.0,
        '6' => VK_6.0,
        '7' => VK_7.0,
        '8' => VK_8.0,
        '9' => VK_9.0,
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
}
