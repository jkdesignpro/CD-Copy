//! CD Copy: put a disc in, name it, and it is copied, checked and ejected.

mod disc;
mod engine;

use disc::Disc;
use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Frame, Key, Layout, Margin, RichText, Sense,
    Stroke, StrokeKind, Theme, Ui, vec2,
};
use engine::{Checked, Job, Outcome, Progress, Status, count, human};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("CD Copy")
            .with_inner_size([680.0, 640.0])
            .with_min_inner_size([560.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native("CD Copy", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

#[derive(Default)]
struct Watch {
    discs: Vec<Disc>,
    unreadable_since: Option<Instant>,
}

struct Working {
    disc: Disc,
    name: String,
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    done: Receiver<Outcome>,
    started: Instant,
    _awake: disc::Awake,
}

struct Finished {
    disc: Disc,
    name: String,
    outcome: Outcome,
    note: Option<String>,
}

enum Screen {
    Waiting,
    Naming { disc: Disc, name: String, error: Option<String>, focus: bool },
    Working(Working),
    Finished(Finished),
}

struct Past {
    name: String,
    status: Status,
    detail: String,
}

struct App {
    dest: Option<PathBuf>,
    dest_ok: bool,
    dest_checked: Instant,
    auto_eject: bool,
    watch: Arc<Mutex<Watch>>,
    busy: Arc<AtomicBool>,
    /// Discs already dealt with, until they leave the drive.
    handled: HashSet<String>,
    eject_failed: Arc<AtomicBool>,
    screen: Screen,
    past: Vec<Past>,
    asking_to_quit: bool,
}

// ---------- colours ----------

struct Look {
    accent: Color32,
    good: Color32,
    bad: Color32,
    warn: Color32,
    card: Color32,
    line: Color32,
    faint: Color32,
}
fn look(ui: &Ui) -> Look {
    if ui.visuals().dark_mode {
        Look {
            accent: Color32::from_rgb(92, 170, 226),
            good: Color32::from_rgb(98, 196, 138),
            bad: Color32::from_rgb(244, 122, 104),
            warn: Color32::from_rgb(232, 178, 84),
            card: Color32::from_rgb(38, 42, 48),
            line: Color32::from_rgb(62, 68, 77),
            faint: Color32::from_rgb(160, 168, 178),
        }
    } else {
        Look {
            accent: Color32::from_rgb(20, 104, 168),
            good: Color32::from_rgb(24, 122, 70),
            bad: Color32::from_rgb(190, 50, 34),
            warn: Color32::from_rgb(150, 96, 0),
            card: Color32::WHITE,
            line: Color32::from_rgb(214, 219, 226),
            faint: Color32::from_rgb(92, 101, 112),
        }
    }
}

fn set_style(ctx: &egui::Context) {
    ctx.all_styles_mut(|s| {
        for (kind, font) in s.text_styles.iter_mut() {
            font.size = match kind {
                egui::TextStyle::Heading => 24.0,
                egui::TextStyle::Small => 13.0,
                _ => 15.0,
            };
        }
        s.spacing.item_spacing = vec2(10.0, 8.0);
        s.spacing.button_padding = vec2(14.0, 7.0);
        s.spacing.interact_size.y = 32.0;
        let v = &mut s.visuals.widgets;
        for w in [&mut v.inactive, &mut v.hovered, &mut v.active, &mut v.noninteractive] {
            w.corner_radius = CornerRadius::same(7);
        }
    });
    ctx.style_mut_of(Theme::Light, |s| {
        s.visuals.panel_fill = Color32::from_rgb(240, 243, 246);
        s.visuals.text_edit_bg_color = Some(Color32::from_rgb(232, 236, 241));
        s.visuals.override_text_color = Some(Color32::from_rgb(28, 34, 42));
    });
    ctx.style_mut_of(Theme::Dark, |s| {
        s.visuals.panel_fill = Color32::from_rgb(26, 29, 34);
        s.visuals.override_text_color = Some(Color32::from_rgb(232, 235, 239));
    });
}

// ---------- settings ----------

fn settings_file() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/CD Copy/destination.txt"))
}
fn load_dest() -> Option<PathBuf> {
    let t = std::fs::read_to_string(settings_file()?).ok()?;
    let t = t.trim_end_matches('\n');
    (!t.is_empty()).then(|| PathBuf::from(t))
}
fn save_dest(p: &std::path::Path) {
    if let Some(f) = settings_file() {
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        let _ = std::fs::write(f, p.to_string_lossy().as_bytes());
    }
}

// ---------- behaviour ----------

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> App {
        set_style(&cc.egui_ctx);
        let watch = Arc::new(Mutex::new(Watch::default()));
        let busy = Arc::new(AtomicBool::new(false));
        {
            let (watch, busy, ctx) = (watch.clone(), busy.clone(), cc.egui_ctx.clone());
            std::thread::spawn(move || {
                loop {
                    let seen = disc::look(!busy.load(Ordering::Relaxed));
                    {
                        let mut w = watch.lock().unwrap();
                        w.discs = seen.discs;
                        w.unreadable_since = match (seen.unreadable, w.unreadable_since) {
                            (true, None) => Some(Instant::now()),
                            (true, since) => since,
                            _ => None,
                        };
                    }
                    ctx.request_repaint();
                    std::thread::sleep(Duration::from_secs(2));
                }
            });
        }
        let dest = load_dest();
        App {
            dest_ok: dest.as_ref().is_some_and(|d| d.is_dir()),
            dest,
            dest_checked: Instant::now(),
            auto_eject: true,
            watch,
            busy,
            handled: HashSet::new(),
            eject_failed: Arc::new(AtomicBool::new(false)),
            screen: Screen::Waiting,
            past: vec![],
            asking_to_quit: false,
        }
    }

    fn choose_dest(&mut self) {
        if let Some(d) = rfd::FileDialog::new()
            .set_title("Choose where your CD folders should go")
            .pick_folder()
        {
            save_dest(&d);
            self.dest_ok = d.is_dir();
            self.dest = Some(d);
        }
    }

    fn offer(&mut self, disc: Disc) {
        self.eject_failed.store(false, Ordering::Relaxed);
        self.screen = Screen::Naming { disc, name: String::new(), error: None, focus: true };
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        disc: Disc,
        name: String,
        checked: BTreeMap<PathBuf, Checked>,
        retry: bool,
    ) {
        let Some(dest) = self.dest.clone() else { return };
        self.handled.insert(disc.key());
        self.busy.store(true, Ordering::Relaxed);
        let progress = Arc::new(Mutex::new(Progress::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, done) = channel();
        let job = Job {
            src: disc.mount.clone(),
            dest,
            name: name.clone(),
            label: disc.label.clone(),
            checked,
            retry,
        };
        let (p, c, ctx) = (progress.clone(), cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let outcome =
                engine::run(&job, &engine::real_opener, &c, &mut |now| *p.lock().unwrap() = now.clone());
            let _ = tx.send(outcome);
            ctx.request_repaint();
        });
        self.screen = Screen::Working(Working {
            disc,
            name,
            progress,
            cancel,
            done,
            started: Instant::now(),
            _awake: disc::Awake::new(),
        });
    }

    fn eject(&self, disc: &Disc) {
        if disc.by_hand {
            return;
        }
        let (disc, failed) = (disc.clone(), self.eject_failed.clone());
        std::thread::spawn(move || failed.store(!disc::eject(&disc), Ordering::Relaxed));
    }

    fn finish(&mut self, disc: Disc, name: String, outcome: Outcome) {
        self.busy.store(false, Ordering::Relaxed);
        let detail = match outcome.status {
            Status::Passed => {
                format!("{}, {}", count(outcome.files_total, "file"), human(outcome.bytes))
            }
            Status::Failed => count(outcome.issues.len(), "problem"),
            Status::Stopped => "not finished".into(),
        };
        self.past.retain(|p| p.name != name);
        if outcome.started {
            self.past.insert(0, Past { name: name.clone(), status: outcome.status, detail });
        }

        let discs = self.watch.lock().unwrap().discs.clone();
        let more = discs.iter().any(|d| !d.music && !self.handled.contains(&d.key()));
        let music = discs.iter().any(|d| d.music);
        let mut note = None;
        if music && !disc.by_hand {
            note = Some(
                "This disc also has music tracks, which weren't copied. Use XLD for those.".into(),
            );
        }
        let title = match outcome.status {
            Status::Passed => format!("{name}: copied and checked"),
            Status::Failed => format!("{name}: some files have problems"),
            Status::Stopped => format!("{name}: not finished"),
        };
        let text = if outcome.status == Status::Passed && self.auto_eject && !more && !music {
            self.eject(&disc);
            "Put the next CD in.".to_string()
        } else {
            outcome.message.clone()
        };
        std::thread::spawn(move || disc::announce(&title, &text));
        self.screen = Screen::Finished(Finished { disc, name, outcome, note });
    }
}

impl eframe::App for App {
    /// Runs even when the window is hidden, so a batch keeps moving.
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if self.dest_checked.elapsed() > Duration::from_secs(1) {
            self.dest_checked = Instant::now();
            self.dest_ok = self.dest.as_ref().is_some_and(|d| d.is_dir());
        }
        if ctx.input(|i| i.viewport().close_requested()) && matches!(self.screen, Screen::Working(_))
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.asking_to_quit = true;
        }

        if let Screen::Working(w) = &self.screen {
            ctx.request_repaint_after(Duration::from_millis(150));
            if let Ok(outcome) = w.done.try_recv() {
                self.asking_to_quit = false;
                let Screen::Working(w) = std::mem::replace(&mut self.screen, Screen::Waiting)
                else {
                    unreachable!()
                };
                self.finish(w.disc, w.name, outcome);
            }
            return;
        }

        let discs = self.watch.lock().unwrap().discs.clone();
        self.handled.retain(|k| discs.iter().any(|d| d.key() == *k));
        if let Screen::Naming { disc, .. } = &self.screen {
            let here = if disc.by_hand { disc.mount.is_dir() } else { discs.contains(disc) };
            if !here {
                self.screen = Screen::Waiting;
            }
        }
        // A finished, successful copy makes way for the next disc by itself.
        // Anything with a problem stays on screen until it is dealt with.
        let free = match &self.screen {
            Screen::Waiting => true,
            Screen::Finished(f) => f.outcome.status == Status::Passed,
            _ => false,
        };
        if free
            && self.dest_ok
            && let Some(d) = discs.iter().find(|d| !d.music && !self.handled.contains(&d.key()))
        {
            let d = d.clone();
            self.offer(d);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        egui::CentralPanel::default()
            .frame(Frame::central_panel(ui.style()).inner_margin(Margin::same(20)))
            .show(ui, |ui| {
                self.show_dest(ui);
                ui.add_space(8.0);
                self.show_card(ui);
                ui.add_space(12.0);
                self.show_past(ui);
            });
    }
}

// ---------- window ----------

enum Do {
    Nothing,
    PickByHand,
    Start { disc: Disc, name: String, checked: BTreeMap<PathBuf, Checked>, retry: bool },
    Skip(Disc),
    MoveOn,
    Eject(Disc),
    ChooseDest,
}

fn strong_button(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let c = look(ui);
    let ink = if ui.visuals().dark_mode { Color32::from_rgb(14, 22, 30) } else { Color32::WHITE };
    let b = egui::Button::new(RichText::new(text).color(ink).strong()).fill(c.accent);
    ui.add_enabled(enabled, b).clicked()
}

fn heading(ui: &mut Ui, text: &str, colour: Option<Color32>) {
    let mut t = RichText::new(text).heading();
    if let Some(c) = colour {
        t = t.color(c);
    }
    ui.add(egui::Label::new(t).wrap());
}
fn body(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(text).wrap());
}
fn faint(ui: &mut Ui, text: &str) {
    let c = look(ui).faint;
    ui.add(egui::Label::new(RichText::new(text).color(c)).wrap());
}

/// The disc doubles as the progress dial: it fills clockwise.
fn draw_disc(ui: &mut Ui, fill: f32, colour: Color32) {
    let c = look(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(128.0, 128.0), Sense::hover());
    let (p, mid) = (ui.painter(), rect.center());
    let ring = |part: f32, colour: Color32| {
        let steps = (part * 160.0).ceil().max(1.0) as usize;
        let points = (0..=steps)
            .map(|i| {
                let a = std::f32::consts::TAU * (part * i as f32 / steps as f32 - 0.25);
                mid + 45.0 * vec2(a.cos(), a.sin())
            })
            .collect();
        p.add(egui::Shape::line(points, Stroke::new(28.0, colour)));
    };
    ring(1.0, c.line);
    if fill > 0.0 {
        ring(fill.min(1.0), colour);
    }
    p.circle_stroke(mid, 20.0, Stroke::new(1.5, c.faint));
}

fn left(elapsed: Duration, fraction: f64) -> Option<String> {
    if fraction < 0.02 || elapsed.as_secs() < 8 {
        return None;
    }
    let s = elapsed.as_secs_f64() * (1.0 - fraction) / fraction;
    Some(if s < 60.0 {
        "less than a minute left".into()
    } else {
        format!("about {} left", count((s / 60.0).round() as usize, "minute"))
    })
}

impl App {
    fn show_dest(&mut self, ui: &mut Ui) {
        let c = look(ui);
        let working = matches!(self.screen, Screen::Working(_));
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.dest.is_some()
                    && ui.add_enabled(!working, egui::Button::new("Change")).clicked()
                {
                    self.choose_dest();
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| match &self.dest {
                    Some(d) => {
                        ui.label(RichText::new("Saving to").color(c.faint));
                        ui.add(egui::Label::new(d.display().to_string()).truncate());
                    }
                    None => {
                        ui.label(RichText::new("No save folder chosen yet").color(c.faint));
                    }
                });
            });
        });
    }

    fn show_card(&mut self, ui: &mut Ui) {
        let c = look(ui);
        let mut todo = Do::Nothing;
        Frame::new()
            .fill(c.card)
            .stroke(Stroke::new(1.0, c.line))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(22))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(210.0);
                ui.horizontal_top(|ui| {
                    let (fill, colour) = match &self.screen {
                        Screen::Working(w) => {
                            let p = w.progress.lock().unwrap();
                            let f = p.done as f32 / p.total.max(1) as f32;
                            (if p.step == 0 { 0.0 } else { f }, c.accent)
                        }
                        Screen::Finished(f) => match f.outcome.status {
                            Status::Passed => (1.0, c.good),
                            _ => (1.0, c.bad),
                        },
                        _ => (0.0, c.accent),
                    };
                    draw_disc(ui, fill, colour);
                    ui.add_space(14.0);
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        todo = self.show_screen(ui);
                    });
                });
            });
        let ctx = ui.ctx().clone();
        match todo {
            Do::Nothing => {}
            Do::ChooseDest => self.choose_dest(),
            Do::PickByHand => {
                if let Some(p) =
                    rfd::FileDialog::new().set_title("Choose the CD").set_directory("/Volumes").pick_folder()
                {
                    self.offer(Disc::from_folder(p));
                }
            }
            Do::Start { disc, name, checked, retry } => {
                self.start(&ctx, disc, name, checked, retry)
            }
            Do::Skip(d) => {
                self.handled.insert(d.key());
                self.screen = Screen::Waiting;
            }
            Do::MoveOn => self.screen = Screen::Waiting,
            Do::Eject(d) => self.eject(&d),
        }
    }

    fn show_screen(&mut self, ui: &mut Ui) -> Do {
        let c = look(ui);
        let mut todo = Do::Nothing;
        let (discs, stuck) = {
            let w = self.watch.lock().unwrap();
            let stuck = w.unreadable_since.is_some_and(|t| t.elapsed().as_secs() > 40);
            (w.discs.clone(), stuck)
        };
        let ready = self.dest_ok;
        let eject_failed = self.eject_failed.load(Ordering::Relaxed);
        let auto_eject = &mut self.auto_eject;
        match &mut self.screen {
            Screen::Waiting if self.dest.is_none() => {
                heading(ui, "Choose where to save your CDs", None);
                body(ui, "Pick a folder on your SSD. Each CD gets its own folder inside it.");
                ui.add_space(6.0);
                if strong_button(ui, "Choose folder", true) {
                    todo = Do::ChooseDest;
                }
            }
            Screen::Waiting if !ready => {
                heading(ui, "Your SSD isn't connected", None);
                body(ui, "Plug it in and this will carry on by itself, or change the folder above.");
            }
            Screen::Waiting => {
                let music = discs.iter().any(|d| d.music);
                let handled = discs.iter().any(|d| self.handled.contains(&d.key()));
                if stuck {
                    heading(ui, "This disc can't be read", Some(c.warn));
                    body(
                        ui,
                        "There's a disc in the drive, but your Mac can't see any files on it. It \
                         may be blank, dirty or damaged. Wipe it from the centre outwards and try \
                         again.",
                    );
                } else if music && !handled {
                    heading(ui, "That's a music CD", Some(c.warn));
                    body(ui, "Use XLD for this one. It checks music for misreads, which this app can't.");
                } else if handled {
                    heading(ui, "Take this CD out", None);
                    body(ui, "Then put the next one in.");
                } else {
                    heading(ui, "Put a CD in", None);
                    body(ui, "It can take up to a minute for an old disc to show up.");
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if let Some(d) = discs.first()
                        && ui.button("Eject").clicked()
                    {
                        todo = Do::Eject(d.clone());
                    }
                    if ui.button("Choose a disc by hand").clicked() {
                        todo = Do::PickByHand;
                    }
                });
            }
            Screen::Naming { disc, name, error, focus } => {
                heading(ui, "Name this CD", None);
                faint(ui, &format!("The disc calls itself “{}”.", disc.label));
                let edit = ui.add(
                    egui::TextEdit::singleline(name)
                        .hint_text("Such as Christmas 2003")
                        .font(FontId::proportional(18.0))
                        .margin(Margin::symmetric(10, 8))
                        .desired_width(f32::INFINITY),
                );
                if *focus {
                    edit.request_focus();
                    *focus = false;
                }
                if edit.changed() {
                    *error = None;
                }
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if let Some(e) = error {
                    ui.add(egui::Label::new(RichText::new(&*e).color(c.bad)).wrap());
                }
                if !ready {
                    ui.label(RichText::new("Your SSD isn't connected.").color(c.bad));
                }
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if (strong_button(ui, "Copy and check", ready) || enter) && ready {
                        match engine::check_name(name, self.dest.as_ref().unwrap()) {
                            Ok(n) => {
                                todo = Do::Start {
                                    disc: disc.clone(),
                                    name: n,
                                    checked: BTreeMap::new(),
                                    retry: false,
                                }
                            }
                            Err(e) => {
                                *error = Some(e);
                                *focus = true;
                            }
                        }
                    }
                    if ui.button("Use disc's name").clicked() {
                        *name = disc.label.clone();
                        *error = None;
                        *focus = true;
                    }
                    if ui.button("Skip this CD").clicked() {
                        todo = Do::Skip(disc.clone());
                    }
                });
                ui.checkbox(auto_eject, "Eject the CD when it passes");
            }
            Screen::Working(w) => {
                let p = w.progress.lock().unwrap().clone();
                heading(ui, &w.name, None);
                let part = p.done as f64 / p.total.max(1) as f64;
                let (step, overall) = match p.step {
                    0 => ("Looking at the disc".to_string(), 0.0),
                    1 => (format!("Step 1 of 2: copying, {:.0}%", part * 100.0), part / 2.0),
                    _ => (
                        format!("Step 2 of 2: reading it all again to check, {:.0}%", part * 100.0),
                        0.5 + part / 2.0,
                    ),
                };
                body(ui, &step);
                ui.add(
                    egui::ProgressBar::new(overall as f32)
                        .desired_height(8.0)
                        .corner_radius(4)
                        .fill(c.accent),
                );
                let mut line = format!("{} of {}", p.files_done, count(p.files_total, "file"));
                if let Some(l) = left(w.started.elapsed(), overall) {
                    line += &format!(", {l}");
                }
                if p.step > 0 {
                    faint(ui, &line);
                    ui.add(egui::Label::new(RichText::new(&p.current).color(c.faint)).truncate());
                }
                if p.issues > 0 {
                    let t = format!("{} so far. Carrying on.", count(p.issues, "problem"));
                    ui.label(RichText::new(t).color(c.bad));
                }
                ui.add_space(4.0);
                if self.asking_to_quit {
                    body(ui, "Quit now? This CD won't be finished.");
                    ui.horizontal(|ui| {
                        if ui.button("Quit").clicked() {
                            std::process::exit(0);
                        }
                        if strong_button(ui, "Keep copying", true) {
                            self.asking_to_quit = false;
                        }
                    });
                } else {
                    let stopping = w.cancel.load(Ordering::Relaxed);
                    let t = if stopping { "Stopping" } else { "Stop" };
                    if ui.add_enabled(!stopping, egui::Button::new(t)).clicked() {
                        w.cancel.store(true, Ordering::Relaxed);
                    }
                }
            }
            Screen::Finished(f) => {
                let o = &f.outcome;
                let passed = o.status == Status::Passed;
                let (word, colour) = match o.status {
                    Status::Passed => ("Passed", c.good),
                    Status::Failed => ("Problems found", c.bad),
                    Status::Stopped => ("Not finished", c.bad),
                };
                heading(ui, &format!("{word}: {}", f.name), Some(colour));
                body(ui, &o.message);
                if let Some(n) = &f.note {
                    ui.add(egui::Label::new(RichText::new(n).color(c.warn)).wrap());
                }
                if !o.issues.is_empty() {
                    egui::ScrollArea::vertical().max_height(120.0).auto_shrink([false, true]).show(
                        ui,
                        |ui| {
                            for i in &o.issues {
                                ui.add(
                                    egui::Label::new(format!("{}: {}", i.file, i.what)).wrap(),
                                );
                            }
                        },
                    );
                }
                // The disc may have been taken out, cleaned and put back.
                let back = if f.disc.by_hand {
                    f.disc.mount.is_dir().then(|| f.disc.clone())
                } else {
                    discs.iter().find(|d| !d.music && d.label == f.disc.label).cloned()
                };
                if !passed && o.started {
                    let t = if back.is_none() {
                        "Put the same CD back in to try the missing files again."
                    } else if o.status == Status::Stopped {
                        "The CD is still here, so you can finish it. Files already checked are kept."
                    } else {
                        "Eject it, wipe it from the centre outwards, put it back, then try the \
                         missing files again."
                    };
                    faint(ui, t);
                } else if passed && eject_failed {
                    faint(ui, "The CD didn't eject by itself. Press the button on the drive.");
                } else if passed {
                    faint(ui, "Put the next CD in when you're ready.");
                }
                ui.add_space(4.0);
                let again = match o.status {
                    Status::Stopped => "Carry on",
                    _ => "Try missing files again",
                };
                ui.horizontal_wrapped(|ui| {
                    if !passed
                        && o.started
                        && strong_button(ui, again, back.is_some() && ready)
                    {
                        todo = Do::Start {
                            disc: back.clone().unwrap(),
                            name: f.name.clone(),
                            checked: o.checked.clone(),
                            retry: true,
                        };
                    }
                    if o.started && ui.button("Open folder").clicked() {
                        let _ = std::process::Command::new("open").arg(&o.folder).spawn();
                    }
                    if let Some(d) = back
                        && !d.by_hand
                        && ui.button("Eject").clicked()
                    {
                        todo = Do::Eject(d);
                    }
                    if !passed && ui.button("Move on").clicked() {
                        todo = Do::MoveOn;
                    }
                });
            }
        }
        todo
    }

    fn show_past(&self, ui: &mut Ui) {
        if self.past.is_empty() {
            return;
        }
        let c = look(ui);
        let bad = self.past.iter().filter(|p| p.status != Status::Passed).count();
        let mut t = format!("{} this session", count(self.past.len(), "CD"));
        if bad > 0 {
            t += &format!(", {bad} not right yet");
        }
        ui.label(RichText::new(t).color(c.faint));
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for p in &self.past {
                let (word, colour) = match p.status {
                    Status::Passed => ("Passed", c.good),
                    Status::Failed => ("Failed", c.bad),
                    Status::Stopped => ("Stopped", c.bad),
                };
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(66.0, 24.0), Sense::hover());
                    ui.painter().rect_stroke(r, 6.0, Stroke::new(1.0, colour), StrokeKind::Inside);
                    ui.painter().text(
                        r.center(),
                        egui::Align2::CENTER_CENTER,
                        word,
                        FontId::proportional(13.0),
                        colour,
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(&p.detail).color(c.faint));
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(&p.name).truncate());
                        });
                    });
                });
            }
        });
    }
}
