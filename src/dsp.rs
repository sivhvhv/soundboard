//! Small real-time building blocks. Nothing here allocates after construction.

use nnnoiseless::DenoiseState;
use rtrb::Consumer;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

pub type Frame = [f32; 2];

/// An `f32` that can be shared with the audio threads without locking.
#[derive(Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Relaxed))
    }
    pub fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Relaxed);
    }
    /// Raise to `v` if larger. Only one thread writes peaks, so load + store is enough.
    pub fn raise(&self, v: f32) {
        if v > self.get() {
            self.set(v);
        }
    }
    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Relaxed))
    }
}

/// Four-point Hermite interpolation between `h[1]` and `h[2]`.
#[inline]
pub fn hermite(h: [f32; 4], t: f32) -> f32 {
    let c1 = 0.5 * (h[2] - h[0]);
    let c2 = h[0] - 2.5 * h[1] + 2.0 * h[2] - 0.5 * h[3];
    let c3 = 0.5 * (h[3] - h[0]) + 1.5 * (h[1] - h[2]);
    ((c3 * t + c2) * t + c1) * t + h[1]
}

/// The loudest peak ever sent out, about -1 dBFS.
pub const CEILING: f32 = 0.89;

/// Look-ahead peak limiter. Audio under the ceiling passes through untouched; peaks above it are
/// turned down smoothly instead of clipping.
pub struct Limiter {
    n: usize,
    ceiling: f32,
    release: f32,
    delay: Vec<Frame>,
    gains: Vec<f32>,
    at: usize,
    sum: f64,
    lows: VecDeque<(u64, f32)>,
    now: u64,
    env: f32,
}

impl Limiter {
    pub fn new(rate: u32) -> Self {
        let n = (rate as usize * 3 / 1000).max(8);
        Self {
            n,
            ceiling: CEILING,
            release: 1.0 - (-1.0 / (0.08 * rate as f32)).exp(),
            delay: vec![[0.0; 2]; n],
            gains: vec![1.0; n],
            at: 0,
            sum: n as f64,
            lows: VecDeque::with_capacity(n + 2),
            now: 0,
            env: 1.0,
        }
    }

    #[inline]
    pub fn process(&mut self, x: Frame) -> Frame {
        let peak = x[0].abs().max(x[1].abs());
        let want = if peak > self.ceiling { self.ceiling / peak } else { 1.0 };

        // Lowest gain wanted by any of the last n frames.
        while self.lows.back().is_some_and(|b| b.1 >= want) {
            self.lows.pop_back();
        }
        self.lows.push_back((self.now, want));
        if self.lows.front().is_some_and(|f| f.0 + self.n as u64 <= self.now) {
            self.lows.pop_front();
        }
        self.now += 1;
        let low = self.lows.front().map_or(1.0, |f| f.1);

        self.env = if low < self.env { low } else { self.env + (low - self.env) * self.release };
        // Finish the last 0.01 dB in one go; f32 rounding would stall just short of 1.
        if low == 1.0 && self.env > 0.999 {
            self.env = 1.0;
        }

        // Averaging over the look-ahead makes the gain ramp finish exactly when the peak arrives.
        self.sum += self.env as f64 - self.gains[self.at] as f64;
        self.gains[self.at] = self.env;
        self.delay[self.at] = x;
        self.at = (self.at + 1) % self.n;
        let gain = (self.sum / self.n as f64) as f32;
        self.delay[self.at].map(|s| (s * gain).clamp(-self.ceiling, self.ceiling))
    }
}

/// The rate `MicFilter` puts out, whatever the microphone runs at. RNNoise only knows this one.
pub const MIC_RATE: u32 = 48_000;
const BLOCK: usize = DenoiseState::FRAME_SIZE;

/// Keeps typing and background noise out of the microphone. RNNoise cleans the sound and says how
/// likely it is that someone is speaking; between words the mic is turned down.
///
/// Speech is held back by two blocks (20 ms), so the mic is already open when a word starts.
pub struct MicFilter {
    step: f64,
    frac: f64,
    hist: [f32; 4],
    net: Box<DenoiseState<'static>>,
    block: [f32; BLOCK],
    filled: usize,
    late: [[f32; BLOCK]; 2],
    oldest: usize,
    voiced: u32,
    hold: u32,
    gain: f32,
}

impl MicFilter {
    pub fn new(in_rate: u32) -> Self {
        Self {
            step: in_rate as f64 / MIC_RATE as f64,
            frac: 0.0,
            hist: [0.0; 4],
            net: DenoiseState::new(),
            block: [0.0; BLOCK],
            filled: 0,
            late: [[0.0; BLOCK]; 2],
            oldest: 0,
            voiced: 0,
            hold: 0,
            gain: 0.0,
        }
    }

    /// Take one sample at the mic's rate; `out` gets the results at `MIC_RATE`.
    /// A `strength` of 0 passes the sound through untouched and without delay.
    #[inline]
    pub fn feed(&mut self, s: f32, strength: f32, mut out: impl FnMut(f32)) {
        if self.step == 1.0 {
            return self.clean(s, strength, &mut out);
        }
        self.hist = [self.hist[1], self.hist[2], self.hist[3], s];
        while self.frac < 1.0 {
            self.clean(hermite(self.hist, self.frac as f32), strength, &mut out);
            self.frac += self.step;
        }
        self.frac -= 1.0;
    }

    fn clean(&mut self, s: f32, strength: f32, out: &mut impl FnMut(f32)) {
        if strength <= 0.0 {
            return out(s);
        }
        // RNNoise works on the 16-bit scale.
        self.block[self.filled] = s * 32768.0;
        self.filled += 1;
        if self.filled < BLOCK {
            return;
        }
        self.filled = 0;
        let mut cleaned = [0.0; BLOCK];
        let speech = self.net.process_frame(&mut cleaned, &self.block);

        // A key press can look like speech for one block, so ask for two in a row.
        self.voiced = if speech >= strength * 0.9 { self.voiced + 1 } else { 0 };
        self.hold = if self.voiced >= 2 { 25 } else { self.hold.saturating_sub(1) };
        let (goal, glide) = if self.hold > 0 {
            (1.0, 1.0 / (0.003 * MIC_RATE as f32))
        } else {
            (10f32.powf(-3.0 * strength), 1.0 / (0.04 * MIC_RATE as f32))
        };
        for x in std::mem::replace(&mut self.late[self.oldest], cleaned) {
            self.gain += (goal - self.gain) * glide;
            out((x * self.gain / 32768.0).clamp(-1.0, 1.0));
        }
        self.oldest ^= 1;
    }
}

/// Reads the microphone from its own clock into the output's clock, nudging the speed by a
/// fraction of a percent so the two never drift apart.
pub struct MicReader {
    rx: Consumer<f32>,
    in_rate: f64,
    base_step: f64,
    step: f64,
    cushion: f64,
    fill: f64,
    primed: bool,
    hist: [f32; 4],
    frac: f64,
}

impl MicReader {
    pub fn new(rx: Consumer<f32>, in_rate: u32, out_rate: u32) -> Self {
        let base_step = in_rate as f64 / out_rate as f64;
        Self {
            rx,
            in_rate: in_rate as f64,
            base_step,
            step: base_step,
            cushion: in_rate as f64 * 0.012,
            fill: 0.0,
            primed: false,
            hist: [0.0; 4],
            frac: 0.0,
        }
    }

    /// Call once per output block, before `next`.
    pub fn begin(&mut self, frames: usize) {
        let mut have = self.rx.slots() as f64;
        let goal = frames as f64 * self.base_step + self.cushion;
        if !self.primed {
            if have < goal {
                return;
            }
            self.primed = true;
            self.fill = have;
        }
        if have > goal * 3.0 + self.in_rate * 0.05 {
            // Fell far behind, e.g. after the PC slept: skip to the present.
            while have > goal && self.rx.pop().is_ok() {
                have -= 1.0;
            }
            self.fill = have;
        }
        self.fill += (have - self.fill) * 0.02;
        let error = ((self.fill - goal) / goal).clamp(-1.0, 1.0);
        self.step = self.base_step * (1.0 + error * 0.004);
    }

    #[inline]
    pub fn next(&mut self) -> f32 {
        if !self.primed {
            return 0.0;
        }
        while self.frac >= 1.0 {
            match self.rx.pop() {
                Ok(s) => {
                    self.hist = [self.hist[1], self.hist[2], self.hist[3], s];
                    self.frac -= 1.0;
                }
                Err(_) => {
                    // Ran dry. Refill with a slightly bigger cushion so it does not repeat.
                    self.primed = false;
                    self.cushion = (self.cushion + self.in_rate * 0.005).min(self.in_rate * 0.08);
                    self.hist = [0.0; 4];
                    self.frac = 0.0;
                    return 0.0;
                }
            }
        }
        let y = hermite(self.hist, self.frac as f32);
        self.frac += self.step;
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_is_transparent_below_ceiling_and_never_exceeds_it() {
        let mut l = Limiter::new(48_000);
        let quiet: Vec<f32> = (0..9600).map(|i| (i as f32 * 0.05).sin() * 0.8).collect();
        let out: Vec<f32> = quiet.iter().map(|&s| l.process([s, -s])[0]).collect();
        let d = l.n - 1;
        for i in d..quiet.len() {
            assert_eq!(out[i], quiet[i - d], "sample {i} was altered");
        }

        let mut top = 0f32;
        for i in 0..96_000 {
            let burst = if (i / 4000) % 2 == 0 { 4.0 } else { 0.3 };
            let s = (i as f32 * 0.31).sin() * burst;
            let o = l.process([s, s * 0.5]);
            top = top.max(o[0].abs());
        }
        assert!(top <= 0.89 && top > 0.8, "peak {top}");

        // Fully recovers afterwards.
        for _ in 0..96_000 {
            l.process([0.1, 0.1]);
        }
        assert_eq!(l.process([0.1, 0.1]), [0.1, 0.1]);
    }

    /// Deterministic noise between -1 and 1.
    fn noise(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *seed as f32 / u32::MAX as f32 * 2.0 - 1.0
    }

    /// Short, loud, clicky bursts about nine times a second, like fast typing.
    fn typing(samples: usize) -> Vec<f32> {
        let mut seed = 7;
        (0..samples)
            .map(|i| {
                let t = (i % 5300) as f32 / 48_000.0;
                noise(&mut seed) * (0.3 * (-t / 0.004).exp() + 0.12 * (-(t - 0.05).abs() / 0.003).exp())
            })
            .collect()
    }

    fn filtered(input: &[f32], rate: u32, strength: f32) -> Vec<f32> {
        let mut f = MicFilter::new(rate);
        let mut out = Vec::new();
        input.iter().for_each(|&s| f.feed(s, strength, |y| out.push(y)));
        out
    }

    fn db(x: &[f32]) -> f32 {
        10.0 * (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).max(1e-12).log10()
    }

    #[test]
    fn mic_filter_off_changes_nothing_and_rates_convert() {
        let keys = typing(48_000);
        assert_eq!(filtered(&keys, 48_000, 0.0), keys);
        for rate in [16_000, 44_100, 96_000] {
            let n = filtered(&vec![0.1; rate as usize], rate, 0.0).len() as i32;
            assert!((n - 48_000).abs() <= 3, "{rate} Hz gave {n}");
        }
    }

    #[test]
    fn mic_filter_silences_typing() {
        let keys = typing(48_000 * 5);
        for strength in [0.4, 0.6, 1.0] {
            let drop = db(&keys) - db(&filtered(&keys, 48_000, strength)[48_000..]);
            println!("typing at {strength}: {drop:.1} dB quieter");
            assert!(drop > 25.0, "only {drop} dB at {strength}");
        }
    }

    /// Needs speech.wav in SOUNDBOARD_SAMPLES. Run with --ignored.
    #[test]
    #[ignore]
    fn mic_filter_keeps_speech() {
        let Some(dir) = std::env::var_os("SOUNDBOARD_SAMPLES") else { return };
        let clip = crate::clip::Clip::load(&std::path::Path::new(&dir).join("speech.wav")).unwrap();
        let voice: Vec<f32> = clip.frames.iter().map(|f| f[0]).collect();
        let mixed: Vec<f32> = voice.iter().zip(typing(voice.len())).map(|(v, k)| v + k * 0.3).collect();
        // RNNoise lags one block, and the filter two more.
        let lag = BLOCK * 3;
        for (label, input) in [("clean", &voice), ("with typing", &mixed)] {
            for strength in [0.3, 0.6, 0.8, 1.0] {
                let out = filtered(input, 48_000, strength);
                let (mut kept, mut spoken) = (0, 0);
                for at in (0..out.len() - lag - BLOCK).step_by(BLOCK) {
                    let (v, o) = (db(&voice[at..at + BLOCK]), db(&out[at + lag..at + lag + BLOCK]));
                    if v > -35.0 {
                        spoken += 1;
                        kept += (o > v - 10.0) as u32;
                    }
                }
                let share = kept as f32 / spoken as f32;
                println!("{label}, {strength}: kept {:.1}% of {spoken} spoken blocks", share * 100.0);
                assert!(strength > 0.6 || share > 0.9, "lost speech: {share}");
            }
        }
        let start = std::time::Instant::now();
        filtered(&voice, 48_000, 0.6);
        println!("cost: {:.2}% of a core", start.elapsed().as_secs_f32() / clip.seconds() * 100.0);
    }

    #[test]
    fn mic_survives_clock_drift_without_dropouts() {
        // The mic runs 0.1% fast and at a different rate; blocks arrive every 10 ms.
        for drift in [0.999, 1.001] {
            let (mut tx, rx) = rtrb::RingBuffer::new(44_100);
            let mut mic = MicReader::new(rx, 44_100, 48_000);
            let (mut owed, mut phase) = (0.0f64, 0.0f32);
            let (mut dry, mut worst) = (0, 0usize);
            for block in 0..12_000 {
                owed += 441.0 * drift;
                while owed >= 1.0 {
                    phase = (phase + 0.03) % std::f32::consts::TAU;
                    tx.push(phase.sin()).expect("mic ring overflowed");
                    owed -= 1.0;
                }
                mic.begin(480);
                for _ in 0..480 {
                    mic.next();
                }
                if block > 200 {
                    dry += !mic.primed as usize;
                    worst = worst.max(mic.rx.slots());
                }
            }
            assert_eq!(dry, 0, "dropouts at drift {drift}");
            assert!(worst < 44_100 / 20, "latency grew to {worst} samples");
        }
    }
}
