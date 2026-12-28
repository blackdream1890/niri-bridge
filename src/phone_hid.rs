// SPDX-License-Identifier: GPL-3.0-or-later
//! Convert a single active input source to two independent Android HID devices.
//! The AOA device ID is sent separately, never prepended to the report bytes.
use crate::{
    protocol::{Axis, InputEvent},
    touchpad::{Descriptor, Event, Kind},
};

pub const KEYBOARD: u16 = 1;
pub const MOUSE: u16 = 2;

// USB HID 1.11, Appendix B. Keyboard page usages include the international keys.
// No LED output reports: the Android accessory channel is host-to-phone only.
#[rustfmt::skip]
const KEYBOARD_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, // Generic desktop / keyboard
    0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, // Eight modifier bits
    0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02,
    0x75, 0x08, 0x95, 0x01, 0x81, 0x01, // Reserved byte
    0x19, 0x00, 0x29, 0xa4, 0x26, 0xa4, 0x00,
    0x95, 0x06, 0x81, 0x00, // Six simultaneous key usages
    0xc0,
];

#[rustfmt::skip]
const MOUSE_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, // Generic desktop / mouse
    0x09, 0x01, 0xa1, 0x00, // Pointer
    0x05, 0x09, 0x19, 0x01, 0x29, 0x05, // Five buttons and three padding bits
    0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x05, 0x81, 0x02,
    0x95, 0x03, 0x81, 0x01,
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x38, // X, Y, wheel
    0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x03, 0x81, 0x06,
    0x05, 0x0c, 0x0a, 0x38, 0x02, 0x95, 0x01, 0x81, 0x06, // Consumer AC Pan
    0xc0, 0xc0,
];

pub const DESCRIPTORS: &[(u16, &[u8])] =
    &[(KEYBOARD, KEYBOARD_DESCRIPTOR), (MOUSE, MOUSE_DESCRIPTOR)];

pub struct Report {
    pub id: u16,
    pub data: Vec<u8>,
}

fn keyboard(keys: [u8; 8]) -> Report {
    Report {
        id: KEYBOARD,
        data: keys.to_vec(),
    }
}

fn mouse(buttons: u8, movement: [i8; 4]) -> Report {
    let [x, y, wheel, pan] = movement;
    Report {
        id: MOUSE,
        data: vec![buttons, x as u8, y as u8, wheel as u8, pan as u8],
    }
}

const SHIFT: u8 = 0x02;
const ALT: u8 = 0x04;
const META: u8 = 0x08;
const TAB: u8 = 0x2b;

// Linux evdev -> HID Usage Tables, keyboard/keypad page. Keep physical key
// positions so the Android input method, not the sender's layout, selects text.
// No system power, lock, brightness or media usages.
fn key_usage(code: u16) -> Option<u8> {
    Some(match code {
        1 => 0x29, // Escape
        2..=11 => 0x1e + (code - 2) as u8,
        12..=15 => [0x2d, 0x2e, 0x2a, TAB][usize::from(code - 12)],
        16..=25 => b"qwertyuiop"[usize::from(code - 16)] - b'a' + 4,
        26..=29 => [0x2f, 0x30, 0x28, 0xe0][usize::from(code - 26)],
        30..=38 => b"asdfghjkl"[usize::from(code - 30)] - b'a' + 4,
        39..=43 => [0x33, 0x34, 0x35, 0xe1, 0x31][usize::from(code - 39)],
        44..=50 => b"zxcvbnm"[usize::from(code - 44)] - b'a' + 4,
        51..=58 => [0x36, 0x37, 0x38, 0xe5, 0x55, 0xe2, 0x2c, 0x39][usize::from(code - 51)],
        59..=68 => 0x3a + (code - 59) as u8,
        69..=83 => [
            0x53, 0x47, 0x5f, 0x60, 0x61, 0x56, 0x5c, 0x5d, 0x5e, 0x57, 0x59, 0x5a, 0x5b, 0x62,
            0x63,
        ][usize::from(code - 69)],
        85..=95 => [
            0x94, 0x64, 0x44, 0x45, 0x87, 0x92, 0x93, 0x8a, 0x88, 0x8b, 0x8c,
        ][usize::from(code - 85)],
        96..=100 => [0x58, 0xe4, 0x54, 0x46, 0xe6][usize::from(code - 96)],
        102..=111 => {
            [0x4a, 0x52, 0x4b, 0x50, 0x4f, 0x4d, 0x51, 0x4e, 0x49, 0x4c][usize::from(code - 102)]
        }
        117 => 0x67,
        119 => 0x48,
        121..=127 => [0x85, 0x90, 0x91, 0x89, 0xe3, 0xe7, 0x65][usize::from(code - 121)],
        183..=194 => 0x68 + (code - 183) as u8,
        _ => return None,
    })
}

#[derive(Default)]
struct Deltas([f64; 4]);

impl Deltas {
    fn emit(&mut self, buttons: u8, delta: [f64; 4], reports: &mut Vec<Report>) {
        // Preserve subpixel motion and high-resolution wheel fractions. Bound a
        // single frame's USB work even if the peer sends a very large delta.
        let mut distance = [0; 4];
        for i in 0..4 {
            let total = self.0[i] + delta[i];
            self.0[i] = total.fract();
            distance[i] = total.clamp(-1016., 1016.) as i32;
        }
        let steps = (distance.iter().map(|v| v.abs()).max().unwrap() + 126) / 127;
        for n in 1..=steps {
            reports.push(mouse(
                buttons,
                distance.map(|v| (v * n / steps - v * (n - 1) / steps) as i8),
            ));
        }
    }
}

#[derive(Default)]
pub struct Mapper {
    keys: [u8; 8],
    physical: u8,
    buttons: u8,
    deltas: Deltas,
    pads: Vec<Pad>,
    /// Leave right, middle and side buttons to Android instead of navigation.
    pub native_buttons: bool,
}

impl Mapper {
    pub fn new(pads: &[Descriptor]) -> Self {
        Self {
            pads: pads.iter().take(4).map(Pad::new).collect(),
            ..Self::default()
        }
    }

    /// Reset both HID interfaces even if a previous write failed part way.
    pub fn release(&mut self) -> Vec<Report> {
        self.keys = [0; 8];
        self.physical = 0;
        self.buttons = 0;
        self.deltas = Deltas::default();
        for pad in &mut self.pads {
            pad.reset();
        }
        vec![keyboard(self.keys), mouse(0, [0; 4])]
    }

    fn key(&mut self, code: u16, pressed: bool, reports: &mut Vec<Report>) {
        let Some(key) = key_usage(code) else { return };
        let previous = self.keys;
        if key >= 0xe0 {
            set_bit(&mut self.keys[0], 1 << (key - 0xe0), pressed);
        } else if let Some(slot) = self.keys[2..].iter_mut().find(|v| **v == key) {
            if !pressed {
                *slot = 0;
            }
        } else if pressed {
            // The escape chords belong to the source. Plain Esc remains an app key.
            let modifiers = self.keys[0] | (self.keys[0] >> 4);
            if code == 1 && (modifiers & META != 0 || modifiers & 7 == 7) {
                return;
            }
            // A seventh key is ignored until re-pressed, never replayed later.
            if let Some(slot) = self.keys[2..].iter_mut().find(|v| **v == 0) {
                *slot = key;
            }
        }
        if self.keys != previous {
            reports.push(keyboard(self.keys));
        }
    }

    fn held_buttons(&self) -> u8 {
        self.pads
            .iter()
            .fold(self.buttons, |mask, pad| mask | pad.buttons)
    }

    fn shortcut(&self, modifiers: u8, usage: u8, reports: &mut Vec<Report>) {
        // Never release user-held keys to synthesize a shortcut, or combine it
        // with a held modifier. Sending modifiers first matters to Android.
        if self.keys != [0; 8] || self.held_buttons() != 0 {
            return;
        }
        let mut key = [0; 8];
        key[0] = modifiers;
        reports.push(keyboard(key));
        key[2] = usage;
        reports.push(keyboard(key));
        key[2] = 0;
        reports.push(keyboard(key));
        reports.push(keyboard(self.keys));
    }

    fn button(&mut self, pad: Option<usize>, code: u16, pressed: bool, reports: &mut Vec<Report>) {
        let bit = 1 << (code - 272);
        let before = self.held_buttons();
        let field = match pad {
            Some(i) => &mut self.pads[i].physical,
            None => &mut self.physical,
        };
        let was_down = *field & bit != 0;
        if pressed == was_down {
            return;
        }
        set_bit(field, bit, pressed);
        let held = *field;
        // Some mice use BTN_BACK/FORWARD in addition to BTN_SIDE/EXTRA.
        let (hid, aliases) = match code {
            275 | 278 => (8, 8 | 64),
            276 | 277 => (16, 16 | 32),
            _ => (bit, bit),
        };
        if pressed && held & aliases & !bit != 0 {
            return;
        }
        // Always release a native button if the user changed profiles during
        // a drag. Never synthesize the shortcut on release.
        if pressed && !self.native_buttons && code != 272 {
            match code {
                273 | 275 | 278 => self.shortcut(META, 0x50, reports), // Back
                274 => self.shortcut(META, 0x28, reports),             // Home
                276 | 277 | 279 => self.shortcut(META, TAB, reports),  // Overview
                _ => {}
            }
            return;
        }
        let mask = match pad {
            Some(i) => &mut self.pads[i].buttons,
            None => &mut self.buttons,
        };
        // A release can preserve an existing hold by another button alias,
        // but cannot start one when both aliases mapped to navigation.
        if hid <= 16 && (pressed || *mask & hid != 0) {
            set_bit(mask, hid, held & aliases != 0);
        }
        let after = self.held_buttons();
        if before != after {
            reports.push(mouse(after, [0; 4]));
        }
    }

    pub fn input(&mut self, event: &InputEvent) -> Vec<Report> {
        if event.validate().is_err() {
            return self.release();
        }
        let mut reports = Vec::new();
        match *event {
            InputEvent::Key { code, pressed } => self.key(code, pressed, &mut reports),
            InputEvent::Button { code, pressed } => self.button(None, code, pressed, &mut reports),
            InputEvent::Motion { dx, dy } => {
                self.deltas
                    .emit(self.held_buttons(), [dx, dy, 0., 0.], &mut reports);
            }
            InputEvent::Scroll { axis, amount, .. } => {
                let delta = match axis {
                    Axis::Vertical => [0., 0., -amount / 10., 0.],
                    Axis::Horizontal => [0., 0., 0., amount / 10.],
                };
                self.deltas.emit(self.held_buttons(), delta, &mut reports);
            }
            InputEvent::ScrollStop { axis, .. } => {
                self.deltas.0[if axis == Axis::Vertical { 2 } else { 3 }] = 0.;
            }
            InputEvent::Touchpad {
                device,
                time_us,
                ref events,
            } => {
                let i = usize::from(device);
                // One press/release pair for each of the three supported pad
                // buttons is enough. Never amplify a malformed frame into a
                // long burst of Android navigation shortcuts.
                let buttons = events
                    .iter()
                    .filter(|e| e.kind == Kind::Key && (272..=274).contains(&e.code));
                if buttons.clone().count() > 6 {
                    return self.release();
                }
                let Some(pad) = self.pads.get_mut(i) else {
                    return self.release();
                };
                let snapshot = pad.last_time.is_none();
                let Some(action) = pad.frame(time_us, events) else {
                    return self.release();
                };
                for e in buttons {
                    if snapshot {
                        // No click or drag may start in the middle of a press
                        // that was already delivered to the source computer.
                        set_bit(
                            &mut self.pads[i].physical,
                            1 << (e.code - 272),
                            e.value == 1,
                        );
                    } else {
                        self.button(Some(i), e.code, e.value == 1, &mut reports);
                    }
                }
                match action {
                    Action::Tap(code) => {
                        if self.held_buttons() == 0 {
                            self.button(Some(i), code, true, &mut reports);
                            self.button(Some(i), code, false, &mut reports);
                        }
                    }
                    Action::Shortcut(modifier, key) => self.shortcut(modifier, key, &mut reports),
                    Action::Delta(delta) => {
                        let buttons = self.held_buttons();
                        self.pads[i].deltas.emit(buttons, delta, &mut reports);
                    }
                    Action::None => {}
                }
            }
            InputEvent::Absolute { .. } => {} // Android HID pointers are relative.
        }
        reports
    }
}

fn set_bit(mask: &mut u8, bit: u8, pressed: bool) {
    if pressed {
        *mask |= bit;
    } else {
        *mask &= !bit;
    }
}

enum Action {
    None,
    Tap(u16),
    Delta([f64; 4]),
    Shortcut(u8, u8),
}

#[derive(Clone, Default)]
struct Contact {
    down: bool,
    x: Option<i32>,
    y: Option<i32>,
}

#[derive(Default)]
struct Stroke {
    start: u64,
    peak: usize,
    tap: bool,
    fired: bool,
    dx: f64,
    dy: f64,
    span: f64,
    pinch: bool,
}

struct Pad {
    slots: Vec<Contact>,
    resolution: [f64; 2],
    slot: usize,
    previous: Option<(usize, f64, f64)>,
    last_time: Option<u64>,
    stroke: Stroke,
    physical: u8,
    buttons: u8,
    deltas: Deltas,
}

impl Pad {
    fn new(desc: &Descriptor) -> Self {
        let axis = |code| desc.axes.iter().find(|a| a.code == code);
        let units_per_mm = |code, length: f64| {
            axis(code).map_or(1., |a| {
                if a.resolution > 0 {
                    f64::from(a.resolution)
                } else {
                    // Approximate physical dimensions for pads without calibration.
                    ((f64::from(a.maximum) - f64::from(a.minimum)) / length).max(1.)
                }
            })
        };
        let count = axis(47).map_or(0, |a| a.maximum.clamp(0, 31) as usize + 1);
        Self {
            slots: vec![Contact::default(); count],
            resolution: [units_per_mm(53, 110.), units_per_mm(54, 65.)],
            slot: 0,
            previous: None,
            last_time: None,
            stroke: Stroke::default(),
            physical: 0,
            buttons: 0,
            deltas: Deltas::default(),
        }
    }

    fn reset(&mut self) {
        self.slots.fill(Contact::default());
        self.slot = 0;
        self.previous = None;
        self.last_time = None;
        self.stroke = Stroke::default();
        self.physical = 0;
        self.buttons = 0;
        self.deltas = Deltas::default();
    }

    // Compute motion once per SYN_REPORT. evdev type-B coordinates persist until
    // changed, including across re-use of a slot with an unchanged coordinate.
    fn frame(&mut self, time: u64, events: &[Event]) -> Option<Action> {
        let first = self.last_time.is_none();
        if self.last_time.is_some_and(|last| time < last) {
            return None;
        }
        self.last_time = Some(time);
        let mut changed = false;
        let mut clicked = self.physical != 0;
        for e in events {
            match (e.kind, e.code) {
                (Kind::Absolute, 47) => {
                    self.slot = usize::try_from(e.value).ok()?;
                    self.slots.get(self.slot)?;
                }
                (Kind::Absolute, 57) => {
                    self.slots.get_mut(self.slot)?.down = e.value >= 0;
                    changed = true;
                }
                (Kind::Absolute, 53) => self.slots.get_mut(self.slot)?.x = Some(e.value),
                (Kind::Absolute, 54) => self.slots.get_mut(self.slot)?.y = Some(e.value),
                (Kind::Key, 272..=274) => clicked = true,
                _ => {}
            }
        }

        let mut count = 0;
        let (mut x, mut y, mut span) = (0., 0., 0.);
        for slot in self.slots.iter().filter(|s| s.down) {
            let (Some(sx), Some(sy)) = (slot.x, slot.y) else {
                self.previous = None;
                self.stroke.tap = false;
                return Some(Action::None);
            };
            let px = f64::from(sx) / self.resolution[0];
            let py = f64::from(sy) / self.resolution[1];
            if count == 1 {
                span = (px - x).hypot(py - y);
            }
            x += px;
            y += py;
            count += 1;
        }
        if count == 0 {
            self.previous = None;
            self.deltas = Deltas::default();
            let stroke = std::mem::take(&mut self.stroke);
            return Some(
                if !clicked && stroke.tap && time.saturating_sub(stroke.start) <= 220_000 {
                    match stroke.peak {
                        1 => Action::Tap(272),
                        2 => Action::Tap(273),
                        _ => Action::None,
                    }
                } else {
                    Action::None
                },
            );
        }
        x /= count as f64;
        y /= count as f64;
        let previous = self.previous.replace((count, x, y));
        let stroke = &mut self.stroke;
        if stroke.peak == 0 {
            // A finger already down in the route() snapshot must not trigger
            // a tap merely because it was lifted after crossing the edge.
            stroke.tap = !first;
            stroke.start = time;
        }
        stroke.tap &= !clicked;
        stroke.peak = count.max(stroke.peak);
        if changed || previous.is_none_or(|(n, _, _)| n != count) {
            self.deltas = Deltas::default();
            stroke.dx = 0.;
            stroke.dy = 0.;
            stroke.span = span;
            return Some(Action::None);
        }
        // Lifting fingers one by one must not turn a swipe into a click/scroll.
        if count < stroke.peak || stroke.fired || (count > 1 && clicked) {
            return Some(Action::None);
        }
        let (_, old_x, old_y) = previous?;
        let (dx, dy) = (x - old_x, y - old_y);
        stroke.dx += dx;
        stroke.dy += dy;
        let travel = stroke.dx.hypot(stroke.dy);
        stroke.tap &= travel <= 2.0;
        Some(match count {
            1 => Action::Delta([dx * 15., dy * 15., 0., 0.]),
            2 => {
                let spread = span - stroke.span;
                if spread.abs() >= 6. && (stroke.pinch || travel < spread.abs() * 0.5) {
                    stroke.tap = false;
                    stroke.pinch = true;
                    stroke.span = span;
                    // Standard app zoom shortcuts, not simulated touchscreen taps.
                    if spread > 0. {
                        Action::Shortcut(1 | SHIFT, 0x2e)
                    } else {
                        Action::Shortcut(1, 0x2d)
                    }
                } else if stroke.pinch {
                    Action::None
                } else {
                    // Natural scrolling. Accumulate small motions in millimetres.
                    Action::Delta([0., 0., dy / 4., -dx / 4.])
                }
            }
            3 | 4 if travel >= 10. => {
                stroke.fired = true;
                match (count, stroke.dx.abs() > stroke.dy.abs()) {
                    (3, true) => {
                        Action::Shortcut(if stroke.dx < 0. { ALT } else { ALT | SHIFT }, TAB)
                    }
                    (3, false) if stroke.dy < 0. => Action::Shortcut(META, 0x28), // Home
                    (3, false) => Action::Shortcut(META, 0x11), // Meta+N, notifications
                    (4, false) => Action::Shortcut(META, TAB),
                    _ => Action::None,
                }
            }
            _ => Action::None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{protocol::ScrollSource, touchpad::AxisInfo};

    fn pad() -> Mapper {
        let descriptor = Descriptor {
            axes: [0, 1, 47, 53, 54, 57]
                .into_iter()
                .map(|code| AxisInfo {
                    code,
                    minimum: 0,
                    maximum: if code == 47 { 3 } else { 2000 },
                    fuzz: 0,
                    flat: 0,
                    resolution: 10,
                })
                .collect(),
            keys: vec![272, 273, 325, 330],
            properties: vec![0],
        };
        descriptor.validate().unwrap();
        Mapper::new(&[descriptor])
    }

    fn key(code: u16, pressed: bool) -> InputEvent {
        InputEvent::Key { code, pressed }
    }

    fn button(code: u16, pressed: bool) -> InputEvent {
        InputEvent::Button { code, pressed }
    }

    fn touch(time_us: u64, updates: &[(u16, i32)]) -> InputEvent {
        InputEvent::Touchpad {
            device: 0,
            time_us,
            events: updates
                .iter()
                .map(|&(code, value)| Event {
                    code,
                    value,
                    kind: if code >= 272 {
                        Kind::Key
                    } else {
                        Kind::Absolute
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn keyboard_tracks_both_sides_reserved_chords_and_plain_escape() {
        let mut m = Mapper::default();
        assert_eq!(m.input(&key(29, true))[0].data[0], 1);
        assert_eq!(m.input(&key(97, true))[0].data[0], 17);
        assert_eq!(m.input(&key(29, false))[0].data[0], 16);
        assert_eq!(m.input(&key(46, true))[0].data, [16, 0, 6, 0, 0, 0, 0, 0]);
        assert!(m.input(&key(46, true)).is_empty());
        m.input(&key(46, false));
        m.input(&key(54, true));
        m.input(&key(56, true));
        assert!(m.input(&key(1, true)).is_empty());
        let reset = m.release();
        assert_eq!(reset[0].id, KEYBOARD);
        assert_eq!(reset[0].data, [0; 8]);
        assert_eq!(reset[1].id, MOUSE);
        assert_eq!(reset[1].data, [0; 5]);
        m.input(&key(125, true));
        assert!(m.input(&key(1, true)).is_empty());
        m.input(&key(125, false));
        assert_eq!(m.input(&key(1, true))[0].data[2], 0x29);
        assert!(m.input(&key(116, true)).is_empty());
    }

    #[test]
    fn seventh_key_cannot_appear_after_an_unrelated_release() {
        let mut m = Mapper::default();
        for code in 2..=7 {
            m.input(&key(code, true));
        }
        assert!(m.input(&key(8, true)).is_empty());
        assert!(!m.input(&key(2, false))[0].data.contains(&0x24));
        assert!(m.input(&key(8, false)).is_empty());
    }

    #[test]
    fn relative_reports_preserve_drag_and_fractional_wheel() {
        let mut m = Mapper::default();
        assert_eq!(m.input(&button(272, true))[0].data, [1, 0, 0, 0, 0]);
        let motion = m.input(&InputEvent::Motion { dx: 300., dy: -10. });
        assert_eq!(motion.len(), 3);
        assert!(
            motion
                .iter()
                .all(|r| r.id == MOUSE && r.data.len() == 5 && r.data[0] == 1)
        );
        let total = |axis: usize| {
            motion
                .iter()
                .map(|r| i32::from(r.data[axis] as i8))
                .sum::<i32>()
        };
        assert_eq!((total(1), total(2)), (300, -10));
        let wheel = InputEvent::Scroll {
            axis: Axis::Vertical,
            amount: 5.,
            source: ScrollSource::Wheel,
        };
        assert!(m.input(&wheel).is_empty());
        assert_eq!(m.input(&wheel)[0].data, [1, 0, 0, 255, 0]);
        m.input(&button(272, false));
        assert!(
            m.input(&InputEvent::Motion { dx: 0.5, dy: -0.5 })
                .is_empty()
        );
        assert_eq!(
            m.input(&InputEvent::Motion { dx: 0.5, dy: -0.5 })[0].data,
            [0, 1, 255, 0, 0]
        );
    }

    #[test]
    fn mouse_shortcut_never_overrides_held_keys_or_duplicates_on_release() {
        let mut m = Mapper::default();
        let back = m.input(&button(273, true));
        assert_eq!(back[1].data, [META, 0, 0x50, 0, 0, 0, 0, 0]);
        assert_eq!(back.last().unwrap().data, [0; 8]);
        assert!(m.input(&button(273, true)).is_empty());
        assert!(m.input(&button(273, false)).is_empty());
        m.input(&key(29, true));
        assert!(m.input(&button(274, true)).is_empty());
        assert_eq!(m.input(&key(30, true))[0].data[0], 1);
        m.release();
        m.native_buttons = true;
        assert_eq!(m.input(&button(273, true))[0].data, [2, 0, 0, 0, 0]);
        assert_eq!(m.input(&button(273, false))[0].data, [0; 5]);
    }

    #[test]
    fn snapshot_and_button_click_cannot_produce_phantom_taps() {
        let mut m = pad();
        let down = [(47, 0), (57, 1), (53, 200), (54, 100)];
        assert!(m.input(&touch(1, &down)).is_empty());
        assert!(m.input(&touch(2, &[(57, -1)])).is_empty());
        m.input(&touch(3, &down));
        let tap = m.input(&touch(4, &[(57, -1)]));
        assert_eq!(tap.len(), 2);
        assert_eq!(tap[0].data, [1, 0, 0, 0, 0]);
        assert_eq!(tap[1].data, [0; 5]);
        m.input(&touch(5, &down));
        let click = m.input(&touch(6, &[(272, 1)]));
        assert_eq!(click[0].data[0], 1);
        assert_eq!(m.input(&touch(7, &[(53, 210)]))[0].data, [1, 15, 0, 0, 0]);
        // A second source holding left must keep the drag alive.
        assert!(m.input(&button(272, true)).is_empty());
        assert!(m.input(&touch(8, &[(272, 0), (57, -1)])).is_empty());
        assert_eq!(m.input(&button(272, false))[0].data, [0; 5]);
    }

    #[test]
    fn two_finger_scroll_is_natural_and_releasing_one_finger_cannot_move_pointer() {
        let mut m = pad();
        m.input(&touch(1, &[(330, 0)]));
        m.input(&touch(
            2,
            &[
                (57, 1),
                (53, 200),
                (54, 100),
                (47, 1),
                (57, 2),
                (53, 350),
                (54, 100),
            ],
        ));
        let scroll = m.input(&touch(3, &[(54, 140), (47, 0), (54, 140)]));
        assert_eq!(scroll[0].data, [0, 0, 0, 1, 0]);
        assert!(m.input(&touch(4, &[(57, -1)])).is_empty());
        assert!(m.input(&touch(5, &[(47, 1), (53, 420)])).is_empty());
        assert!(m.input(&touch(6, &[(57, -1)])).is_empty());
    }

    #[test]
    fn native_button_aliases_and_profile_changes_preserve_releases() {
        let mut m = Mapper {
            native_buttons: true,
            ..Mapper::default()
        };
        assert_eq!(m.input(&button(278, true))[0].data[0], 8);
        assert!(m.input(&button(275, true)).is_empty());
        assert!(m.input(&button(278, false)).is_empty());
        m.native_buttons = false;
        let up = m.input(&button(275, false));
        assert_eq!(up.len(), 1);
        assert_eq!(up[0].data, [0; 5]);
        assert_eq!(m.input(&button(278, true)).len(), 4);
        assert!(m.input(&button(275, true)).is_empty());
        assert!(m.input(&button(278, false)).is_empty());
        assert!(m.input(&button(275, false)).is_empty());
    }

    #[test]
    fn held_button_snapshot_and_excessive_transitions_cannot_click() {
        let mut m = pad();
        assert!(m.input(&touch(1, &[(272, 1), (273, 1)])).is_empty());
        assert!(m.input(&touch(2, &[(272, 0), (273, 0)])).is_empty());
        let reset = m.input(&touch(3, &[(273, 1), (273, 0)].repeat(4)));
        assert_eq!(reset.len(), 2);
        assert!(reset.iter().all(|r| r.data.iter().all(|byte| *byte == 0)));
    }

    #[test]
    fn pinch_and_tap_have_distinct_actions() {
        let mut m = pad();
        m.input(&touch(1, &[(330, 0)]));
        let start = [
            (47, 0),
            (57, 1),
            (53, 200),
            (54, 100),
            (47, 1),
            (57, 2),
            (53, 350),
            (54, 100),
        ];
        let up = [(47, 0), (57, -1), (47, 1), (57, -1)];
        m.input(&touch(2, &start));
        let back = m.input(&touch(3, &up));
        assert_eq!(back[1].data, [META, 0, 0x50, 0, 0, 0, 0, 0]);
        m.input(&touch(4, &start));
        let zoom = m.input(&touch(5, &[(53, 400), (47, 0), (53, 150)]));
        assert_eq!(zoom[1].data, [SHIFT | 1, 0, 0x2e, 0, 0, 0, 0, 0]);
        assert!(m.input(&touch(6, &up)).is_empty());
    }

    #[test]
    fn one_shortcut_per_swipe_and_invalid_slots_reset_safely() {
        for count in [3, 4] {
            let mut m = pad();
            let mut initial = Vec::new();
            let mut update = Vec::new();
            for i in 0..count {
                initial.extend([(47, i), (57, i), (53, 100 + i * 100), (54, 250)]);
                update.extend([(47, i), (54, 130)]);
            }
            m.input(&touch(1, &initial));
            let gesture = m.input(&touch(2, &update));
            assert_eq!(gesture.len(), 4);
            assert_eq!(gesture[1].data[0], META);
            assert_eq!(gesture[1].data[2], if count == 3 { 0x28 } else { TAB });
            assert!(m.input(&touch(3, &[(54, 40)])).is_empty());
            m.input(&button(272, true));
            let reset = m.input(&touch(4, &[(47, 4)]));
            assert_eq!(reset[1].data, [0; 5]);
            assert!(m.input(&touch(5, &[(57, -1)])).is_empty());
        }
    }
}
