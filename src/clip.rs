//! Turns an audio file into 48 kHz stereo samples in memory, ready to play instantly.

use crate::dsp::{CEILING, Frame};
use std::path::Path;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

pub const RATE: u32 = 48_000;
pub const EXTENSIONS: &[&str] = &[
    "mp3", "wav", "ogg", "oga", "flac", "m4a", "aac", "mp4", "aif", "aiff", "mkv", "webm",
];
const MAX_SECONDS: usize = 10 * 60;
const TARGET_LUFS: f64 = -18.0;

pub struct Clip {
    pub frames: Vec<Frame>,
    /// Gain that brings this clip to the shared loudness target.
    pub level_gain: f32,
    /// The most gain this clip takes before its peaks have to be squashed.
    pub max_gain: f32,
}

impl Clip {
    pub fn seconds(&self) -> f32 {
        self.frames.len() as f32 / RATE as f32
    }

    pub fn new(frames: Vec<Frame>, level_gain: f32) -> Clip {
        let max_gain = CEILING / peak(&frames).max(1e-5);
        Clip { frames, level_gain, max_gain }
    }

    pub fn load(path: &Path) -> Result<Clip, String> {
        let (frames, rate) = decode(path)?;
        let frames = resample(frames, rate);
        let level_gain = level_gain(&frames);
        Ok(Clip::new(frames, level_gain))
    }
}

fn decode(path: &Path) -> Result<(Vec<Frame>, u32), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Can't open the file: {e}"))?;
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let unsupported = |_| "This file type isn't supported. Try MP3, WAV, OGG, FLAC or M4A.".to_string();
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            MediaSourceStream::new(Box::new(file), Default::default()),
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(unsupported)?;
    let track = format.default_track(TrackType::Audio).ok_or("There's no audio in this file.")?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or("There's no audio in this file.")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(unsupported)?;

    let mut frames: Vec<Frame> = Vec::new();
    let mut rate = 0;
    let mut block: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            // A truncated file still plays up to where it was cut off.
            Err(_) if !frames.is_empty() => break,
            Err(e) => return Err(format!("Can't read the file: {e}")),
        };
        if packet.track_id != track_id {
            continue;
        }
        let audio = match decoder.decode(&packet) {
            Ok(a) => a,
            Err(SymError::DecodeError(_)) => continue,
            Err(_) if !frames.is_empty() => break,
            Err(e) => return Err(format!("Can't decode the file: {e}")),
        };
        let channels = audio.spec().channels().count();
        let this_rate = audio.spec().rate();
        if channels == 0 || this_rate == 0 {
            continue;
        }
        if rate == 0 {
            rate = this_rate;
        } else if rate != this_rate {
            break;
        }
        audio.copy_to_vec_interleaved(&mut block);
        let clean = |s: f32| if s.is_finite() { s } else { 0.0 };
        frames.extend(block.chunks_exact(channels).map(|c| match channels {
            1 => [clean(c[0]); 2],
            2 | 4 => [clean(c[0]), clean(c[1])],
            // 3.0, 5.1 and similar: keep the dialogue from the centre channel.
            _ => {
                let mid = clean(c[2]) * 0.707;
                [clean(c[0]) + mid, clean(c[1]) + mid]
            }
        }));
        if frames.len() > MAX_SECONDS * rate as usize {
            return Err("Sounds can be up to 10 minutes long.".into());
        }
    }
    if frames.is_empty() {
        return Err("There's no audio in this file.".into());
    }
    Ok((frames, rate))
}

/// Windowed-sinc polyphase resampler to 48 kHz.
fn resample(input: Vec<Frame>, rate: u32) -> Vec<Frame> {
    if rate == RATE {
        return input;
    }
    fn gcd(a: usize, b: usize) -> usize {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let g = gcd(RATE as usize, rate as usize);
    let (up, down) = (RATE as usize / g, rate as usize / g);
    let ratio = up as f64 / down as f64;
    let cutoff = ratio.min(1.0) * 0.96;
    let half = (32.0 / ratio.min(1.0)).ceil() as usize;
    let taps = half * 2;

    let mut table = vec![0f32; up * taps];
    for (phase, row) in table.chunks_exact_mut(taps).enumerate() {
        let offset = phase as f64 / up as f64;
        let mut coeffs = vec![0f64; taps];
        for (k, c) in coeffs.iter_mut().enumerate() {
            let x = k as f64 - (half as f64 - 1.0) - offset;
            let w = (x / half as f64).clamp(-1.0, 1.0) * std::f64::consts::PI;
            let window = 0.42 + 0.5 * w.cos() + 0.08 * (2.0 * w).cos();
            let a = std::f64::consts::PI * x * cutoff;
            let sinc = if a.abs() < 1e-9 { 1.0 } else { a.sin() / a };
            *c = sinc * window;
        }
        let sum: f64 = coeffs.iter().sum();
        for (r, c) in row.iter_mut().zip(&coeffs) {
            *r = (c / sum) as f32;
        }
    }

    let total = (input.len() * up).div_ceil(down);
    let mut out = Vec::with_capacity(total);
    for n in 0..total {
        let at = n * down;
        let (whole, phase) = (at / up, at % up);
        let row = &table[phase * taps..(phase + 1) * taps];
        let first = whole as isize - (half as isize - 1);
        let mut acc = [0f32; 2];
        for (k, c) in row.iter().enumerate() {
            let i = first + k as isize;
            if i >= 0 && (i as usize) < input.len() {
                let s = input[i as usize];
                acc[0] += s[0] * c;
                acc[1] += s[1] * c;
            }
        }
        out.push(acc);
    }
    out
}

fn peak(frames: &[Frame]) -> f32 {
    frames.iter().fold(0f32, |m, f| m.max(f[0].abs()).max(f[1].abs()))
}

fn level_gain(frames: &[Frame]) -> f32 {
    let peak = peak(frames);
    if peak < 1e-5 {
        return 1.0;
    }
    let measured = ebur128::EbuR128::new(2, RATE, ebur128::Mode::I)
        .ok()
        .and_then(|mut meter| {
            meter.add_frames_f32(frames.as_flattened()).ok()?;
            meter.loudness_global().ok()
        })
        .filter(|l| l.is_finite());
    // Clips under 0.4 s are too short for a loudness reading, so use their average power.
    let lufs = measured.unwrap_or_else(|| {
        let power: f64 = frames.iter().map(|f| (f[0] * f[0] + f[1] * f[1]) as f64).sum();
        10.0 * (power / frames.len() as f64).max(1e-10).log10() - 0.691
    });
    let gain = 10f64.powf((TARGET_LUFS - lufs).clamp(-24.0, 12.0) / 20.0) as f32;
    gain.min(CEILING / peak)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A 16-bit stereo sine WAV.
    pub fn sine_wav(path: &Path, rate: u32, hz: f32, amp: f32, seconds: f32) {
        let n = (rate as f32 * seconds) as u32;
        let mut b = Vec::new();
        b.extend(b"RIFF");
        b.extend((36 + n * 4).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(2u16.to_le_bytes());
        b.extend(rate.to_le_bytes());
        b.extend((rate * 4).to_le_bytes());
        b.extend(4u16.to_le_bytes());
        b.extend(16u16.to_le_bytes());
        b.extend(b"data");
        b.extend((n * 4).to_le_bytes());
        for i in 0..n {
            let s = (i as f32 * hz * std::f32::consts::TAU / rate as f32).sin() * amp;
            let v = ((s * 32767.0) as i16).to_le_bytes();
            b.extend(v);
            b.extend(v);
        }
        std::fs::write(path, b).unwrap();
    }

    #[test]
    fn decodes_resamples_and_levels() {
        let dir = std::env::temp_dir().join(format!("soundboard-clip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut leveled = Vec::new();
        for (rate, amp) in [(44_100, 0.1), (48_000, 0.7), (96_000, 0.3), (22_050, 0.3)] {
            let p = dir.join(format!("{rate}.wav"));
            sine_wav(&p, rate, 1000.0, amp, 1.0);
            let clip = Clip::load(&p).unwrap();
            assert!((clip.seconds() - 1.0).abs() < 0.001);
            let mut worst = 0f32;
            for i in 4800..43_200 {
                let want = (i as f32 / 48.0 * std::f32::consts::TAU).sin() * amp;
                worst = worst.max((clip.frames[i][0] - want).abs());
            }
            assert!(worst < 0.002, "{rate} Hz error {worst}");
            leveled.push(amp * clip.level_gain);
        }
        let (lo, hi) = leveled.iter().fold((9f32, 0f32), |(l, h), &v| (l.min(v), h.max(v)));
        assert!(hi / lo < 1.03, "not evenly loud: {leveled:?}");

        let junk = dir.join("junk.mp3");
        std::fs::write(&junk, b"definitely not audio").unwrap();
        assert!(Clip::load(&junk).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Decodes every file in the folder named by SOUNDBOARD_SAMPLES. Run with --ignored.
    #[test]
    #[ignore]
    fn sample_files() {
        let Some(dir) = std::env::var_os("SOUNDBOARD_SAMPLES") else { return };
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let clip = Clip::load(&entry.path()).unwrap_or_else(|e| panic!("{:?}: {e}", entry.path()));
            println!("{:?}: {:.2} s, gain {:.2}", entry.file_name(), clip.seconds(), clip.level_gain);
            assert!(clip.seconds() > 0.05);
        }
    }
}