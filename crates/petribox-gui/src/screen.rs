//! The guest's screen in the window: where it is drawn, how the pointer maps
//! onto it, and the keys held down in the guest.

use crate::vnc::keys;
use eframe::egui::{Event, Key, Modifiers, Pos2, Rect, vec2};

/// Where a guest screen of `guest` pixels is drawn inside `space` (logical
/// points): as large as fits with its shape kept, centred, with its edges on
/// whole physical pixels. With `actual`, one guest pixel is one physical
/// pixel, and the screen may be larger than `space`.
pub fn fit(space: Rect, guest: (u16, u16), pixels_per_point: f32, actual: bool) -> Rect {
    let ppp = pixels_per_point.max(0.1);
    let guest_px = vec2(f32::from(guest.0), f32::from(guest.1));
    let room_px = space.size() * ppp;
    let scale = if actual {
        1.0
    } else {
        (room_px.x / guest_px.x)
            .min(room_px.y / guest_px.y)
            .max(0.0)
    };
    let size_px = vec2((guest_px.x * scale).floor(), (guest_px.y * scale).floor());
    let mut min_px = (space.center().to_vec2() * ppp - size_px / 2.0).round();
    if !actual {
        // Rounding never moves the screen out of its space.
        let lowest = (space.min.to_vec2() * ppp).ceil();
        min_px = min_px.max(lowest);
    }
    Rect::from_min_size((min_px / ppp).to_pos2(), size_px / ppp)
}

/// The guest pixel under `pos`, or `None` outside the drawn screen `view`.
pub fn to_guest(pos: Pos2, view: Rect, guest: (u16, u16)) -> Option<(u16, u16)> {
    let inside =
        pos.x >= view.min.x && pos.x < view.max.x && pos.y >= view.min.y && pos.y < view.max.y;
    if !inside || guest.0 == 0 || guest.1 == 0 {
        return None;
    }
    // In f64, with a hair added, so the exact centre never rounds down.
    let axis = |at: f32, start: f32, length: f32, pixels: u16| {
        let fraction = f64::from(at - start) / f64::from(length);
        let pixel = (fraction * f64::from(pixels) + 1e-3).floor();
        (pixel.max(0.0) as u16).min(pixels - 1)
    };
    Some((
        axis(pos.x, view.min.x, view.width(), guest.0),
        axis(pos.y, view.min.y, view.height(), guest.1),
    ))
}

/// A key as the guest gets it: its X keysym and its XT scan code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct GuestKey {
    pub keysym: u32,
    pub scancode: u32,
}

pub const SHIFT: GuestKey = GuestKey {
    keysym: 0xffe1,
    scancode: 0x2a,
};
pub const CTRL: GuestKey = GuestKey {
    keysym: 0xffe3,
    scancode: 0x1d,
};
pub const ALT: GuestKey = GuestKey {
    keysym: 0xffe9,
    scancode: 0x38,
};
/// The Windows key.
pub const SUPER: GuestKey = GuestKey {
    keysym: 0xffeb,
    scancode: 0xdb,
};
pub const DELETE: GuestKey = GuestKey {
    keysym: 0xffff,
    scancode: 0xd3,
};
pub const TAB: GuestKey = GuestKey {
    keysym: 0xff09,
    scancode: 0x0f,
};

impl GuestKey {
    /// The same key on the keyboard, whatever character Shift makes of it.
    fn same_key(self, other: GuestKey) -> bool {
        if self.scancode == 0 || other.scancode == 0 {
            self.keysym == other.keysym
        } else {
            self.scancode == other.scancode
        }
    }
}

/// One key going down (`true`) or up in the guest.
pub type KeyEvent = (bool, GuestKey);

/// The keys held down in the guest. Keys reach the guest only while its
/// screen has the focus; when the focus leaves, every held key is released,
/// so none sticks.
#[derive(Default)]
pub struct Keyboard {
    held: Vec<GuestKey>,
    modifiers: Modifiers,
}

impl Keyboard {
    /// What to send the guest for one frame of input.
    pub fn events(
        &mut self,
        focused: bool,
        events: &[Event],
        modifiers: Modifiers,
    ) -> Vec<KeyEvent> {
        let mut out = Vec::new();
        if !focused {
            out.extend(self.held.drain(..).rev().map(|k| (false, k)));
            self.modifiers = Modifiers::NONE;
            return out;
        }
        // egui reports Shift, Ctrl and Alt as a state, never as key events.
        // Each key carries the state it was pressed with, so a Shift held
        // only between two frames still reaches the guest.
        for event in events {
            match event {
                Event::Key {
                    key,
                    physical_key,
                    pressed,
                    modifiers: with,
                    ..
                } => {
                    self.sync_modifiers(*with, &mut out);
                    let Some(mut k) = guest_key(physical_key.unwrap_or(*key)) else {
                        continue;
                    };
                    // QEMU syncs the guest's Caps Lock to the letter's keysym,
                    // so a letter typed with Shift goes as its capital.
                    if self.modifiers.shift
                        && (u32::from(b'a')..=u32::from(b'z')).contains(&k.keysym)
                    {
                        k.keysym -= 0x20;
                    }
                    if *pressed {
                        self.press(k, &mut out);
                    } else {
                        self.release(k, &mut out);
                    }
                }
                // egui turns Ctrl+C, Ctrl+X and Ctrl+V into these; the guest
                // gets the keys. The host's clipboard is never sent.
                // These carry no modifiers of their own.
                Event::Copy => {
                    self.sync_modifiers(modifiers, &mut out);
                    self.tap(Key::C, &mut out);
                }
                Event::Cut => {
                    self.sync_modifiers(modifiers, &mut out);
                    self.tap(Key::X, &mut out);
                }
                Event::Paste(_) => {
                    self.sync_modifiers(modifiers, &mut out);
                    self.tap(Key::V, &mut out);
                }
                _ => {}
            }
        }
        self.sync_modifiers(modifiers, &mut out);
        out
    }

    fn sync_modifiers(&mut self, modifiers: Modifiers, out: &mut Vec<KeyEvent>) {
        let was = self.modifiers;
        for (before, now, key) in [
            (was.shift, modifiers.shift, SHIFT),
            (was.ctrl, modifiers.ctrl, CTRL),
            (was.alt, modifiers.alt, ALT),
        ] {
            if now && !before {
                self.press(key, out);
            } else if before && !now {
                self.release(key, out);
            }
        }
        self.modifiers = modifiers;
    }

    /// A key repeat sends the key down again, as a keyboard does.
    fn press(&mut self, key: GuestKey, out: &mut Vec<KeyEvent>) {
        if !self.held.iter().any(|k| k.same_key(key)) {
            self.held.push(key);
        }
        out.push((true, key));
    }

    /// Lets go of the key as it was pressed, whatever Shift does now.
    fn release(&mut self, key: GuestKey, out: &mut Vec<KeyEvent>) {
        if let Some(i) = self.held.iter().position(|k| k.same_key(key)) {
            out.push((false, self.held.remove(i)));
        }
    }

    fn tap(&mut self, key: Key, out: &mut Vec<KeyEvent>) {
        if let Some(k) = guest_key(key) {
            out.extend([(true, k), (false, k)]);
        }
    }

    #[cfg(test)]
    pub fn held(&self) -> &[GuestKey] {
        &self.held
    }
}

/// A key combination pressed and let go: downs in order, ups in reverse.
pub fn combo(keys: &[GuestKey]) -> Vec<KeyEvent> {
    let downs = keys.iter().map(|k| (true, *k));
    let ups = keys.iter().rev().map(|k| (false, *k));
    downs.chain(ups).collect()
}

fn guest_key(key: Key) -> Option<GuestKey> {
    let (keysym, scancode) = (keys::keysym(key), keys::scancode(key));
    if keysym.is_none() && scancode.is_none() {
        return None;
    }
    Some(GuestKey {
        keysym: keysym.unwrap_or(0),
        scancode: scancode.unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    const SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.0];

    fn check_view(space: Rect, guest: (u16, u16), ppp: f32) {
        let view = fit(space, guest, ppp, false);
        let (w, h) = (f32::from(guest.0), f32::from(guest.1));
        assert!(
            space.expand(0.01).contains_rect(view),
            "{view:?} in {space:?} at {ppp}"
        );
        assert!(
            ((view.width() / view.height()) - w / h).abs() < 0.01,
            "shape kept: {view:?}"
        );
        // Edges on whole physical pixels.
        for edge in [view.min.x, view.min.y, view.max.x, view.max.y] {
            let px = edge * ppp;
            assert!((px - px.round()).abs() < 0.01, "{edge} at {ppp}");
        }
        let last = (guest.0 - 1, guest.1 - 1);
        assert_eq!(to_guest(view.min, view, guest), Some((0, 0)));
        let inside = 0.25 / ppp;
        assert_eq!(
            to_guest(view.max - vec2(inside, inside), view, guest),
            Some(last)
        );
        assert_eq!(
            to_guest(pos2(view.max.x - inside, view.min.y), view, guest),
            Some((last.0, 0))
        );
        assert_eq!(
            to_guest(pos2(view.min.x, view.max.y - inside), view, guest),
            Some((0, last.1))
        );
        assert_eq!(
            to_guest(view.center(), view, guest),
            Some((guest.0 / 2, guest.1 / 2))
        );
        for outside in [
            view.min - vec2(1.0, 0.0),
            view.min - vec2(0.0, 1.0),
            view.max,
            pos2(view.max.x + 1.0, view.center().y),
            pos2(view.center().x, view.max.y + 1.0),
        ] {
            assert_eq!(to_guest(outside, view, guest), None, "{outside:?}");
        }
    }

    #[test]
    fn pointer_maps_to_guest_pixels_at_any_scale() {
        for ppp in SCALES {
            for guest in [(1920, 1080), (1024, 768)] {
                // Wider than the guest: bars left and right.
                check_view(
                    Rect::from_min_size(pos2(0.0, 36.0), vec2(1400.0, 600.0)),
                    guest,
                    ppp,
                );
                // Taller than the guest: bars above and below.
                check_view(
                    Rect::from_min_size(pos2(0.0, 36.0), vec2(700.0, 900.0)),
                    guest,
                    ppp,
                );
            }
        }
    }

    #[test]
    fn at_actual_size_each_physical_pixel_is_one_guest_pixel() {
        for ppp in SCALES {
            let space = Rect::from_min_size(pos2(0.0, 36.0), vec2(2000.0, 1500.0));
            let view = fit(space, (1920, 1080), ppp, true);
            assert!(
                (view.width() * ppp - 1920.0).abs() < 0.01,
                "{view:?} at {ppp}"
            );
            assert!(
                (view.height() * ppp - 1080.0).abs() < 0.01,
                "{view:?} at {ppp}"
            );
            for px in [0u16, 1, 2, 959, 1918, 1919] {
                let centre = view.min + vec2((f32::from(px) + 0.5) / ppp, 0.5 / ppp);
                assert_eq!(
                    to_guest(centre, view, (1920, 1080)),
                    Some((px, 0)),
                    "{px} at {ppp}"
                );
            }
        }
    }

    #[test]
    fn a_window_with_no_room_maps_nothing() {
        let view = fit(
            Rect::from_min_size(Pos2::ZERO, vec2(0.0, 0.0)),
            (1920, 1080),
            1.0,
            false,
        );
        assert_eq!(to_guest(view.min, view, (1920, 1080)), None);
    }

    fn key(key: Key, pressed: bool) -> Event {
        Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    fn guest(k: Key) -> GuestKey {
        GuestKey {
            keysym: keys::keysym(k).unwrap(),
            scancode: keys::scancode(k).unwrap(),
        }
    }

    #[test]
    fn keys_go_to_the_guest_only_while_the_screen_has_the_focus() {
        let mut kb = Keyboard::default();
        let none = Modifiers::NONE;
        assert_eq!(kb.events(false, &[key(Key::A, true)], none), []);
        assert_eq!(
            kb.events(true, &[key(Key::A, true)], none),
            [(true, guest(Key::A))]
        );
        assert_eq!(kb.held(), [guest(Key::A)]);
        assert_eq!(
            kb.events(true, &[key(Key::A, false)], none),
            [(false, guest(Key::A))]
        );
        assert_eq!(
            kb.events(true, &[key(Key::A, false)], none),
            [],
            "an up without a down"
        );
    }

    #[test]
    fn losing_the_focus_releases_every_held_key() {
        let mut kb = Keyboard::default();
        let ctrl = Modifiers::CTRL;
        let with_ctrl = |k| Event::Key {
            key: k,
            physical_key: Some(k),
            pressed: true,
            repeat: false,
            modifiers: ctrl,
        };
        let sent = kb.events(true, &[with_ctrl(Key::A), with_ctrl(Key::B)], ctrl);
        assert_eq!(
            sent,
            [(true, CTRL), (true, guest(Key::A)), (true, guest(Key::B))]
        );
        let mut released = kb.events(false, &[], ctrl);
        released.sort();
        let mut expected = vec![
            (false, CTRL),
            (false, guest(Key::A)),
            (false, guest(Key::B)),
        ];
        expected.sort();
        assert_eq!(released, expected);
        assert!(kb.held().is_empty());
        assert_eq!(kb.events(false, &[], ctrl), [], "nothing twice");
        // Back in focus with Ctrl still down: it is pressed again.
        assert_eq!(kb.events(true, &[], ctrl), [(true, CTRL)]);
    }

    #[test]
    fn a_fast_shift_inside_one_frame_still_reaches_the_guest() {
        let mut kb = Keyboard::default();
        let with = |k, pressed, modifiers| Event::Key {
            key: k,
            physical_key: Some(k),
            pressed,
            repeat: false,
            modifiers,
        };
        let shift = Modifiers::SHIFT;
        let events = [with(Key::M, true, shift), with(Key::M, false, shift)];
        let big_m = GuestKey {
            keysym: u32::from(b'M'),
            ..guest(Key::M)
        };
        assert_eq!(
            kb.events(true, &events, Modifiers::NONE),
            [(true, SHIFT), (true, big_m), (false, big_m), (false, SHIFT)]
        );
        let ctrl_alt = Modifiers {
            ctrl: true,
            alt: true,
            ..Modifiers::NONE
        };
        let events = [with(Key::T, true, ctrl_alt), with(Key::T, false, ctrl_alt)];
        assert_eq!(
            kb.events(true, &events, Modifiers::NONE),
            [
                (true, CTRL),
                (true, ALT),
                (true, guest(Key::T)),
                (false, guest(Key::T)),
                (false, CTRL),
                (false, ALT)
            ]
        );
    }

    /// QEMU turns Caps Lock on in the guest when a letter's keysym does not
    /// match the Shift it sees, so a capital is sent as the capital keysym.
    #[test]
    fn letters_typed_with_shift_are_capitals() {
        let mut kb = Keyboard::default();
        let key = |k, pressed, modifiers| Event::Key {
            key: k,
            physical_key: Some(k),
            pressed,
            repeat: false,
            modifiers,
        };
        let shift = Modifiers::SHIFT;
        let sent = kb.events(true, &[key(Key::A, true, shift)], shift);
        assert_eq!(sent[1].1.keysym, u32::from(b'A'));
        // Shift let go before the letter: the release still matches the press.
        let sent = kb.events(
            true,
            &[key(Key::A, false, Modifiers::NONE)],
            Modifiers::NONE,
        );
        assert_eq!(
            sent,
            [
                (false, SHIFT),
                (
                    false,
                    GuestKey {
                        keysym: u32::from(b'A'),
                        ..guest(Key::A)
                    }
                )
            ]
        );
        assert!(kb.held().is_empty());
        // Digits keep their keysym; Shift picks the symbol in the guest.
        let sent = kb.events(true, &[key(Key::Num1, true, shift)], shift);
        assert_eq!(sent.last().unwrap().1, guest(Key::Num1));
    }

    #[test]
    fn modifiers_follow_their_state() {
        let mut kb = Keyboard::default();
        let both = Modifiers {
            shift: true,
            alt: true,
            ..Modifiers::NONE
        };
        assert_eq!(kb.events(true, &[], both), [(true, SHIFT), (true, ALT)]);
        assert_eq!(kb.events(true, &[], Modifiers::ALT), [(false, SHIFT)]);
        assert_eq!(kb.events(true, &[], Modifiers::NONE), [(false, ALT)]);
    }

    #[test]
    fn copy_cut_and_paste_reach_the_guest_as_keys() {
        let mut kb = Keyboard::default();
        let ctrl = Modifiers::CTRL;
        assert_eq!(
            kb.events(true, &[Event::Copy], ctrl),
            [(true, CTRL), (true, guest(Key::C)), (false, guest(Key::C))]
        );
        assert_eq!(
            kb.events(true, &[Event::Cut], ctrl),
            [(true, guest(Key::X)), (false, guest(Key::X))]
        );
        assert_eq!(
            kb.events(true, &[Event::Paste("host text".into())], ctrl),
            [(true, guest(Key::V)), (false, guest(Key::V))],
            "the host's clipboard text is not sent"
        );
    }

    #[test]
    fn combinations_press_in_order_and_release_in_reverse() {
        assert_eq!(
            combo(&[CTRL, ALT, DELETE]),
            [
                (true, CTRL),
                (true, ALT),
                (true, DELETE),
                (false, DELETE),
                (false, ALT),
                (false, CTRL)
            ]
        );
        assert_eq!(DELETE, guest(Key::Delete));
        assert_eq!(TAB, guest(Key::Tab));
    }
}
