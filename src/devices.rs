//! Finds audio devices, keeps the chosen ones open, and reopens them when they are replugged.

use crate::config::{Choice, Routing};
use crate::dsp::{MIC_RATE, MicFilter, MicReader};
use crate::engine::{Bus, Controls, Engine};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, Sample, SampleFormat, SizedSample};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, PartialEq, Debug)]
pub struct Dev {
    pub id: String,
    pub name: String,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub enum Status {
    #[default]
    Off,
    Live(String),
    /// Chosen, but unplugged right now.
    Missing(String),
    /// No virtual cable was found.
    NoCable,
    /// The same device is already used by another slot.
    Same,
    /// The mic is the far end of the cable we play into.
    Loop,
    Failed(String),
}

#[derive(Clone, PartialEq, Default)]
pub struct Snapshot {
    pub inputs: Vec<Dev>,
    pub outputs: Vec<Dev>,
    pub mic: Status,
    pub main: Status,
    pub monitor: Status,
}

/// Virtual cables, whose other end shows up as a microphone Discord can use.
pub fn is_cable(name: &str) -> bool {
    let n = name.to_lowercase();
    ["vb-audio", "voicemeeter", "virtual cable", "virtual audio"].iter().any(|k| n.contains(k))
}

/// The hardware part of "Headphones (High Definition Audio Device)".
pub fn hardware(name: &str) -> &str {
    name.split_once('(').map_or(name, |(_, rest)| rest.trim_end_matches(')'))
}

/// Pick the device for a slot, or the reason there isn't one.
fn resolve(choice: &Choice, list: &[Dev], default: Option<&str>, want_cable: bool) -> Result<Dev, Status> {
    match choice {
        Choice::Off => Err(Status::Off),
        Choice::Device { id, name } => list
            .iter()
            .find(|d| d.id == *id)
            // A different USB port gives the same device a new id.
            .or_else(|| list.iter().find(|d| d.name == *name))
            .cloned()
            .ok_or_else(|| Status::Missing(name.clone())),
        Choice::Auto if want_cable => list
            .iter()
            .find(|d| d.name.to_lowercase().starts_with("cable input"))
            // Fresh installs call it "Speakers". "CABLE In 16 Ch" is a multichannel extra.
            .or_else(|| list.iter().find(|d| is_cable(&d.name) && !d.name.contains("16")))
            .or_else(|| list.iter().find(|d| is_cable(&d.name)))
            .cloned()
            .ok_or(Status::NoCable),
        // Installing a virtual cable often makes it the Windows default; skip it here.
        Choice::Auto => list
            .iter()
            .find(|d| Some(d.id.as_str()) == default && !is_cable(&d.name))
            .or_else(|| list.iter().find(|d| !is_cable(&d.name)))
            .cloned()
            .ok_or(Status::Off),
    }
}

struct Open {
    dev: Dev,
    rate: u32,
    broken: Arc<AtomicBool>,
    _stream: cpal::Stream,
}

impl Open {
    fn is(&self, dev: &Dev) -> bool {
        self.dev.id == dev.id && !self.broken.load(Relaxed)
    }
}

pub struct Devices {
    tx: Sender<Routing>,
    snapshot: Arc<Mutex<Snapshot>>,
}

impl Devices {
    pub fn start(engine: Arc<Engine>, routing: Routing, wake: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let shared = snapshot.clone();
        std::thread::Builder::new()
            .name("devices".into())
            .spawn(move || run(engine, routing, rx, shared, wake))
            .expect("start device thread");
        Self { tx, snapshot }
    }

    pub fn route(&self, routing: Routing) {
        let _ = self.tx.send(routing);
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.lock().unwrap().clone()
    }
}

fn run(
    engine: Arc<Engine>,
    mut routing: Routing,
    rx: Receiver<Routing>,
    shared: Arc<Mutex<Snapshot>>,
    wake: impl Fn(),
) {
    let host = cpal::default_host();
    let (mut main, mut monitor, mut mic): (Option<Open>, Option<Open>, Option<Open>) = (None, None, None);
    loop {
        let inputs = list(host.input_devices());
        let outputs = list(host.output_devices());
        let id_of = |d: Option<cpal::Device>| d.and_then(|d| d.id().ok()).map(|i| i.to_string());
        let default_in = id_of(host.default_input_device());
        let default_out = id_of(host.default_output_device());

        let want_main = resolve(&routing.main, &outputs, None, true);
        let mut want_monitor = resolve(&routing.monitor, &outputs, default_out.as_deref(), false);
        let mut want_mic = resolve(&routing.mic, &inputs, default_in.as_deref(), false);
        if let Ok(m) = &want_main {
            if want_monitor.as_ref().is_ok_and(|d| d.id == m.id) {
                want_monitor = Err(Status::Same);
            }
            if want_mic.as_ref().is_ok_and(|d| is_cable(&m.name) && hardware(&d.name) == hardware(&m.name)) {
                want_mic = Err(Status::Loop);
            }
        }

        let open_output = |slot: &mut Option<Open>, want: Result<Dev, Status>, bus: Bus| -> (Status, bool) {
            let dev = match want {
                Ok(d) => d,
                Err(status) => {
                    let had = slot.take().is_some();
                    engine.detach(bus);
                    return (status, had);
                }
            };
            if slot.as_ref().is_some_and(|o| o.is(&dev)) {
                return (Status::Live(dev.name), false);
            }
            *slot = None;
            match output(&host, &dev, &engine, bus) {
                Ok(open) => {
                    *slot = Some(open);
                    (Status::Live(dev.name), true)
                }
                Err(e) => {
                    engine.detach(bus);
                    (Status::Failed(e), true)
                }
            }
        };
        let (main_status, main_changed) = open_output(&mut main, want_main, Bus::Main);
        let (monitor_status, _) = open_output(&mut monitor, want_monitor, Bus::Monitor);

        let mic_status = match want_mic {
            Err(status) => {
                if mic.take().is_some() {
                    engine.set_mic(None);
                }
                status
            }
            // The mic feeds the main output, so a new output needs a new connection.
            Ok(dev) if !main_changed && mic.as_ref().is_some_and(|o| o.is(&dev)) => Status::Live(dev.name),
            Ok(dev) => {
                mic = None;
                let out_rate = main.as_ref().map_or(48_000, |o| o.rate);
                match input(&host, &dev, engine.controls.clone(), out_rate) {
                    Ok((open, reader)) => {
                        engine.set_mic(Some(reader));
                        mic = Some(open);
                        Status::Live(dev.name)
                    }
                    Err(e) => {
                        engine.set_mic(None);
                        Status::Failed(e)
                    }
                }
            }
        };

        let next = Snapshot { inputs, outputs, mic: mic_status, main: main_status, monitor: monitor_status };
        let changed = {
            let mut s = shared.lock().unwrap();
            let changed = *s != next;
            *s = next;
            changed
        };
        if changed {
            wake();
        }

        match rx.recv_timeout(Duration::from_millis(1500)) {
            Ok(r) => routing = rx.try_iter().last().unwrap_or(r),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn list<I: Iterator<Item = cpal::Device>>(devices: Result<I, cpal::Error>) -> Vec<Dev> {
    let mut found: Vec<Dev> = devices
        .into_iter()
        .flatten()
        .filter_map(|d| {
            Some(Dev { id: d.id().ok()?.to_string(), name: d.description().ok()?.name().to_owned() })
        })
        .collect();
    found.sort_by_key(|d| d.name.to_lowercase());
    found
}

fn find(host: &cpal::Host, dev: &Dev) -> Result<cpal::Device, String> {
    let id = dev.id.parse().map_err(|e: cpal::Error| e.to_string())?;
    host.device_by_id(&id).ok_or_else(|| "It was just unplugged.".to_string())
}

fn explain(e: cpal::Error) -> String {
    match e.kind() {
        ErrorKind::DeviceBusy => "Another app has exclusive use of it.".into(),
        ErrorKind::PermissionDenied => {
            "Windows is blocking it. Allow desktop apps under Settings > Privacy > Microphone.".into()
        }
        _ => e.to_string(),
    }
}

fn on_error(broken: Arc<AtomicBool>) -> impl FnMut(cpal::Error) + Send + 'static {
    move |e| {
        // A missed deadline or missing priority boost is harmless; anything else needs a reopen.
        if !matches!(e.kind(), ErrorKind::Xrun | ErrorKind::RealtimeDenied) {
            broken.store(true, Relaxed);
        }
    }
}

fn output(host: &cpal::Host, dev: &Dev, engine: &Engine, bus: Bus) -> Result<Open, String> {
    let device = find(host, dev)?;
    let config = device.default_output_config().map_err(explain)?.config();
    let channels = config.channels as usize;
    let mut mixer = engine.attach(bus, config.sample_rate);
    let broken = Arc::new(AtomicBool::new(false));
    // Windows converts from f32 itself when a device wants another format.
    let stream = device
        .build_output_stream::<f32, _, _>(
            config,
            move |data, _| mixer.render(data, channels),
            on_error(broken.clone()),
            None,
        )
        .map_err(explain)?;
    stream.play().map_err(explain)?;
    // Without this, Windows turns us down by 80% whenever Discord starts a call.
    if let Ok(id) = dev.id.parse::<cpal::DeviceId>() {
        let _ = opt_out_of_ducking(id.id());
    }
    Ok(Open { dev: dev.clone(), rate: config.sample_rate, broken, _stream: stream })
}

fn opt_out_of_ducking(endpoint: &str) -> windows::core::Result<()> {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::*;
    use windows::core::{HSTRING, Interface};
    unsafe {
        // Already initialised by cpal on this thread; a repeat call is harmless.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let manager: IAudioSessionManager =
            all.GetDevice(&HSTRING::from(endpoint))?.Activate(CLSCTX_ALL, None)?;
        let session: IAudioSessionControl2 = manager.GetAudioSessionControl(None, 0)?.cast()?;
        session.SetDuckingPreference(true)
    }
}

fn input(
    host: &cpal::Host,
    dev: &Dev,
    controls: Arc<Controls>,
    out_rate: u32,
) -> Result<(Open, MicReader), String> {
    let device = find(host, dev)?;
    let supported = device.default_input_config().map_err(explain)?;
    let config = supported.config();
    let rate = config.sample_rate;
    let (tx, rx) = rtrb::RingBuffer::new(MIC_RATE as usize);
    let broken = Arc::new(AtomicBool::new(false));
    let stream = match supported.sample_format() {
        SampleFormat::F32 => capture::<f32>(&device, config, tx, controls, broken.clone()),
        SampleFormat::I16 => capture::<i16>(&device, config, tx, controls, broken.clone()),
        SampleFormat::I32 => capture::<i32>(&device, config, tx, controls, broken.clone()),
        other => return Err(format!("It uses an unsupported format ({other}).")),
    }
    .map_err(explain)?;
    stream.play().map_err(explain)?;
    let open = Open { dev: dev.clone(), rate, broken, _stream: stream };
    Ok((open, MicReader::new(rx, MIC_RATE, out_rate)))
}

fn capture<T: SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut tx: rtrb::Producer<f32>,
    controls: Arc<Controls>,
    broken: Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let mut filter = MicFilter::new(config.sample_rate);
    device.build_input_stream::<T, _, _>(
        config,
        move |data, _| {
            let mut peak = 0f32;
            let strength = controls.mic_filter.get();
            for frame in data.chunks_exact(channels) {
                let sum: f32 = frame.iter().map(|&s| f32::from_sample(s)).sum();
                let s = if sum.is_finite() { sum / channels as f32 } else { 0.0 };
                filter.feed(s, strength, |s| {
                    peak = peak.max(s.abs());
                    let _ = tx.push(s); // full only when no output is reading
                });
            }
            controls.mic_peak.raise(peak);
        },
        on_error(broken),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests that use real devices take turns, so they don't hear each other.
    static HARDWARE: Mutex<()> = Mutex::new(());

    fn dev(name: &str) -> Dev {
        Dev { id: format!("id-{name}"), name: name.into() }
    }

    #[test]
    fn picks_sensible_devices() {
        let outs = [dev("CABLE Input (VB-Audio Virtual Cable)"), dev("Headphones (Realtek)")];
        let cable = Some("id-CABLE Input (VB-Audio Virtual Cable)");
        assert_eq!(resolve(&Choice::Auto, &outs, None, true).unwrap(), outs[0]);
        assert_eq!(resolve(&Choice::Auto, &outs, cable, false).unwrap(), outs[1]);
        assert_eq!(resolve(&Choice::Auto, &outs[1..], None, true), Err(Status::NoCable));
        let fresh = [dev("CABLE In 16 Ch (VB-Audio Virtual Cable)"), dev("Speakers (VB-Audio Virtual Cable)")];
        assert_eq!(resolve(&Choice::Auto, &fresh, None, true).unwrap(), fresh[1]);
        let moved = Choice::Device { id: "old-port".into(), name: outs[1].name.clone() };
        assert_eq!(resolve(&moved, &outs, None, false).unwrap(), outs[1]);
        let gone = Choice::Device { id: "x".into(), name: "USB mic".into() };
        assert_eq!(resolve(&gone, &outs, None, false), Err(Status::Missing("USB mic".into())));
        assert_eq!(hardware("CABLE Output (VB-Audio Virtual Cable)"), hardware(&outs[0].name));
    }

    /// Opens this PC's real mic and headphones (silently). Run with --ignored.
    #[test]
    #[ignore]
    fn real_hardware() {
        let _turn = HARDWARE.lock().unwrap_or_else(|e| e.into_inner());
        let engine = Arc::new(Engine::default());
        let d = Devices::start(engine.clone(), Routing::default(), || {});
        std::thread::sleep(Duration::from_secs(4));
        let s = d.snapshot();
        for (kind, list) in [("in", &s.inputs), ("out", &s.outputs)] {
            list.iter().for_each(|x| println!("{kind}: {}", x.name));
        }
        println!("mic {:?}\nmain {:?}\nmonitor {:?}", s.mic, s.main, s.monitor);
        println!("mic peak {}", engine.controls.mic_peak.get());
        assert!(matches!(s.mic, Status::Live(_)) && matches!(s.monitor, Status::Live(_)));

        // Play a silent sound through the real output and check that it runs in real time.
        engine.sync(&crate::config::SoundCfg { id: 1, ..Default::default() });
        let frames = vec![[0.0; 2]; 48_000];
        engine.set_clip(1, Ok(crate::clip::Clip::new(frames, 1.0)));
        engine.trigger(1);
        std::thread::sleep(Duration::from_millis(500));
        let at = engine.playing()[&1];
        println!("progress after 0.5 s: {at}");
        assert!((0.35..0.65).contains(&at));
        std::thread::sleep(Duration::from_millis(900));
        assert!(engine.playing().is_empty());

        // If there is a digital output, use it in place of a virtual cable: the mic should reach it.
        if let Some(out) = s.outputs.iter().find(|o| o.name.contains("S/PDIF")) {
            engine.controls.mic.set(1.0);
            engine.controls.mic_on.store(true, Relaxed);
            let main = Choice::Device { id: out.id.clone(), name: out.name.clone() };
            d.route(Routing { main, ..Default::default() });
            std::thread::sleep(Duration::from_secs(2));
            // The output lags the mic, so start its window later: it then only covers audio
            // that the mic window has seen too.
            engine.controls.mic_peak.take();
            std::thread::sleep(Duration::from_millis(300));
            engine.controls.main_peak.take();
            std::thread::sleep(Duration::from_secs(1));
            let (heard, sent) = (engine.controls.mic_peak.get(), engine.controls.main_peak.get());
            println!("mic heard {heard}, sent to main {sent}");
            assert!(sent > 0.0 && sent <= heard * 1.05);
        }
    }

    /// Plays a tone into the virtual cable and records it from the end Discord listens to.
    #[test]
    #[ignore]
    fn cable_delivers_sound_unchanged() {
        let _turn = HARDWARE.lock().unwrap_or_else(|e| e.into_inner());
        let engine = Arc::new(Engine::default());
        engine.controls.sounds.set(1.0);
        let routing = Routing { mic: Choice::Off, monitor: Choice::Off, main: Choice::Auto };
        let d = Devices::start(engine.clone(), routing, || {});
        std::thread::sleep(Duration::from_secs(3));
        let s = d.snapshot();
        println!("cable main {:?}", s.main);
        let Status::Live(main) = &s.main else { return println!("cable not installed") };
        let far = s.inputs.iter().find(|i| hardware(&i.name) == hardware(main)).unwrap();

        let device = find(&cpal::default_host(), far).unwrap();
        let config = device.default_input_config().unwrap().config();
        let rate = MIC_RATE as f64;
        let (tx, mut rx) = rtrb::RingBuffer::new(rate as usize * 6);
        let broken = Arc::new(AtomicBool::new(false));
        let stream = capture::<f32>(&device, config, tx, Arc::default(), broken).unwrap();
        stream.play().unwrap();

        // Two loudness levels: a compressor would push them closer together.
        engine.sync(&crate::config::SoundCfg { id: 1, even: false, ..Default::default() });
        let frames = (0..48_000 * 3)
            .map(|i| {
                let amp = if i < 72_000 { 0.5 } else { 0.05 };
                [(i as f32 * 1000.0 * std::f32::consts::TAU / 48_000.0).sin() * amp; 2]
            })
            .collect();
        engine.set_clip(1, Ok(crate::clip::Clip::new(frames, 1.0)));
        engine.trigger(1);
        std::thread::sleep(Duration::from_millis(3600));
        let heard: Vec<f32> = std::iter::from_fn(|| rx.pop().ok()).collect();
        let start = heard.iter().position(|s| s.abs() > 0.1).expect("nothing came through the cable");

        // Level of the 1 kHz tone, and everything that is not the tone.
        let measure = |from: f64| {
            let at = start + (from * rate) as usize;
            let part = &heard[at..at + (rate * 0.8) as usize];
            let w = std::f64::consts::TAU * 1000.0 / rate;
            let (mut a, mut b, mut power) = (0.0, 0.0, 0.0);
            for (i, &x) in part.iter().enumerate() {
                let (sin, cos) = (w * i as f64).sin_cos();
                a += x as f64 * sin;
                b += x as f64 * cos;
                power += (x as f64).powi(2);
            }
            let n = part.len() as f64;
            let amp = 2.0 * a.hypot(b) / n;
            (amp, ((power / n - amp * amp / 2.0).max(0.0) * 2.0).sqrt() / amp)
        };
        let (loud, quiet) = (measure(0.3), measure(1.9));
        println!("cable loud {loud:?} quiet {quiet:?} ratio {:.3}", loud.0 / quiet.0);
        assert!((loud.0 / 0.5 - 1.0).abs() < 0.02 && (loud.0 / quiet.0 / 10.0 - 1.0).abs() < 0.02);
        assert!(loud.1 < 0.02, "distortion {}", loud.1);
    }
}