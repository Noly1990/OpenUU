//! Bidirectional keycode mapping between Linux `evdev` hardware keycodes (`X11 keycode = evdev + 8`)
//! and OpenUU wire protocol `CGKeyCode` (macOS virtual keycodes in `openuu.proto`).

pub const MOD_SHIFT: u32 = 1;
pub const MOD_CTRL: u32 = 2;
pub const MOD_ALT: u32 = 4;
pub const MOD_CMD: u32 = 8;

/// Static `(evdev_code, macos_cg_keycode)` pairs covering full ANSI/ISO keyboard, modifiers,
/// navigation cluster, function keys F1..F19, and numeric keypad.
const EVDEV_TO_CG_PAIRS: &[(u16, u32)] = &[
    // Top row: Esc, F1..F12
    (1, 53),    // KEY_ESC
    (59, 122),  // KEY_F1
    (60, 120),  // KEY_F2
    (61, 99),   // KEY_F3
    (62, 118),  // KEY_F4
    (63, 96),   // KEY_F5
    (64, 97),   // KEY_F6
    (65, 98),   // KEY_F7
    (66, 100),  // KEY_F8
    (67, 101),  // KEY_F9
    (68, 109),  // KEY_F10
    (87, 103),  // KEY_F11
    (88, 111),  // KEY_F12
    (183, 105), // KEY_F13
    (184, 107), // KEY_F14
    (185, 113), // KEY_F15
    (186, 106), // KEY_F16
    (187, 64),  // KEY_F17
    (188, 79),  // KEY_F18
    (189, 80),  // KEY_F19

    // Number row
    (41, 50), // KEY_GRAVE (` ~)
    (2, 18),  // KEY_1
    (3, 19),  // KEY_2
    (4, 20),  // KEY_3
    (5, 21),  // KEY_4
    (6, 23),  // KEY_5
    (7, 22),  // KEY_6
    (8, 26),  // KEY_7
    (9, 28),  // KEY_8
    (10, 25), // KEY_9
    (11, 29), // KEY_0
    (12, 27), // KEY_MINUS (- _)
    (13, 24), // KEY_EQUAL (= +)
    (14, 51), // KEY_BACKSPACE

    // QWERTY row
    (15, 48), // KEY_TAB
    (16, 12), // KEY_Q
    (17, 13), // KEY_W
    (18, 14), // KEY_E
    (19, 15), // KEY_R
    (20, 17), // KEY_T
    (21, 16), // KEY_Y
    (22, 32), // KEY_U
    (23, 34), // KEY_I
    (24, 31), // KEY_O
    (25, 35), // KEY_P
    (26, 33), // KEY_LEFTBRACE ([)
    (27, 30), // KEY_RIGHTBRACE (])
    (43, 42), // KEY_BACKSLASH (\)

    // Home row
    (58, 57), // KEY_CAPSLOCK
    (30, 0),  // KEY_A
    (31, 1),  // KEY_S
    (32, 2),  // KEY_D
    (33, 3),  // KEY_F
    (34, 5),  // KEY_G
    (35, 4),  // KEY_H
    (36, 38), // KEY_J
    (37, 40), // KEY_K
    (38, 37), // KEY_L
    (39, 41), // KEY_SEMICOLON (;)
    (40, 39), // KEY_APOSTROPHE (')
    (28, 36), // KEY_ENTER

    // Bottom row
    (42, 56), // KEY_LEFTSHIFT
    (44, 6),  // KEY_Z
    (45, 7),  // KEY_X
    (46, 8),  // KEY_C
    (47, 9),  // KEY_V
    (48, 11), // KEY_B
    (49, 45), // KEY_N
    (50, 46), // KEY_M
    (51, 43), // KEY_COMMA (,)
    (52, 47), // KEY_DOT (.)
    (53, 44), // KEY_SLASH (/)
    (54, 60), // KEY_RIGHTSHIFT

    // Bottom modifiers & space
    (29, 59),  // KEY_LEFTCTRL
    (125, 55), // KEY_LEFTMETA (Super -> Command)
    (56, 58),  // KEY_LEFTALT (Alt -> Option)
    (57, 49),  // KEY_SPACE
    (100, 61), // KEY_RIGHTALT
    (126, 54), // KEY_RIGHTMETA
    (97, 62),  // KEY_RIGHTCTRL

    // Navigation cluster
    (111, 117), // KEY_DELETE (Forward Delete)
    (102, 115), // KEY_HOME
    (107, 119), // KEY_END
    (104, 116), // KEY_PAGEUP
    (109, 121), // KEY_PAGEDOWN
    (105, 123), // KEY_LEFT
    (106, 124), // KEY_RIGHT
    (108, 125), // KEY_DOWN
    (103, 126), // KEY_UP

    // Numeric Keypad
    (69, 71),  // KEY_NUMLOCK -> Keypad Clear
    (98, 75),  // KEY_KPSLASH
    (55, 67),  // KEY_KPASTERISK
    (74, 78),  // KEY_KPMINUS
    (78, 69),  // KEY_KPPLUS
    (96, 76),  // KEY_KPENTER
    (83, 65),  // KEY_KPDOT
    (117, 81), // KEY_KPEQUAL
    (82, 82),  // KEY_KP0
    (79, 83),  // KEY_KP1
    (80, 84),  // KEY_KP2
    (81, 85),  // KEY_KP3
    (75, 86),  // KEY_KP4
    (76, 87),  // KEY_KP5
    (77, 88),  // KEY_KP6
    (71, 89),  // KEY_KP7
    (72, 91),  // KEY_KP8
    (73, 92),  // KEY_KP9
];

/// Converts a Linux `evdev` hardware keycode (e.g. `30` for `KEY_A`) to wire `CGKeyCode`.
pub fn evdev_to_cg_keycode(evdev: u16) -> Option<u32> {
    EVDEV_TO_CG_PAIRS
        .iter()
        .find(|&&(ev, _)| ev == evdev)
        .map(|&(_, cg)| cg)
}

/// Converts an X11 hardware keycode (`evdev + 8`, as reported by GDK4 on both X11 and Wayland!)
/// to wire `CGKeyCode`.
pub fn x11_keycode_to_cg_keycode(x11_keycode: u32) -> Option<u32> {
    if x11_keycode < 8 || x11_keycode > u16::MAX as u32 {
        return None;
    }
    evdev_to_cg_keycode((x11_keycode - 8) as u16)
}

/// Converts wire `CGKeyCode` to Linux `evdev` hardware keycode.
pub fn cg_keycode_to_evdev(cg_keycode: u32) -> Option<u16> {
    EVDEV_TO_CG_PAIRS
        .iter()
        .find(|&&(_, cg)| cg == cg_keycode)
        .map(|&(ev, _)| ev)
}

/// Converts wire `CGKeyCode` to X11 hardware keycode (`evdev + 8`, for `XTestFakeKeyEvent`).
pub fn cg_keycode_to_x11_keycode(cg_keycode: u32) -> Option<u8> {
    cg_keycode_to_evdev(cg_keycode).and_then(|ev| u8::try_from(ev + 8).ok())
}

/// Returns true if `evdev` is a pure modifier key (`Shift`, `Ctrl`, `Alt`, `Super`).
pub fn is_modifier_evdev(evdev: u16) -> bool {
    matches!(evdev, 29 | 42 | 54 | 56 | 97 | 100 | 125 | 126)
}

/// Builds OpenUU wire modifier bitmask from active local modifiers (`shift, ctrl, alt, super_meta`).
/// When `map_ctrl_to_mac_cmd` is true (e.g. controlling a macOS Host from Linux), `Ctrl` and `Super`
/// swap roles so `Ctrl+C/V/Z/S/W` trigger macOS `⌘+C/V/Z/S/W` naturally.
pub fn build_client_modifiers(
    shift: bool,
    ctrl: bool,
    alt: bool,
    super_meta: bool,
    map_ctrl_to_mac_cmd: bool,
) -> u32 {
    let mut mask = 0u32;
    if shift {
        mask |= MOD_SHIFT;
    }
    if alt {
        mask |= MOD_ALT;
    }
    if map_ctrl_to_mac_cmd {
        if ctrl {
            mask |= MOD_CMD;
        }
        if super_meta {
            mask |= MOD_CTRL;
        }
    } else {
        if ctrl {
            mask |= MOD_CTRL;
        }
        if super_meta {
            mask |= MOD_CMD;
        }
    }
    mask
}

/// Normalizes incoming wire `modifiers` for a Linux Host:
/// When a macOS / iOS client presses `⌘+C/V/A/Z/S/F` (`MOD_CMD` without `MOD_CTRL`),
/// map `MOD_CMD` onto Linux `Ctrl` unless it's a pure `Super` tap (`cg_keycode == 55 || 54`).
pub fn normalize_host_modifiers_for_linux(cg_keycode: u32, wire_modifiers: u32) -> (bool, bool, bool, bool) {
    let shift = (wire_modifiers & MOD_SHIFT) != 0;
    let mut ctrl = (wire_modifiers & MOD_CTRL) != 0;
    let alt = (wire_modifiers & MOD_ALT) != 0;
    let mut super_meta = (wire_modifiers & MOD_CMD) != 0;

    let is_super_key = matches!(cg_keycode, 54 | 55);
    if super_meta && !ctrl && !is_super_key {
        // Translate macOS Command+Key shortcuts (Cmd+C, Cmd+V, Cmd+Plus/Minus) to Linux Ctrl+Key
        ctrl = true;
        super_meta = false;
    }
    (shift, ctrl, alt, super_meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all_mapped_keys() {
        for &(ev, cg) in EVDEV_TO_CG_PAIRS {
            assert_eq!(evdev_to_cg_keycode(ev), Some(cg), "evdev {ev}");
            assert_eq!(cg_keycode_to_evdev(cg), Some(ev), "cg {cg}");
            assert_eq!(x11_keycode_to_cg_keycode(ev as u32 + 8), Some(cg));
        }
    }

    #[test]
    fn ctrl_command_adaptation_both_directions() {
        let mac_target = build_client_modifiers(false, true, false, false, true);
        assert_eq!(mac_target, MOD_CMD);

        let linux_target = build_client_modifiers(false, true, false, false, false);
        assert_eq!(linux_target, MOD_CTRL);

        // macOS client sending Cmd+C (cg=8, MOD_CMD) -> Linux Host presses Ctrl+C
        let (shift, ctrl, alt, meta) = normalize_host_modifiers_for_linux(8, MOD_CMD);
        assert!(!shift && ctrl && !alt && !meta);
    }
}
