//! The keys of the Controls tab: the window's physical keys (`winit` `KeyCode`) and the DirectInput scan codes the
//! key bindings use (`dragonage::gui_options::KEY_BINDINGS`, the exe's codes). A key the table does not list can
//! not be bound.

use winit::keyboard::KeyCode;

/// Each window key with its DirectInput scan code (the code the Controls tab shows and the config file keeps).
const KEYS: &[(KeyCode, u32)] = &[
    (KeyCode::Escape, 0x01),
    (KeyCode::Digit1, 0x02),
    (KeyCode::Digit2, 0x03),
    (KeyCode::Digit3, 0x04),
    (KeyCode::Digit4, 0x05),
    (KeyCode::Digit5, 0x06),
    (KeyCode::Digit6, 0x07),
    (KeyCode::Digit7, 0x08),
    (KeyCode::Digit8, 0x09),
    (KeyCode::Digit9, 0x0a),
    (KeyCode::Digit0, 0x0b),
    (KeyCode::Minus, 0x0c),
    (KeyCode::Equal, 0x0d),
    (KeyCode::Backspace, 0x0e),
    (KeyCode::Tab, 0x0f),
    (KeyCode::KeyQ, 0x10),
    (KeyCode::KeyW, 0x11),
    (KeyCode::KeyE, 0x12),
    (KeyCode::KeyR, 0x13),
    (KeyCode::KeyT, 0x14),
    (KeyCode::KeyY, 0x15),
    (KeyCode::KeyU, 0x16),
    (KeyCode::KeyI, 0x17),
    (KeyCode::KeyO, 0x18),
    (KeyCode::KeyP, 0x19),
    (KeyCode::BracketLeft, 0x1a),
    (KeyCode::BracketRight, 0x1b),
    (KeyCode::Enter, 0x1c),
    (KeyCode::ControlLeft, 0x1d),
    (KeyCode::KeyA, 0x1e),
    (KeyCode::KeyS, 0x1f),
    (KeyCode::KeyD, 0x20),
    (KeyCode::KeyF, 0x21),
    (KeyCode::KeyG, 0x22),
    (KeyCode::KeyH, 0x23),
    (KeyCode::KeyJ, 0x24),
    (KeyCode::KeyK, 0x25),
    (KeyCode::KeyL, 0x26),
    (KeyCode::Semicolon, 0x27),
    (KeyCode::Quote, 0x28),
    (KeyCode::Backquote, 0x29),
    (KeyCode::ShiftLeft, 0x2a),
    (KeyCode::Backslash, 0x2b),
    (KeyCode::KeyZ, 0x2c),
    (KeyCode::KeyX, 0x2d),
    (KeyCode::KeyC, 0x2e),
    (KeyCode::KeyV, 0x2f),
    (KeyCode::KeyB, 0x30),
    (KeyCode::KeyN, 0x31),
    (KeyCode::KeyM, 0x32),
    (KeyCode::Comma, 0x33),
    (KeyCode::Period, 0x34),
    (KeyCode::Slash, 0x35),
    (KeyCode::ShiftRight, 0x36),
    (KeyCode::AltLeft, 0x38),
    (KeyCode::Space, 0x39),
    (KeyCode::CapsLock, 0x3a),
    (KeyCode::F1, 0x3b),
    (KeyCode::F2, 0x3c),
    (KeyCode::F3, 0x3d),
    (KeyCode::F4, 0x3e),
    (KeyCode::F5, 0x3f),
    (KeyCode::F6, 0x40),
    (KeyCode::F7, 0x41),
    (KeyCode::F8, 0x42),
    (KeyCode::F9, 0x43),
    (KeyCode::F10, 0x44),
    (KeyCode::F11, 0x57),
    (KeyCode::F12, 0x58),
    (KeyCode::Home, 0xc7),
    (KeyCode::ArrowUp, 0xc8),
    (KeyCode::PageUp, 0xc9),
    (KeyCode::ArrowLeft, 0xcb),
    (KeyCode::ArrowRight, 0xcd),
    (KeyCode::End, 0xcf),
    (KeyCode::ArrowDown, 0xd0),
    (KeyCode::PageDown, 0xd1),
    (KeyCode::Insert, 0xd2),
    (KeyCode::Delete, 0xd3),
    (KeyCode::NumpadDivide, 0xb5),
];

/// The DirectInput scan code of a window key, None for a key the table does not list.
pub fn scan_code(code: KeyCode) -> Option<u32> {
    KEYS.iter()
        .find(|(key, _)| *key == code)
        .map(|(_, scan)| *scan)
}

/// The window key of a DirectInput scan code (the inverse of [`scan_code`]).
pub fn key_code(scan: u32) -> Option<KeyCode> {
    KEYS.iter().find(|(_, s)| *s == scan).map(|(key, _)| *key)
}

/// The window key with this name (`KeyJ`, `F5`, as the script's `keypress` names it).
pub fn from_name(name: &str) -> Option<KeyCode> {
    KEYS.iter()
        .map(|(key, _)| *key)
        .find(|key| format!("{key:?}") == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_code_and_its_key_round_trip() {
        assert_eq!(scan_code(KeyCode::KeyJ), Some(0x24));
        assert_eq!(key_code(0x24), Some(KeyCode::KeyJ));
        assert_eq!(from_name("KeyJ"), Some(KeyCode::KeyJ));
        assert_eq!(from_name("Nope"), None);
    }
}
