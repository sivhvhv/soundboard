//! Playback state shared by the window, the hotkeys and the audio threads.

use crate::clip::{Clip, RATE};
use crate::config::{Mode, SoundCfg};
use crate::dsp::{AtomicF32, Frame, Limiter, MicReader, hermite};
use rtrb::{Consumer, Producer, RingBuffer};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

const MAX_VOICES: usize = 64;

/// One press of one sound. Both outputs hold a reference while they play it, and `Engine::active`
/// keeps another so memory is never freed on an audio thread.
pub struct Voice {
    id: u64,
    clip: Arc<Clip>,
    gain: AtomicF32,
    looped: bool,
    stop: AtomicBool,
    pos: AtomicU32,
}

pub enum Cmd {
    Play(Arc<Voice>),
    Mic(Option<Box<MicReader>>),
}

struct Pad {
    clip: Option<Arc<Clip>>,
    error: Option<String>,
    volume: f32,
    even: bool,
    looped: bool,
    mode: Mode,
}

impl Pad {
    fn gain(&self) -> f32 {
        let level = match &self.clip {
            Some(c) if self.even => c.level_gain,
            _ => 1.0,
        };
        level * taper(self.volume)
    }
}

/// Slider position to gain: squared, so the slider feels even across its range.
pub fn taper(v: f32) -> f32 {
    v * v
}

pub enum PadState {
    Loading,
    Ready(f32),
    Failed(String),
}

#[derive(Default)]
pub struct Controls {
    pub sounds: AtomicF32,
    pub monitor: AtomicF32,
    pub mic: AtomicF32,
    pub mic_filter: AtomicF32,
    pub mic_on: AtomicBool,
    pub mic_peak: AtomicF32,
    pub main_peak: AtomicF32,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Bus {
    Main,
    Monitor,
}

#[derive(Default)]
pub struct Engine {
    pub controls: Arc<Controls>,
    outputs: Mutex<[Option<Producer<Cmd>>; 2]>,
    active: Mutex<Vec<Arc<Voice>>>,
    pads: Mutex<HashMap<u64, Pad>>,
}

impl Engine {
    /// Create the mixer for a freshly opened output, replacing any previous one.
    pub fn attach(&self, bus: Bus, rate: u32) -> Mixer {
        let (tx, rx) = RingBuffer::new(256);
        self.outputs.lock().unwrap()[bus as usize] = Some(tx);
        Mixer::new(bus, rate, rx, self.controls.clone())
    }

    pub fn detach(&self, bus: Bus) {
        self.outputs.lock().unwrap()[bus as usize] = None;
    }

    pub fn set_mic(&self, mic: Option<MicReader>) {
        if let Some(tx) = &mut self.outputs.lock().unwrap()[Bus::Main as usize] {
            let _ = tx.push(Cmd::Mic(mic.map(Box::new)));
        }
    }

    /// Copy a sound's settings in; applies to anything already playing.
    pub fn sync(&self, s: &SoundCfg) {
        let mut pads = self.pads.lock().unwrap();
        let pad = pads.entry(s.id).or_insert(Pad {
            clip: None,
            error: None,
            volume: 1.0,
            even: true,
            looped: false,
            mode: Mode::Restart,
        });
        (pad.volume, pad.even, pad.looped, pad.mode) = (s.volume, s.even, s.looped, s.mode);
        let gain = pad.gain();
        for v in self.active.lock().unwrap().iter().filter(|v| v.id == s.id) {
            v.gain.set(gain);
        }
    }

    pub fn set_clip(&self, id: u64, clip: Result<Clip, String>) {
        if let Some(pad) = self.pads.lock().unwrap().get_mut(&id) {
            match clip {
                Ok(c) => (pad.clip, pad.error) = (Some(Arc::new(c)), None),
                Err(e) => pad.error = Some(e),
            }
        }
    }

    pub fn remove(&self, id: u64) {
        self.stop(id);
        self.pads.lock().unwrap().remove(&id);
    }

    pub fn state(&self, id: u64) -> PadState {
        match self.pads.lock().unwrap().get(&id) {
            Some(Pad { clip: Some(c), .. }) => PadState::Ready(c.seconds()),
            Some(Pad { error: Some(e), .. }) => PadState::Failed(e.clone()),
            _ => PadState::Loading,
        }
    }

    pub fn trigger(&self, id: u64) {
        let pads = self.pads.lock().unwrap();
        let Some(pad) = pads.get(&id) else { return };
        let Some(clip) = pad.clip.clone() else { return };
        let mut active = self.active.lock().unwrap();
        prune(&mut active);
        let mut was_playing = false;
        if pad.mode != Mode::Overlap {
            for v in active.iter().filter(|v| v.id == id) {
                was_playing |= !v.stop.swap(true, Relaxed);
            }
        }
        if pad.mode == Mode::Toggle && was_playing {
            return;
        }
        let voice = Arc::new(Voice {
            id,
            clip,
            gain: AtomicF32::new(pad.gain()),
            looped: pad.looped,
            stop: AtomicBool::new(false),
            pos: AtomicU32::new(0),
        });
        active.push(voice.clone());
        for tx in self.outputs.lock().unwrap().iter_mut().flatten() {
            let _ = tx.push(Cmd::Play(voice.clone()));
        }
    }

    pub fn stop(&self, id: u64) {
        for v in self.active.lock().unwrap().iter().filter(|v| v.id == id) {
            v.stop.store(true, Relaxed);
        }
    }

    pub fn stop_all(&self) {
        for v in self.active.lock().unwrap().iter() {
            v.stop.store(true, Relaxed);
        }
    }

    /// Sound id to progress (0 to 1) for everything playing now.
    pub fn playing(&self) -> HashMap<u64, f32> {
        let mut active = self.active.lock().unwrap();
        prune(&mut active);
        active
            .iter()
            .filter(|v| !v.stop.load(Relaxed))
            .map(|v| (v.id, v.pos.load(Relaxed) as f32 / v.clip.frames.len() as f32))
            .collect()
    }
}

/// Forget voices that no output holds any more.
fn prune(active: &mut Vec<Arc<Voice>>) {
    active.retain(|v| Arc::strong_count(v) > 1);
}

struct Playing {
    voice: Arc<Voice>,
    pos: f64,
    fade: f32,
}

/// Lives inside one output's audio callback.
pub struct Mixer {
    bus: Bus,
    rx: Consumer<Cmd>,
    controls: Arc<Controls>,
    voices: Vec<Playing>,
    mic: Option<Box<MicReader>>,
    limiter: Limiter,
    step: f64,
    fade_step: f32,
    glide: f32,
    sound_gain: f32,
    mic_gain: f32,
}

impl Mixer {
    fn new(bus: Bus, rate: u32, rx: Consumer<Cmd>, controls: Arc<Controls>) -> Self {
        Self {
            bus,
            rx,
            controls,
            voices: Vec::with_capacity(MAX_VOICES),
            mic: None,
            limiter: Limiter::new(rate),
            step: RATE as f64 / rate as f64,
            fade_step: 1.0 / (0.008 * rate as f32),
            glide: 1.0 / (0.01 * rate as f32),
            sound_gain: 0.0,
            mic_gain: 0.0,
        }
    }

    /// Fill an interleaved buffer.
    pub fn render(&mut self, data: &mut [f32], channels: usize) {
        while let Ok(cmd) = self.rx.pop() {
            match cmd {
                Cmd::Play(voice) if self.voices.len() < MAX_VOICES => {
                    self.voices.push(Playing { voice, pos: 0.0, fade: 1.0 });
                }
                Cmd::Play(_) => {}
                Cmd::Mic(m) => self.mic = m,
            }
        }
        let c = &self.controls;
        let sound_goal = if self.bus == Bus::Main { c.sounds.get() } else { c.monitor.get() };
        let mic_goal = if c.mic_on.load(Relaxed) { c.mic.get() } else { 0.0 };
        if let Some(m) = &mut self.mic {
            m.begin(data.len() / channels);
        }

        let mut peak = 0f32;
        for out in data.chunks_exact_mut(channels) {
            let mut mix: Frame = [0.0; 2];
            self.sound_gain += (sound_goal - self.sound_gain) * self.glide;
            for p in &mut self.voices {
                let s = p.next(self.step, self.fade_step, self.sound_gain);
                mix[0] += s[0];
                mix[1] += s[1];
            }
            // Discord is mono and may only listen to the left side, so give it both.
            if self.bus == Bus::Main {
                mix = [(mix[0] + mix[1]) * 0.5; 2];
            }
            if let Some(m) = &mut self.mic {
                self.mic_gain += (mic_goal - self.mic_gain) * self.glide;
                let s = m.next() * self.mic_gain;
                mix[0] += s;
                mix[1] += s;
            }
            let y = self.limiter.process(mix);
            peak = peak.max(y[0].abs()).max(y[1].abs());
            if channels == 1 {
                out[0] = (y[0] + y[1]) * 0.5;
            } else {
                out[..2].copy_from_slice(&y);
                out[2..].fill(0.0);
            }
        }
        for p in &self.voices {
            p.voice.pos.store(p.pos as u32, Relaxed);
        }
        self.voices.retain(|p| !p.done());
        if self.bus == Bus::Main {
            c.main_peak.raise(peak);
        }
    }
}

impl Playing {
    fn done(&self) -> bool {
        self.fade <= 0.0 || (!self.voice.looped && self.pos >= self.voice.clip.frames.len() as f64)
    }

    #[inline]
    fn next(&mut self, step: f64, fade_step: f32, bus_gain: f32) -> Frame {
        if self.done() {
            return [0.0; 2];
        }
        let frames = &self.voice.clip.frames;
        let i = self.pos as usize;
        let s = if step == 1.0 {
            frames[i]
        } else {
            let at = |k: isize| {
                let j = i as isize + k;
                if self.voice.looped {
                    frames[j.rem_euclid(frames.len() as isize) as usize]
                } else if j < 0 {
                    [0.0; 2]
                } else {
                    frames.get(j as usize).copied().unwrap_or([0.0; 2])
                }
            };
            let (a, b, c, d) = (at(-1), at(0), at(1), at(2));
            let t = self.pos.fract() as f32;
            [hermite([a[0], b[0], c[0], d[0]], t), hermite([a[1], b[1], c[1], d[1]], t)]
        };
        self.pos += step;
        if self.voice.looped && self.pos >= frames.len() as f64 {
            self.pos %= frames.len() as f64;
        }
        if self.voice.stop.load(Relaxed) {
            self.fade -= fade_step;
        }
        // Turning a sound up past its own peak would only squash it, so stop there.
        let g = (self.voice.gain.get() * bus_gain).min(self.voice.clip.max_gain) * self.fade.max(0.0);
        [s[0] * g, s[1] * g]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(mode: Mode, looped: bool) -> (Engine, Mixer) {
        let e = Engine::default();
        e.controls.sounds.set(1.0);
        let m = e.attach(Bus::Main, 48_000);
        e.sync(&SoundCfg { id: 1, even: false, mode, looped, ..Default::default() });
        let frames = (0..4800).map(|i| [(i as f32 * 0.1).sin() * 0.5; 2]).collect();
        e.set_clip(1, Ok(Clip::new(frames, 1.0)));
        (e, m)
    }

    #[test]
    fn plays_the_samples_unchanged_then_finishes() {
        let (e, mut m) = setup(Mode::Restart, false);
        let mut warm = vec![0.0; 96_000];
        m.render(&mut warm, 2); // let the volume glide settle
        e.trigger(1);
        let mut out = vec![0.0; 9600 * 2];
        m.render(&mut out, 2);
        let delay = 48_000 * 3 / 1000 - 1;
        for i in 0..4800 {
            let want = (i as f32 * 0.1).sin() * 0.5;
            assert!((out[(i + delay) * 2] - want).abs() < 1e-3, "frame {i}");
        }
        assert!(e.playing().is_empty());
    }

    #[test]
    fn turned_up_sounds_stay_clean_and_reach_both_sides() {
        let (e, mut m) = setup(Mode::Restart, false);
        // Only on the right, with sliders far beyond what fits.
        let wave = |i: usize| (i as f32 * 0.1).sin() * 0.5;
        e.set_clip(1, Ok(Clip::new((0..4800).map(|i| [0.0, wave(i)]).collect(), 1.0)));
        e.controls.sounds.set(4.0);
        m.render(&mut vec![0.0; 96_000], 2);
        e.trigger(1);
        let mut out = vec![0.0; 9600];
        m.render(&mut out, 2);
        let delay = 48_000 * 3 / 1000 - 1;
        for i in 0..4800 - delay {
            let want = wave(i) * 0.89;
            let got = [out[(i + delay) * 2], out[(i + delay) * 2 + 1]];
            assert!(got.iter().all(|g| (g - want).abs() < 2e-3), "frame {i}: {got:?}, not {want}");
        }
    }

    #[test]
    fn modes_behave() {
        let mut buf = vec![0.0; 960];
        let (e, mut m) = setup(Mode::Toggle, true);
        e.trigger(1);
        for _ in 0..30 {
            m.render(&mut buf, 2);
        }
        assert_eq!(e.playing().len(), 1, "loops past its end");
        e.trigger(1);
        m.render(&mut buf, 2);
        assert!(e.playing().is_empty() && m.voices.is_empty(), "second press stops it");

        let (e, mut m) = setup(Mode::Restart, false);
        e.trigger(1);
        m.render(&mut buf, 2);
        e.trigger(1);
        m.render(&mut buf, 2);
        assert_eq!(m.voices.len(), 1);

        let (e, mut m) = setup(Mode::Overlap, false);
        e.trigger(1);
        e.trigger(1);
        m.render(&mut buf, 2);
        assert_eq!(m.voices.len(), 2);
        e.stop_all();
        m.render(&mut buf, 2);
        assert!(m.voices.is_empty());
    }

    #[test]
    fn odd_rates_and_channel_counts() {
        for (rate, ch) in [(44_100, 1), (96_000, 2), (48_000, 8)] {
            let (e, _) = setup(Mode::Restart, false);
            let mut m = e.attach(Bus::Main, rate);
            e.trigger(1);
            let mut buf = vec![0.0; rate as usize / 100 * ch];
            let mut blocks = 0;
            while { m.render(&mut buf, ch); !m.voices.is_empty() } {
                blocks += 1;
                assert!(blocks < 20);
            }
            assert!((9..=11).contains(&blocks), "{rate} Hz took {blocks} blocks");
        }
    }
}
