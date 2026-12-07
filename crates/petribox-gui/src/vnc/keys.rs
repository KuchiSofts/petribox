//! Keys as the guest sees them: XT scan codes (set 1) for QEMU's extended key
//! event, which needs no keyboard layout, and X keysyms as a fallback.

use eframe::egui::Key;

/// The scan code of `key`, with extended keys as `0x80 | code`, which is how
/// QEMU writes the 0xE0 prefix.
pub fn scancode(key: Key) -> Option<u32> {
    use Key::*;
    let code = match key {
        Escape => 0x01,
        Num1 => 0x02,
        Num2 => 0x03,
        Num3 => 0x04,
        Num4 => 0x05,
        Num5 => 0x06,
        Num6 => 0x07,
        Num7 => 0x08,
        Num8 => 0x09,
        Num9 => 0x0A,
        Num0 => 0x0B,
        Minus => 0x0C,
        Equals => 0x0D,
        Backspace => 0x0E,
        Tab => 0x0F,
        Q => 0x10,
        W => 0x11,
        E => 0x12,
        R => 0x13,
        T => 0x14,
        Y => 0x15,
        U => 0x16,
        I => 0x17,
        O => 0x18,
        P => 0x19,
        OpenBracket => 0x1A,
        CloseBracket => 0x1B,
        Enter => 0x1C,
        ControlLeft => 0x1D,
        A => 0x1E,
        S => 0x1F,
        D => 0x20,
        F => 0x21,
        G => 0x22,
        H => 0x23,
        J => 0x24,
        K => 0x25,
        L => 0x26,
        Semicolon => 0x27,
        Quote => 0x28,
        Backtick => 0x29,
        ShiftLeft => 0x2A,
        Backslash => 0x2B,
        Z => 0x2C,
        X => 0x2D,
        C => 0x2E,
        V => 0x2F,
        B => 0x30,
        N => 0x31,
        M => 0x32,
        Comma => 0x33,
        Period => 0x34,
        Slash => 0x35,
        ShiftRight => 0x36,
        AltLeft => 0x38,
        Space => 0x39,
        CapsLock => 0x3A,
        F1 => 0x3B,
        F2 => 0x3C,
        F3 => 0x3D,
        F4 => 0x3E,
        F5 => 0x3F,
        F6 => 0x40,
        F7 => 0x41,
        F8 => 0x42,
        F9 => 0x43,
        F10 => 0x44,
        NumLock => 0x45,
        ScrollLock => 0x46,
        IntlBackslash => 0x56,
        F11 => 0x57,
        F12 => 0x58,
        // Extended keys, 0xE0 then the code, written as 0x80 | code.
        ControlRight => 0x9D,
        AltRight => 0xB8,
        PrintScreen => 0xB7,
        Home => 0xC7,
        ArrowUp => 0xC8,
        PageUp => 0xC9,
        ArrowLeft => 0xCB,
        ArrowRight => 0xCD,
        End => 0xCF,
        ArrowDown => 0xD0,
        PageDown => 0xD1,
        Insert => 0xD2,
        Delete => 0xD3,
        SuperLeft => 0xDB,
        SuperRight => 0xDC,
        Menu => 0xDD,
        _ => return None,
    };
    Some(code)
}

/// The X keysym of `key`, for servers without QEMU's extended key event.
pub fn keysym(key: Key) -> Option<u32> {
    use Key::*;
    let letters = [
        A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    ];
    if let Some(i) = letters.iter().position(|k| *k == key) {
        return Some(u32::from(b'a') + i as u32);
    }
    let digits = [Num0, Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9];
    if let Some(i) = digits.iter().position(|k| *k == key) {
        return Some(u32::from(b'0') + i as u32);
    }
    let functions = [F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12];
    if let Some(i) = functions.iter().position(|k| *k == key) {
        return Some(0xffbe + i as u32);
    }
    let sym = match key {
        Escape => 0xff1b,
        Minus => u32::from(b'-'),
        Equals => u32::from(b'='),
        Backspace => 0xff08,
        Tab => 0xff09,
        OpenBracket => u32::from(b'['),
        CloseBracket => u32::from(b']'),
        Enter => 0xff0d,
        ControlLeft => 0xffe3,
        ControlRight => 0xffe4,
        Semicolon => u32::from(b';'),
        Quote => u32::from(b'\''),
        Backtick => u32::from(b'`'),
        ShiftLeft => 0xffe1,
        ShiftRight => 0xffe2,
        Backslash | IntlBackslash => u32::from(b'\\'),
        Comma => u32::from(b','),
        Period => u32::from(b'.'),
        Slash => u32::from(b'/'),
        AltLeft => 0xffe9,
        AltRight => 0xffea,
        Space => u32::from(b' '),
        CapsLock => 0xffe5,
        NumLock => 0xff7f,
        ScrollLock => 0xff14,
        PrintScreen => 0xff61,
        Home => 0xff50,
        ArrowLeft => 0xff51,
        ArrowUp => 0xff52,
        ArrowRight => 0xff53,
        ArrowDown => 0xff54,
        PageUp => 0xff55,
        PageDown => 0xff56,
        End => 0xff57,
        Insert => 0xff63,
        Delete => 0xffff,
        SuperLeft => 0xffeb,
        SuperRight => 0xffec,
        Menu => 0xff67,
        _ => return None,
    };
    Some(sym)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scancodes_for_letters_arrows_and_the_windows_key() {
        assert_eq!(scancode(Key::A), Some(0x1E));
        assert_eq!(scancode(Key::Q), Some(0x10));
        assert_eq!(scancode(Key::M), Some(0x32));
        assert_eq!(scancode(Key::Num1), Some(0x02));
        assert_eq!(scancode(Key::Num0), Some(0x0B));
        assert_eq!(scancode(Key::Enter), Some(0x1C));
        assert_eq!(scancode(Key::ArrowLeft), Some(0xCB));
        assert_eq!(scancode(Key::ArrowUp), Some(0xC8));
        assert_eq!(scancode(Key::Delete), Some(0xD3));
        assert_eq!(scancode(Key::SuperLeft), Some(0xDB));
        assert_eq!(scancode(Key::ControlRight), Some(0x9D));
        assert_eq!(scancode(Key::F12), Some(0x58));
        assert_eq!(scancode(Key::BrowserBack), None);
    }

    #[test]
    fn keysyms_for_the_same_keys() {
        assert_eq!(keysym(Key::A), Some(u32::from(b'a')));
        assert_eq!(keysym(Key::Num0), Some(u32::from(b'0')));
        assert_eq!(keysym(Key::Enter), Some(0xff0d));
        assert_eq!(keysym(Key::ArrowLeft), Some(0xff51));
        assert_eq!(keysym(Key::SuperLeft), Some(0xffeb));
        assert_eq!(keysym(Key::F1), Some(0xffbe));
    }

    #[test]
    fn every_key_with_a_scancode_has_a_keysym() {
        for key in Key::ALL {
            if scancode(*key).is_some() {
                assert!(keysym(*key).is_some(), "{key:?}");
            }
        }
    }
}
