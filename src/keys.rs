//! Global hotkeys. A thread checks the bound keys every few milliseconds, which works while a game
//! or Discord has focus and never slows down or swallows your typing the way a keyboard hook can.

use crate::engine::Engine;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MAPVK_VK_TO_CHAR, MapVirtualKeyW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const CTRL: u8 = 1;
const SHIFT: u8 = 2;
const ALT: u8 = 4;
const WIN: u8 = 8;
const ESC: u16 = 0x1B;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Combo {
    pub vk: u16,
    pub mods: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Sound(u64),
    StopAll,
}

impl std::fmt::Display for Combo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (bit, name) in [(CTRL, "Ctrl"), (ALT, "Alt"), (SHIFT, "Shift"), (WIN, "Win")] {
            if self.mods & bit != 0 {
                write!(f, "{name} + ")?;
            }
        }
        f.write_str(&key_name(self.vk))
    }
}

fn key_name(vk: u16) -> String {
    let fixed = match vk {
        0x04 => "Mouse 3",
        0x05 => "Mouse 4",
        0x06 => "Mouse 5",
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x13 => "Pause",
        0x14 => "Caps Lock",
        0x20 => "Space",
        0x21 => "Page Up",
        0x22 => "Page Down",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2C => "Print Screen",
        0x2D => "Insert",
        0x2E => "Delete",
        0x5B => "Left Win",
        0x5C => "Right Win",
        0x5D => "Menu",
        0x6A => "Num *",
        0x6B => "Num +",
        0x6C => "Num ,",
        0x6D => "Num -",
        0x6E => "Num .",
        0x6F => "Num /",
        0x90 => "Num Lock",
        0x91 => "Scroll Lock",
        0xA0 => "Left Shift",
        0xA1 => "Right Shift",
        0xA2 => "Left Ctrl",
        0xA3 => "Right Ctrl",
        0xA4 => "Left Alt",
        0xA5 => "Right Alt",
        0xAD => "Mute",
        0xAE => "Volume Down",
        0xAF => "Volume Up",
        0xB0 => "Next Track",
        0xB1 => "Previous Track",
        0xB2 => "Stop",
        0xB3 => "Play / Pause",
        _ => "",
    };
    if !fixed.is_empty() {
        return fixed.into();
    }
    match vk {
        0x60..=0x69 => format!("Num {}", vk - 0x60),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        _ => {
            // Ask Windows, so keys like Ö show as printed on this keyboard's layout.
            let c = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_CHAR) } & 0x7FFF_FFFF;
            match char::from_u32(c) {
                Some(c) if !c.is_control() && !c.is_whitespace() => c.to_uppercase().collect(),
                _ => format!("Key {vk}"),
            }
        }
    }
}

fn mod_bit(vk: u16) -> u8 {
    match vk {
        0xA0 | 0xA1 => SHIFT,
        0xA2 | 0xA3 => CTRL,
        0xA4 | 0xA5 => ALT,
        0x5B | 0x5C => WIN,
        _ => 0,
    }
}

/// Everything that can be bound. Leaves out left and right click, and the generic Shift/Ctrl/Alt
/// codes that duplicate the left/right ones.
fn bindable(vk: u16) -> bool {
    matches!(vk, 0x04..=0x06 | 0x08..=0x0F | 0x13..=0xE6 | 0xE8..=0xFE)
}

fn held(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

/// Which bindings a press of `vk` fires. The most specific match wins, so Ctrl+1 doesn't also
/// trigger a plain 1, while a plain 1 still works when you happen to be holding Shift.
fn matches(bindings: &[(Combo, Target)], vk: u16, mods: u8) -> Vec<Target> {
    let hits = || bindings.iter().filter(|(c, _)| c.vk == vk && c.mods & mods == c.mods);
    let best = hits().map(|(c, _)| c.mods.count_ones()).max();
    hits().filter(|(c, _)| Some(c.mods.count_ones()) == best).map(|(_, t)| *t).collect()
}

/// Watches key changes while recording a new binding.
#[derive(Default)]
struct Recorder {
    armed: bool,
    mods: u8,
}

enum Step {
    Wait,
    Cancel,
    Done(Combo),
}

impl Recorder {
    fn step(&mut self, prev: &[bool; 256], now: &[bool; 256]) -> Step {
        if !self.armed {
            // Ignore whatever was already down when recording began.
            self.armed = !now.iter().any(|d| *d);
            return Step::Wait;
        }
        let mods = (0..256).filter(|&v| now[v]).fold(0, |m, v| m | mod_bit(v as u16));
        for vk in 0..256u16 {
            let (was, is) = (prev[vk as usize], now[vk as usize]);
            if is && !was && mod_bit(vk) == 0 {
                return if vk == ESC { Step::Cancel } else { Step::Done(Combo { vk, mods }) };
            }
            // Letting go of a lone modifier binds the modifier itself.
            if was && !is && self.mods == mod_bit(vk) && self.mods != 0 {
                return Step::Done(Combo { vk, mods: 0 });
            }
        }
        self.mods |= mods;
        Step::Wait
    }
}

#[derive(Default)]
struct State {
    bindings: Vec<(Combo, Target)>,
    recording: Option<(Target, Recorder)>,
    result: Option<(Target, Combo)>,
}

#[derive(Default)]
pub struct Hotkeys {
    state: Mutex<State>,
    /// Set while a text field has focus, so naming a sound doesn't play others.
    pub typing: AtomicBool,
}

impl Hotkeys {
    pub fn start(engine: Arc<Engine>, wake: impl Fn() + Send + 'static) -> Arc<Self> {
        let keys = Arc::new(Self::default());
        let shared = keys.clone();
        std::thread::Builder::new()
            .name("hotkeys".into())
            .spawn(move || shared.run(&engine, wake))
            .expect("start hotkey thread");
        keys
    }

    pub fn bind(&self, bindings: Vec<(Combo, Target)>) {
        self.state.lock().unwrap().bindings = bindings;
    }

    pub fn record(&self, target: Target) {
        self.state.lock().unwrap().recording = Some((target, Recorder::default()));
    }

    pub fn cancel(&self) {
        self.state.lock().unwrap().recording = None;
    }

    pub fn recording(&self) -> Option<Target> {
        self.state.lock().unwrap().recording.as_ref().map(|r| r.0)
    }

    pub fn take_result(&self) -> Option<(Target, Combo)> {
        self.state.lock().unwrap().result.take()
    }

    fn run(&self, engine: &Engine, wake: impl Fn()) {
        let mut prev = [false; 256];
        loop {
            std::thread::sleep(Duration::from_millis(4));
            let mut fire = Vec::new();
            {
                let mut state = self.state.lock().unwrap();
                let state = &mut *state;
                if let Some((target, recorder)) = &mut state.recording {
                    let mut now = [false; 256];
                    for vk in (0..256u16).filter(|&v| bindable(v)) {
                        now[vk as usize] = held(vk);
                    }
                    let step = recorder.step(&prev, &now);
                    prev = now;
                    match step {
                        Step::Wait => continue,
                        Step::Cancel => {}
                        Step::Done(combo) => state.result = Some((*target, combo)),
                    }
                    state.recording = None;
                    wake();
                    continue;
                }
                let mut seen = [false; 256];
                for (combo, _) in &state.bindings {
                    let i = combo.vk as usize & 0xFF;
                    if std::mem::replace(&mut seen[i], true) {
                        continue;
                    }
                    let down = held(combo.vk);
                    if down && !prev[i] {
                        let mods = [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0x5B, 0x5C]
                            .into_iter()
                            .filter(|&m| held(m))
                            .fold(0, |a, m| a | mod_bit(m));
                        fire.extend(matches(&state.bindings, combo.vk, mods));
                    }
                    prev[i] = down;
                }
            }
            if fire.is_empty() || (self.typing.load(Relaxed) && we_have_focus()) {
                continue;
            }
            for target in fire {
                match target {
                    Target::Sound(id) => engine.trigger(id),
                    Target::StopAll => engine.stop_all(),
                }
            }
            wake();
        }
    }
}

fn we_have_focus() -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    pid == std::process::id()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(keys: &[usize]) -> [bool; 256] {
        let mut s = [false; 256];
        keys.iter().for_each(|&k| s[k] = true);
        s
    }

    fn record(steps: &[&[usize]]) -> Option<Combo> {
        let mut r = Recorder::default();
        let mut prev = [false; 256];
        for s in steps {
            let now = down(s);
            let step = r.step(&prev, &now);
            prev = now;
            match step {
                Step::Wait => {}
                Step::Cancel => return None,
                Step::Done(c) => return Some(c),
            }
        }
        panic!("still recording");
    }

    #[test]
    fn records_keys_combos_and_lone_modifiers() {
        assert_eq!(record(&[&[], &[0x74]]), Some(Combo { vk: 0x74, mods: 0 }));
        assert_eq!(
            record(&[&[], &[0xA2], &[0xA2, 0xA0], &[0xA2, 0xA0, 0x31]]),
            Some(Combo { vk: 0x31, mods: CTRL | SHIFT })
        );
        assert_eq!(record(&[&[], &[0xA3], &[]]), Some(Combo { vk: 0xA3, mods: 0 }));
        // Space started the recording from the keyboard: it must not bind itself.
        assert_eq!(record(&[&[0x20], &[], &[0x41]]), Some(Combo { vk: 0x41, mods: 0 }));
        assert_eq!(record(&[&[], &[0x1B]]), None);
    }

    #[test]
    fn most_specific_binding_wins() {
        let b = [
            (Combo { vk: 0x31, mods: 0 }, Target::Sound(1)),
            (Combo { vk: 0x31, mods: CTRL }, Target::Sound(2)),
        ];
        assert_eq!(matches(&b, 0x31, 0), [Target::Sound(1)]);
        assert_eq!(matches(&b, 0x31, SHIFT), [Target::Sound(1)]);
        assert_eq!(matches(&b, 0x31, CTRL | SHIFT), [Target::Sound(2)]);
        assert!(matches(&b, 0x32, 0).is_empty());
    }

    #[test]
    fn names() {
        assert_eq!(Combo { vk: 0x74, mods: CTRL | SHIFT }.to_string(), "Ctrl + Shift + F5");
        assert_eq!(Combo { vk: 0x41, mods: 0 }.to_string(), "A");
        assert_eq!(Combo { vk: 0x67, mods: 0 }.to_string(), "Num 7");
        assert!(!bindable(1) && !bindable(2) && !bindable(0x10) && bindable(0x05));
    }
}
