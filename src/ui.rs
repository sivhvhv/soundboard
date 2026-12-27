//! The window.

use crate::clip::{Clip, EXTENSIONS};
use crate::config::{self, Choice, Config, Mode, SoundCfg};
use crate::devices::{Dev, Devices, Snapshot, Status, hardware, is_cable};
use crate::engine::{Engine, PadState, taper};
use crate::keys::{Combo, Hotkeys, Target};
use crate::theme::{self, *};
use crate::tray::{Tray, TrayEvent};
use eframe::egui::{
    self, Align, Align2, Button, Color32, ComboBox, Frame, Id, Layout, Margin, Panel, Rect, RichText, ScrollArea,
    Sense, Slider, Stroke, TextEdit, Ui, UiBuilder, pos2, vec2,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CABLE_URL: &str = "https://vb-audio.com/Cable/";
const TILE: egui::Vec2 = vec2(172.0, 124.0);

/// Work for the background loaders, so big files never freeze the window.
enum Job {
    Load { id: u64, path: PathBuf },
    Import { id: u64, source: PathBuf },
}

enum Event {
    Picked(Vec<PathBuf>),
    Imported { id: u64, name: String, file: String, clip: Clip },
    Failed { name: String, why: String },
}

pub struct App {
    cfg: Config,
    unsaved: Option<Instant>,
    engine: Arc<Engine>,
    devices: Devices,
    keys: Arc<Hotkeys>,
    jobs: Sender<Job>,
    events: Receiver<Event>,
    events_tx: Sender<Event>,
    importing: usize,
    picking: bool,
    editing: Option<u64>,
    confirm_remove: bool,
    guide: bool,
    toast: Option<(String, Instant)>,
    mic_meter: f32,
    main_meter: f32,
    tray: Tray,
    tray_events: Receiver<TrayEvent>,
    quitting: bool,
    /// Frames left before hiding, when started with --minimized (the Windows startup shortcut).
    /// The window is only shown after its first frame, which would undo hiding it earlier.
    hide_in: Option<u8>,
    grid: egui::TextureHandle,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::install(&cc.egui_ctx);
        let cfg = Config::load();
        let engine = Arc::new(Engine::default());
        let wake = || {
            let ctx = cc.egui_ctx.clone();
            move || ctx.request_repaint()
        };
        let (events_tx, events) = channel();
        let jobs = start_loaders(engine.clone(), events_tx.clone(), cc.egui_ctx.clone());
        let (tray_tx, tray_events) = channel();
        let wake_tray = wake();
        let tray = Tray::start(move |event| {
            let _ = tray_tx.send(event);
            wake_tray();
        });
        let mut app = Self {
            tray,
            tray_events,
            quitting: false,
            devices: Devices::start(engine.clone(), cfg.routing.clone(), wake()),
            keys: Hotkeys::start(engine.clone(), wake()),
            engine,
            jobs,
            events,
            events_tx,
            unsaved: None,
            importing: 0,
            picking: false,
            editing: None,
            confirm_remove: false,
            guide: false,
            toast: None,
            mic_meter: 0.0,
            main_meter: 0.0,
            hide_in: std::env::args().any(|a| a == "--minimized").then_some(1),
            grid: theme::grid(&cc.egui_ctx),
            cfg,
        };
        for s in &app.cfg.sounds {
            app.engine.sync(s);
            let _ = app.jobs.send(Job::Load { id: s.id, path: config::sounds_dir().join(&s.file) });
        }
        app.apply();
        app.unsaved = None;
        app
    }

    /// Push settings to the audio engine and hotkeys, and save them shortly.
    fn apply(&mut self) {
        let c = &self.engine.controls;
        c.sounds.set(taper(self.cfg.sounds_volume));
        c.monitor.set(taper(self.cfg.monitor_volume));
        c.mic.set(taper(self.cfg.mic_volume));
        c.mic_filter.set(self.cfg.mic_filter);
        c.mic_on.store(self.cfg.mic_on, Relaxed);
        let mut bindings: Vec<(Combo, Target)> =
            self.cfg.sounds.iter().filter_map(|s| Some((s.key?, Target::Sound(s.id)))).collect();
        bindings.extend(self.cfg.stop_key.map(|k| (k, Target::StopAll)));
        self.keys.bind(bindings);
        self.unsaved.get_or_insert_with(Instant::now);
    }

    fn say(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    fn save_now(&mut self) {
        self.unsaved = None;
        if let Err(e) = self.cfg.save() {
            self.say(format!("Couldn't save your settings: {e}"));
        }
    }

    fn import(&mut self, files: Vec<PathBuf>) {
        for source in files {
            let id = self.cfg.next_id;
            self.cfg.next_id += 1;
            self.importing += 1;
            let _ = self.jobs.send(Job::Import { id, source });
        }
    }

    fn pick_files(&mut self, ctx: &egui::Context) {
        if std::mem::replace(&mut self.picking, true) {
            return;
        }
        let (tx, ctx) = (self.events_tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let files = rfd::FileDialog::new()
                .set_title("Add sounds")
                .add_filter("Audio", EXTENSIONS)
                .add_filter("All files", &["*"])
                .pick_files();
            let _ = tx.send(Event::Picked(files.unwrap_or_default()));
            ctx.request_repaint();
        });
    }

    fn assign(&mut self, target: Target, combo: Combo) {
        // One key, one job: take it from whatever used it before.
        let mut taken_from = None;
        for s in &mut self.cfg.sounds {
            if s.key == Some(combo) && target != Target::Sound(s.id) {
                s.key = None;
                taken_from = Some(s.name.clone());
            }
        }
        if self.cfg.stop_key == Some(combo) && target != Target::StopAll {
            self.cfg.stop_key = None;
            taken_from = Some("Stop all".into());
        }
        match target {
            Target::StopAll => self.cfg.stop_key = Some(combo),
            Target::Sound(id) => {
                if let Some(s) = self.cfg.sounds.iter_mut().find(|s| s.id == id) {
                    s.key = Some(combo);
                }
            }
        }
        if let Some(name) = taken_from {
            self.say(format!("{combo} was moved here from \"{name}\"."));
        }
        self.apply();
    }

    fn remove(&mut self, id: u64) {
        self.engine.remove(id);
        if let Some(i) = self.cfg.sounds.iter().position(|s| s.id == id) {
            let s = self.cfg.sounds.remove(i);
            // Only ever delete our own copy inside the sounds folder.
            if let Some(file) = Path::new(&s.file).file_name() {
                let _ = std::fs::remove_file(config::sounds_dir().join(file));
            }
        }
        self.editing = None;
        self.apply();
    }

    /// Closing the window hides it and leaves the sounds, keys and mic running. Quit is in the tray menu.
    fn handle_tray(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.tray_events.try_recv() {
            match event {
                TrayEvent::Open => {
                    self.hide_in = None;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayEvent::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting && self.tray.ready() {
            self.keys.cancel();
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
    }

    fn handle_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Picked(files) => {
                    self.picking = false;
                    self.import(files);
                }
                Event::Imported { id, name, file, clip } => {
                    self.importing -= 1;
                    let s = SoundCfg { id, name, file, ..Default::default() };
                    self.engine.sync(&s);
                    self.engine.set_clip(id, Ok(clip));
                    self.engine.sync(&s);
                    self.cfg.sounds.push(s);
                    self.cfg.sounds.sort_by_key(|s| s.id);
                    self.apply();
                }
                Event::Failed { name, why } => {
                    self.importing -= 1;
                    self.say(format!("\"{name}\" wasn't added. {why}"));
                }
            }
        }
        if let Some((target, combo)) = self.keys.take_result() {
            self.assign(target, combo);
        }
    }
}

fn start_loaders(engine: Arc<Engine>, events: Sender<Event>, ctx: egui::Context) -> Sender<Job> {
    let (tx, rx) = channel::<Job>();
    let rx = Arc::new(Mutex::new(rx));
    for _ in 0..3 {
        let (rx, engine, events, ctx) = (rx.clone(), engine.clone(), events.clone(), ctx.clone());
        std::thread::spawn(move || {
            loop {
                let job = rx.lock().unwrap().recv();
                match job {
                    Err(_) => return,
                    Ok(Job::Load { id, path }) => engine.set_clip(id, Clip::load(&path)),
                    Ok(Job::Import { id, source }) => {
                        let name = source.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                        let event = match bring_in(id, &source) {
                            Ok((file, clip)) => Event::Imported { id, name, file, clip },
                            Err(why) => Event::Failed { name, why },
                        };
                        let _ = events.send(event);
                    }
                }
                ctx.request_repaint();
            }
        });
    }
    tx
}

/// Check that a file plays, then keep a copy so moving the original doesn't break the board.
fn bring_in(id: u64, source: &Path) -> Result<(String, Clip), String> {
    let clip = Clip::load(source)?;
    let ext = source.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let file = format!("{id}.{ext}");
    std::fs::create_dir_all(config::sounds_dir())
        .and_then(|_| std::fs::copy(source, config::sounds_dir().join(&file)))
        .map_err(|e| format!("Couldn't copy it: {e}"))?;
    Ok((file, clip))
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.handle_events();
        self.handle_tray(ctx);
        if let Some(since) = self.unsaved {
            if since.elapsed() > Duration::from_millis(600) {
                self.save_now();
            } else {
                ctx.request_repaint_after(Duration::from_millis(650));
            }
        }
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.save_now();
        self.tray.remove();
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(n) = self.hide_in {
            self.hide_in = n.checked_sub(1);
            if n == 0 {
                // Right after sign-in the taskbar may not be up yet, so there is no icon to click.
                ctx.send_viewport_cmd(match self.tray.ready() {
                    true => egui::ViewportCommand::Visible(false),
                    false => egui::ViewportCommand::Minimized(true),
                });
            }
            ctx.request_repaint();
        }
        let (focused, dropped, hovering) = ctx.input(|i| {
            let files: Vec<PathBuf> = i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect();
            (i.focused, files, !i.raw.hovered_files.is_empty())
        });
        if !dropped.is_empty() {
            self.import(dropped);
        }
        self.keys.typing.store(ctx.text_edit_focused(), Relaxed);

        let snap = self.devices.snapshot();
        // Fall at the same speed whatever the frame rate is.
        let fall = 0.82_f32.powf(ctx.input(|i| i.unstable_dt).min(0.5) / 0.033);
        self.mic_meter = self.engine.controls.mic_peak.take().max(self.mic_meter * fall);
        self.main_meter = self.engine.controls.main_peak.take().max(self.main_meter * fall);

        Panel::top("mixer")
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(CASE).inner_margin(Margin { left: 26, right: 26, top: 18, bottom: 18 }))
            .show(ui, |ui| self.mixer(ui, &snap));
        let editing = self.editing.and_then(|id| self.cfg.sounds.iter().position(|s| s.id == id));
        let shown = ctx.animate_bool_with_time(Id::unique("editor-fade"), editing.is_some(), 0.18);
        if let Some(i) = editing {
            Panel::right("editor")
                .exact_size(276.0)
                .resizable(false)
                .show_separator_line(false)
                .frame(Frame::new().fill(RAIL).inner_margin(Margin::symmetric(20, 20)))
                .show(ui, |ui| {
                    ui.set_opacity(shown);
                    ScrollArea::vertical().show(ui, |ui| self.editor(ui, i));
                });
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(CASE).inner_margin(Margin { left: 26, right: 14, top: 16, bottom: 0 }))
            .show(ui, |ui| self.board(ui, hovering));
        if self.guide {
            self.guide(&ctx, &snap);
        }
        self.show_toast(&ctx);

        // Only draw at full speed while something is moving, and rest while a game has focus.
        let moving = self.mic_meter.max(self.main_meter) > 0.002
            || self.toast.is_some()
            || !self.engine.playing().is_empty();
        let pause = match (focused, moving) {
            (false, _) => 250,
            (true, false) => 100,
            (true, true) => 33,
        };
        ctx.request_repaint_after(Duration::from_millis(pause));
    }
}

fn note(ui: &mut Ui, text: &str, color: Color32) {
    // Columns stretch their contents, which would space the words out.
    ui.with_layout(Layout::top_down(Align::Min), |ui| {
        ui.label(RichText::new(text).font(sans(12.5)).color(color));
    });
}

const METER_HEIGHT: f32 = 6.0;

/// A row of dots that light up with the level. The last few turn red near clipping.
fn meter(ui: &mut Ui, level: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), METER_HEIGHT), Sense::hover());
    let db = 20.0 * level.max(1e-5).log10();
    let fill = ((db + 54.0) / 54.0).clamp(0.0, 1.0);
    let step = 7.0;
    let count = (rect.width() / step) as usize;
    for i in 0..count {
        let lit = (fill * count as f32 - i as f32).clamp(0.0, 1.0);
        let on = if i as f32 >= count as f32 * 0.94 { RED } else { TEXT };
        let at = pos2(rect.min.x + 1.5 + i as f32 * step, rect.center().y);
        ui.painter().circle_filled(at, 1.5, LINE.lerp_to_gamma(on, lit));
    }
}

fn volume(ui: &mut Ui, label: &str, value: &mut f32) -> bool {
    slider(ui, label, value, 1.5, 1.0, "Double-click for 100%")
}

fn slider(ui: &mut Ui, label: &str, value: &mut f32, max: f32, usual: f32, hint: &str) -> bool {
    ui.horizontal(|ui| {
        // Same width for every label, so sliders below each other line up.
        ui.allocate_ui_with_layout(vec2(46.0, 18.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_width(46.0);
            ui.label(RichText::new(label).font(sans(13.0)).color(MUTED));
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let percent = if *value < 0.005 { "Off".to_string() } else { format!("{:.0}%", *value * 100.0) };
            ui.add_sized(
                [40.0, 18.0],
                egui::Label::new(RichText::new(percent).font(mono(11.5)).color(MUTED)),
            );
            ui.spacing_mut().slider_width = (ui.available_width() - 6.0).max(60.0);
            ui.spacing_mut().interact_size.y = 16.0;
            ui.visuals_mut().selection.bg_fill = MUTED;
            ui.visuals_mut().widgets.inactive.bg_fill = LINE;
            let r = ui.add(Slider::new(value, 0.0..=max).show_value(false)).on_hover_text(hint);
            let reset = r.double_clicked();
            if reset {
                *value = usual;
            }
            r.changed() || reset
        })
        .inner
    })
    .inner
}

/// A device picker. Returns true when the choice changed.
fn device_picker(ui: &mut Ui, id: &str, choice: &mut Choice, list: &[Dev], status: &Status, auto: &str) -> bool {
    let before = choice.clone();
    let selected = match (&*choice, status) {
        (Choice::Off, _) => "Off".to_string(),
        (Choice::Device { name, .. }, _) => name.clone(),
        (Choice::Auto, Status::Live(name)) => name.clone(),
        (Choice::Auto, _) => auto.to_string(),
    };
    let full_name = selected.clone();
    ComboBox::from_id_salt(id)
        .width(ui.available_width())
        .selected_text(RichText::new(selected).font(medium(13.5)))
        .truncate()
        .show_ui(ui, |ui| {
            let mut row = |ui: &mut Ui, value: Choice, label: &str| {
                let on = *choice == value;
                let text = RichText::new(label).color(if on { TEXT } else { MUTED });
                if ui.selectable_label(on, text).clicked() {
                    *choice = value;
                }
            };
            row(ui, Choice::Auto, auto);
            for d in list {
                row(ui, Choice::Device { id: d.id.clone(), name: d.name.clone() }, &d.name);
            }
            row(ui, Choice::Off, "Off");
        })
        .response
        .on_hover_text(full_name);
    *choice != before
}

fn trouble(ui: &mut Ui, status: &Status) {
    match status {
        Status::Missing(_) => note(ui, "Not connected. It will resume when you plug it in.", WARN),
        Status::Failed(why) => note(ui, &format!("Can't open this device. {why}"), WARN),
        Status::Same => note(ui, "This is already where Discord's audio goes. Pick your headphones.", WARN),
        Status::Loop => note(ui, "This is the cable itself, not a mic. Pick your real microphone.", WARN),
        Status::Off | Status::Live(_) | Status::NoCable => {}
    }
}

/// A small spaced-out label, like the print on a device.
fn heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text.to_uppercase()).font(mono(11.0)).extra_letter_spacing(0.8).color(MUTED));
}

impl App {
    /// Microphone, Discord and headphones, side by side along the top.
    fn mixer(&mut self, ui: &mut Ui, snap: &Snapshot) {
        let mut changed = false;
        let mut reroute = false;

        ui.horizontal(|ui| {
            ui.label(RichText::new("Soundboard").font(dot(30.0)).color(TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Set up Discord").clicked() {
                    self.guide = true;
                }
            });
        });
        ui.add_space(12.0);

        let gap = 40.0;
        let top = ui.cursor().min.y;
        let left = ui.max_rect().min.x;
        let width = ui.available_width();
        ui.spacing_mut().item_spacing.x = gap;
        ui.columns_const(|columns: &mut [Ui; 3]| {
            for ui in columns.iter_mut() {
                ui.spacing_mut().item_spacing.x = 8.0;
            }
            let [mic, main, monitor] = columns;
            let r = &mut self.cfg.routing;
            let title = |ui: &mut Ui, text: &str, extra: &mut dyn FnMut(&mut Ui)| {
                ui.horizontal(|ui| {
                    ui.set_min_height(26.0);
                    heading(ui, text);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| extra(ui));
                });
            };

            let ui = mic;
            title(ui, "Microphone", &mut |ui| {
                let (label, color) = if self.cfg.mic_on { ("On", TEXT) } else { ("Muted", WARN) };
                ui.spacing_mut().interact_size.y = 24.0;
                ui.spacing_mut().button_padding = vec2(10.0, 3.0);
                let button = Button::new(RichText::new(label).font(medium(12.5)).color(color));
                if ui.add(button).on_hover_text("Mute or unmute your mic in Discord").clicked() {
                    self.cfg.mic_on = !self.cfg.mic_on;
                    changed = true;
                }
            });
            reroute |= device_picker(ui, "mic", &mut r.mic, &snap.inputs, &snap.mic, "Windows default mic");
            meter(ui, self.mic_meter);
            changed |= volume(ui, "Volume", &mut self.cfg.mic_volume);
            let hint = "Keeps typing and background noise out of your mic. Your sounds are not affected.\n\
                        Turn it up if noise gets through, down if words get cut off. Double-click for 60%.";
            changed |= slider(ui, "Filter", &mut self.cfg.mic_filter, 1.0, 0.6, hint);
            trouble(ui, &snap.mic);

            let ui = main;
            title(ui, "Sent to Discord", &mut |_| {});
            if device_picker(ui, "main", &mut r.main, &snap.outputs, &snap.main, "Virtual cable (automatic)") {
                reroute = true;
                // Your own voice on real speakers would echo or howl.
                self.cfg.mic_on = match &r.main {
                    Choice::Device { name, .. } => is_cable(name),
                    _ => true,
                };
            }
            meter(ui, self.main_meter);
            changed |= volume(ui, "Sounds", &mut self.cfg.sounds_volume);
            trouble(ui, &snap.main);
            match &snap.main {
                Status::NoCable => {
                    note(ui, "Discord needs a virtual cable to hear your sounds. VB-CABLE is free.", WARN);
                    if ui.button("Get VB-CABLE").clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(CABLE_URL));
                    }
                }
                Status::Live(name) if !is_cable(name) => {
                    note(ui, "This is a real device, so Discord can't hear it. Pick a virtual cable.", WARN);
                }
                _ => {}
            }

            let ui = monitor;
            title(ui, "What you hear", &mut |_| {});
            reroute |=
                device_picker(ui, "monitor", &mut r.monitor, &snap.outputs, &snap.monitor, "Windows default output");
            // No meter here; keep the sliders on one line.
            ui.allocate_exact_size(vec2(1.0, METER_HEIGHT), Sense::hover());
            changed |= volume(ui, "Sounds", &mut self.cfg.monitor_volume);
            trouble(ui, &snap.monitor);
        });

        // Hairlines between the columns and under the whole strip.
        let bottom = ui.min_rect().max.y;
        let column = (width - 2.0 * gap) / 3.0;
        for i in 1..3 {
            let x = left + i as f32 * column + (i as f32 - 0.5) * gap;
            ui.painter().vline(x, top + 4.0..=bottom, Stroke::new(1.0, LINE));
        }
        let edge = ui.clip_rect().x_range();
        ui.painter().hline(edge, bottom + 17.0, Stroke::new(1.0, LINE));

        if reroute {
            self.devices.route(self.cfg.routing.clone());
        }
        if reroute || changed {
            self.apply();
        }
    }

    /// A button that shows a binding and records a new one when clicked.
    fn key_button(&mut self, ui: &mut Ui, target: Target, key: Option<Combo>, width: f32) {
        let recording = self.keys.recording() == Some(target);
        let text = match key {
            _ if recording => "Press a key...".to_string(),
            Some(k) if target == Target::StopAll => format!("Stop key: {k}"),
            Some(k) => k.to_string(),
            None if target == Target::StopAll => "Set stop key".to_string(),
            None => "Set key".to_string(),
        };
        let (color, fill) = if recording { (Color32::WHITE, RED) } else { (TEXT, WELL) };
        let button = Button::new(RichText::new(text).font(medium(14.0)).color(color)).fill(fill).truncate();
        if ui.add_sized([width, 32.0], button).clicked() {
            self.toggle_record(target);
        }
    }

    fn toggle_record(&mut self, target: Target) {
        if self.keys.recording() == Some(target) {
            self.keys.cancel();
        } else {
            self.keys.record(target);
        }
    }

    fn board(&mut self, ui: &mut Ui, hovering: bool) {
        let ctx = ui.ctx().clone();
        theme::paint_grid(ui, &self.grid);
        ui.horizontal(|ui| {
            let n = self.cfg.sounds.len();
            let title = match n {
                0 => "No sounds yet".to_string(),
                1 => "1 sound".to_string(),
                _ => format!("{n} sounds"),
            };
            ui.label(RichText::new(title).font(dot(22.0)).color(TEXT));
            if self.importing > 0 {
                ui.spinner();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(12.0);
                let add = Button::new(RichText::new("Add sounds").font(bold(14.0)).color(INK)).fill(TEXT);
                if ui.add(add).clicked() {
                    self.pick_files(&ctx);
                }
                self.key_button(ui, Target::StopAll, self.cfg.stop_key, 150.0);
                if ui.button("Stop all").clicked() {
                    self.engine.stop_all();
                }
            });
        });
        ui.add_space(14.0);

        if self.cfg.sounds.is_empty() {
            self.empty(ui, hovering);
            return;
        }
        let playing = self.engine.playing();
        ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            let gap = 12.0;
            let columns = (((ui.available_width() - 12.0 + gap) / (TILE.x + gap)) as usize).max(1);
            let rows = self.cfg.sounds.len().div_ceil(columns);
            for row in 0..rows {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for i in row * columns..((row + 1) * columns).min(self.cfg.sounds.len()) {
                        let progress = playing.get(&self.cfg.sounds[i].id).copied();
                        self.tile(ui, i, progress);
                    }
                });
                ui.add_space(gap - 8.0);
            }
            ui.add_space(20.0);
        });
        if hovering {
            let rect = ui.max_rect().shrink(4.0);
            let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("drop")));
            p.rect(rect, 14, CASE.gamma_multiply(0.92), Stroke::new(1.0, TEXT), egui::StrokeKind::Inside);
            p.text(rect.center(), Align2::CENTER_CENTER, "Drop to add", dot(32.0), TEXT);
        }
    }

    fn empty(&mut self, ui: &mut Ui, hovering: bool) {
        let ctx = ui.ctx().clone();
        let area = ui.available_rect_before_wrap();
        let area = Rect::from_min_max(area.min, area.max - vec2(12.0, 26.0));
        let over = ui.ctx().animate_bool_with_time(Id::unique("empty"), hovering, 0.15);
        let line = Stroke::new(1.0, LINE.lerp_to_gamma(TEXT, over));
        ui.painter().rect_stroke(area, 14, line, egui::StrokeKind::Inside);
        let inner = Rect::from_center_size(area.center(), vec2(area.width().min(420.0), 130.0));
        ui.scope_builder(UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Center)), |ui| {
            ui.label(RichText::new("Drop your sounds here").font(dot(28.0)).color(TEXT));
            ui.label(
                RichText::new("MP3, WAV, OGG, FLAC or M4A. Then give each one a key.").font(sans(14.0)).color(MUTED),
            );
            ui.add_space(8.0);
            if ui.button("Choose files").clicked() {
                self.pick_files(&ctx);
            }
        });
    }

    fn tile(&mut self, ui: &mut Ui, i: usize, progress: Option<f32>) {
        let s = self.cfg.sounds[i].clone();
        let target = Target::Sound(s.id);
        let recording = self.keys.recording() == Some(target);
        let state = self.engine.state(s.id);

        let (rect, tile) = ui.allocate_exact_size(TILE, Sense::click());
        let id = Id::unique(("tile", s.id));
        let active = progress.is_some();
        let pressed = tile.is_pointer_button_down_on();
        let ease = |name: &str, on: bool, time: f32| ui.ctx().animate_bool_with_time(id.with(name), on, time);
        let press = ease("press", pressed, 0.08);
        let hover = ease("hover", tile.hovered(), 0.14);
        let live = ease("live", active || recording, 0.2);
        let chosen = ease("chosen", self.editing == Some(s.id), 0.14);
        let face = card(ui, rect, hover, press, live.max(chosen));
        let inside = face.shrink2(vec2(14.0, 12.0));

        // The key itself, set large in dots. Long combos fall back to a small plain face.
        let legend = match s.key {
            _ if recording => "Press a key".to_string(),
            Some(k) => k.to_string(),
            None => "Set key".to_string(),
        };
        let room = inside.width() - 16.0;
        let small = s.key.is_none() || recording;
        let galley = [dot(28.0), dot(23.0), dot(19.0), mono(13.0), mono(11.0)]
            .into_iter()
            .skip(if small { 3 } else { 0 })
            .map(|font| ui.painter().layout_no_wrap(legend.clone(), font, TEXT))
            .find(|g| g.size().x <= room)
            .unwrap_or_else(|| ui.painter().layout(legend.clone(), mono(10.0), TEXT, room));
        let legend_rect = Rect::from_min_size(inside.min, vec2(galley.size().x, 30.0));
        let legend_hit = ui
            .interact(legend_rect.expand2(vec2(6.0, 2.0)), id.with("key"), Sense::click())
            .on_hover_text(if recording { "Esc to cancel" } else { "Change this sound's key" });
        let color = if small && !recording && !legend_hit.hovered() { MUTED } else { TEXT };
        let text_at = pos2(legend_rect.min.x, legend_rect.center().y - galley.size().y / 2.0);
        if legend_hit.hovered() {
            let y = text_at.y + galley.size().y;
            ui.painter().hline(legend_rect.x_range(), y, Stroke::new(1.0, MUTED));
        }
        ui.painter().galley_with_override_text_color(text_at, galley, color);

        // One red dot, breathing slowly while the sound plays.
        if live > 0.0 {
            let breath = 0.75 + 0.25 * (ui.input(|i| i.time) * 3.5).sin() as f32;
            let at = pos2(inside.max.x - 3.0, legend_rect.center().y);
            ui.painter().circle_filled(at, 3.0, RED.gamma_multiply(live * breath));
        }

        let mut job = egui::text::LayoutJob::simple(s.name.clone(), medium(13.5), TEXT, inside.width());
        job.wrap.max_rows = 2;
        let name = ui.painter().layout_job(job);
        ui.painter().galley(pos2(inside.min.x, inside.min.y + 36.0), name, TEXT);

        let base = inside.max.y;
        let (info, color) = match &state {
            PadState::Loading => ("Loading".to_string(), MUTED),
            PadState::Failed(_) => ("Can't play".to_string(), WARN),
            PadState::Ready(t) if *t < 10.0 => (format!("{t:.1} s"), MUTED),
            PadState::Ready(t) => (format!("{}:{:02}", *t as u32 / 60, *t as u32 % 60), MUTED),
        };
        ui.painter().text(pos2(inside.min.x, base), Align2::LEFT_BOTTOM, info, mono(11.0), color);
        let edit_rect = Rect::from_min_max(pos2(inside.max.x - 30.0, base - 16.0), inside.max);
        let edit = ui.interact(edit_rect.expand(6.0), id.with("edit"), Sense::click());
        let color = if edit.hovered() { TEXT } else { MUTED };
        ui.painter().text(edit_rect.right_bottom(), Align2::RIGHT_BOTTOM, "Edit", sans(12.0), color);

        if let Some(p) = progress {
            let track = Rect::from_min_max(pos2(inside.min.x, base + 4.0), pos2(inside.max.x, base + 6.0));
            ui.painter().rect_filled(track, 1, LINE);
            let done = Rect::from_min_size(track.min, vec2(track.width() * p.clamp(0.0, 1.0), 2.0));
            ui.painter().rect_filled(done, 1, TEXT);
        }

        if legend_hit.clicked() {
            self.toggle_record(target);
        } else if edit.clicked() || tile.secondary_clicked() {
            self.editing = if self.editing == Some(s.id) { None } else { Some(s.id) };
            self.confirm_remove = false;
        } else if tile.clicked() {
            self.engine.trigger(s.id);
        }
        if let PadState::Failed(why) = state {
            tile.on_hover_text(why);
        }
    }

    fn editor(&mut self, ui: &mut Ui, i: usize) {
        let mut s = self.cfg.sounds[i].clone();
        let id = s.id;
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Edit sound").font(dot(22.0)).color(TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Done").clicked() {
                    self.editing = None;
                }
            });
        });
        ui.add_space(12.0);

        heading(ui, "Name");
        let field = TextEdit::singleline(&mut s.name)
            .font(sans(14.0))
            .margin(Margin::symmetric(10, 8))
            .desired_width(f32::INFINITY);
        changed |= ui.add(field).changed();
        ui.add_space(12.0);

        heading(ui, "Key");
        ui.horizontal(|ui| {
            let width = if s.key.is_some() { 160.0 } else { 236.0 };
            self.key_button(ui, Target::Sound(id), s.key, width);
            if s.key.is_some() && ui.button("Clear").clicked() {
                s.key = None;
                changed = true;
            }
        });
        if self.keys.recording() == Some(Target::Sound(id)) {
            note(ui, "Any key, a combo like Ctrl + 1, or a side mouse button. Esc cancels.", MUTED);
        }
        ui.add_space(12.0);

        heading(ui, "Sound");
        changed |= volume(ui, "Volume", &mut s.volume);
        ui.spacing_mut().interact_size.y = 24.0;
        let boxes = ui.visuals().widgets.inactive;
        ui.visuals_mut().widgets.inactive.bg_fill = WELL;
        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0, MUTED);
        changed |= ui.checkbox(&mut s.even, "Match loudness to other sounds").changed();
        changed |= ui.checkbox(&mut s.looped, "Loop until stopped").changed();
        ui.add_space(12.0);

        heading(ui, "Pressing it again");
        for (mode, label) in [
            (Mode::Restart, "Starts it over"),
            (Mode::Toggle, "Stops it"),
            (Mode::Overlap, "Layers another on top"),
        ] {
            changed |= ui.radio_value(&mut s.mode, mode, label).changed();
        }
        ui.visuals_mut().widgets.inactive = boxes;
        ui.add_space(20.0);

        let label = if self.confirm_remove { "Click again to remove" } else { "Remove sound" };
        let button = Button::new(RichText::new(label).font(medium(14.0)).color(WARN));
        if ui.add_sized([ui.available_width(), 34.0], button).clicked() {
            if self.confirm_remove {
                self.remove(id);
                return;
            }
            self.confirm_remove = true;
        }
        if self.confirm_remove {
            note(ui, "Your original file stays where it is.", MUTED);
        }
        if changed {
            self.engine.sync(&s);
            self.cfg.sounds[i] = s;
            self.apply();
        }
    }

    fn guide(&mut self, ctx: &egui::Context, snap: &Snapshot) {
        let has_cable = snap.outputs.iter().any(|d| is_cable(&d.name));
        // What Discord should listen to: the other end of the cable in use.
        let far_end = match &snap.main {
            Status::Live(name) => snap.inputs.iter().find(|i| is_cable(&i.name) && hardware(&i.name) == hardware(name)),
            _ => None,
        }
        .map_or("CABLE Output (VB-Audio Virtual Cable)", |i| i.name.as_str());
        let modal = egui::Modal::new(Id::unique("guide"))
            .backdrop_color(Color32::from_black_alpha(190))
            .frame(Frame::new().fill(RAIL).corner_radius(14).inner_margin(28).stroke(Stroke::new(1.0, LINE)));
        let answer = modal.show(ctx, |ui| {
            ui.set_width(500.0);
            ui.label(RichText::new("Set up Discord").font(dot(28.0)).color(TEXT));
            ui.label(RichText::new("Discord squashes and filters anything that isn't speech. These settings turn that off.").color(MUTED));
            ui.add_space(10.0);
            let step = |ui: &mut Ui, n: &str, title: &str, body: &str| {
                ui.horizontal_top(|ui| {
                    ui.add_sized([26.0, 30.0], egui::Label::new(RichText::new(n).font(dot(24.0)).color(TEXT)));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.label(RichText::new(title).font(bold(15.0)).color(TEXT));
                        ui.label(RichText::new(body).color(MUTED));
                    });
                });
                ui.add_space(8.0);
            };
            if has_cable {
                step(ui, "1", "Virtual cable is installed", "Nothing to do here.");
            } else {
                step(
                    ui,
                    "1",
                    "Install VB-CABLE",
                    "Unzip the download, run VBCABLE_Setup_x64 as administrator, then restart your PC. This app finds it by itself.",
                );
                ui.horizontal(|ui| {
                    ui.add_space(34.0);
                    if ui.button("Open the download page").clicked() {
                        ctx.open_url(egui::OpenUrl::new_tab(CABLE_URL));
                    }
                });
                ui.add_space(8.0);
            }
            step(
                ui,
                "2",
                "Choose the cable as your mic",
                &format!("In Discord, open User Settings > Voice & Video and set Input Device to {far_end}. Keep Output Device on your headphones."),
            );
            step(
                ui,
                "3",
                "Turn off voice processing",
                "Set Input Profile to Studio. If you don't have it, pick Custom, set Noise Suppression to None, and switch off Echo Cancellation and Automatic Gain Control.",
            );
            step(
                ui,
                "4",
                "Stop it cutting out quiet sounds",
                "Under Input Sensitivity, switch off the automatic setting and drag the slider all the way left.",
            );
            ui.add_space(6.0);
            ui.button("Done").clicked()
        });
        if answer.inner || answer.should_close() {
            self.guide = false;
        }
    }

    fn show_toast(&mut self, ctx: &egui::Context) {
        let Some((text, since)) = &self.toast else { return };
        if since.elapsed() > Duration::from_secs(6) {
            self.toast = None;
            return;
        }
        let age = since.elapsed().as_secs_f32();
        let fade = (age / 0.2).min((6.0 - age) / 0.4).clamp(0.0, 1.0);
        egui::Area::new(Id::unique("toast"))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -24.0))
            .show(ctx, |ui| {
                ui.set_opacity(fade);
                let frame = Frame::new().fill(WELL).stroke(Stroke::new(1.0, EDGE)).corner_radius(10);
                frame.inner_margin(Margin::symmetric(18, 12)).show(ui, |ui| {
                    ui.set_max_width(460.0);
                    ui.label(RichText::new(text).font(medium(14.0)).color(TEXT));
                });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs SOUNDBOARD_DIR (scratch settings) and SOUNDBOARD_SAMPLES. Run with --ignored.
    #[test]
    #[ignore]
    fn imports_good_files_and_reports_bad_ones() {
        let (Some(_), Some(samples)) =
            (std::env::var_os("SOUNDBOARD_DIR"), std::env::var_os("SOUNDBOARD_SAMPLES"))
        else {
            return;
        };
        let (tx, rx) = channel();
        let jobs = start_loaders(Arc::new(Engine::default()), tx, egui::Context::default());
        let wait = || rx.recv_timeout(Duration::from_secs(20)).unwrap();

        jobs.send(Job::Import { id: 901, source: PathBuf::from(samples).join("encoded.mp3") }).unwrap();
        let Event::Imported { id, name, file, clip } = wait() else { panic!("import failed") };
        assert_eq!((id, name.as_str(), file.as_str()), (901, "encoded", "901.mp3"));
        assert!(clip.seconds() > 5.0);
        assert!(Clip::load(&config::sounds_dir().join(&file)).is_ok());

        let junk = config::dir().join("junk.mp3");
        std::fs::write(&junk, "nope").unwrap();
        jobs.send(Job::Import { id: 902, source: junk }).unwrap();
        assert!(matches!(wait(), Event::Failed { .. }));
        assert!(!config::sounds_dir().join("902.mp3").exists());
    }
}
