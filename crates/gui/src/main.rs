//! AI Pendrive desktop app: browse Hugging Face, see what runs on this
//! machine and why, download, run and chat.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use aipendrive_core::analyze::{analyze, capacity, recommend, Check, Level, Model, Report, Verdict, Workload};
use aipendrive_core::config::{self, Config, Settings};
use aipendrive_core::diagnose::diagnose;
use aipendrive_core::gguf::{self, GgufInfo};
use aipendrive_core::hardware::{gpu_bandwidth, nvidia_live, Gpu, Hardware, Sampler, Vendor};
use aipendrive_core::hf::{Client, ModelDetail, ModelSummary, SORTS};
use aipendrive_core::launch;
use aipendrive_core::library::{self, LocalModel};
use aipendrive_core::roles::{role_of, Role};
use aipendrive_core::status::{self, ChatStats, ServerStatus};
use aipendrive_core::templates::{self, Outcome};
use aipendrive_core::util::{human_bytes, human_secs, safe_join, tps_range, GIB};
use eframe::egui::{self, Color32, RichText};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    System,
    Catalogue,
    Library,
    Run,
    Dashboard,
    Setup,
}

enum Msg {
    Hardware(Hardware),
    Search(Result<(Vec<ModelSummary>, Option<String>), String>, bool),
    Detail(u64, Result<(Box<ModelDetail>, Option<GgufInfo>), String>),
    Progress(u64, u64),
    Downloaded(Result<PathBuf, String>),
    Status(ServerStatus, (f64, f64, f64), Option<(String, f64, f64, f64)>),
    ChatText(String),
    ChatDone(Result<ChatStats, String>),
}

struct App {
    tab: Tab,
    root: PathBuf,
    cfg: Config,
    client: Client,
    token_input: String,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    hw: Option<Hardware>,
    what_if: Option<(f32, f32)>,
    notice: String,
    // catalogue
    query: String,
    gguf_only: bool,
    sort: usize,
    results: Vec<ModelSummary>,
    next_page: Option<String>,
    searching: bool,
    detail: Option<(Box<ModelDetail>, Option<GgufInfo>)>,
    detail_request: u64,
    loading_detail: bool,
    variant: usize,
    download: Option<(String, u64, u64, Arc<AtomicBool>)>,
    // library and run
    library: Vec<(LocalModel, Option<GgufInfo>)>,
    model: Option<usize>,
    profile: String,
    settings: Settings,
    prompt_tokens: u64,
    reply_tokens: u64,
    server: Option<Child>,
    server_alive: Arc<AtomicBool>,
    /// The last start ended by itself, so the log is worth explaining.
    server_failed: bool,
    // chat
    chat: Vec<(String, String)>,
    input: String,
    temperature: f64,
    chatting: Option<Arc<AtomicBool>>,
    stats: Option<ChatStats>,
    // dashboard
    status: Option<(ServerStatus, (f64, f64, f64), Option<(String, f64, f64, f64)>)>,
    watch: Arc<AtomicBool>,
    watch_url: Arc<std::sync::Mutex<String>>,
}

fn level_color(l: Level) -> Color32 {
    match l {
        Level::Ok => Color32::from_rgb(70, 170, 90),
        Level::Info => Color32::from_rgb(90, 140, 210),
        Level::Warn => Color32::from_rgb(210, 150, 30),
        Level::Fail => Color32::from_rgb(215, 70, 70),
    }
}

fn verdict_color(v: Verdict) -> Color32 {
    level_color(match v {
        Verdict::Excellent | Verdict::Good => Level::Ok,
        Verdict::Usable => Level::Info,
        Verdict::Slow | Verdict::NeedsChanges | Verdict::Unknown => Level::Warn,
        Verdict::NotAModel => Level::Info,
        Verdict::WontRun => Level::Fail,
    })
}

fn show_checks(ui: &mut egui::Ui, checks: &[Check]) {
    for c in checks {
        ui.horizontal_top(|ui| {
            let tag = match c.level {
                Level::Ok => "OK  ",
                Level::Info => "INFO",
                Level::Warn => "WARN",
                Level::Fail => "FAIL",
            };
            ui.label(RichText::new(tag).monospace().strong().color(level_color(c.level)));
            ui.add(egui::Label::new(format!("{}: {}", c.title, c.detail)).wrap());
        });
    }
}

const PROMPTS: &[(&str, &str)] = &[
    ("Say hello", "Introduce yourself in two sentences."),
    ("Explain simply", "Explain how a vaccine works to a 12-year-old."),
    ("Write code", "Write a Python function that checks whether a string is a palindrome, with three tests."),
    ("Debug code", "Find the bug and fix it:\n\ndef average(xs):\n    return sum(xs) / len(xs) - 1"),
    ("Summarize", "Summarize the following in five bullet points:\n\n"),
    ("Translate", "Translate into Bengali and Hindi: 'The meeting is moved to Friday morning.'"),
    ("Draft an email", "Write a short, polite email asking for a two-day extension on an assignment."),
    ("Reasoning test", "A bat and a ball cost 110 rupees. The bat costs 100 rupees more than the ball. What does the ball cost? Show your steps."),
    ("Quiz me", "Ask me five questions about data structures, one at a time."),
    ("Speed test", "Count from 1 to 200, separated by commas."),
];

/// Returns true when the user asks to apply the suggested settings.
fn show_report(ui: &mut egui::Ui, r: &Report) -> bool {
    ui.label(
        RichText::new(r.verdict.label())
            .size(20.0)
            .strong()
            .color(verdict_color(r.verdict)),
    );
    ui.add(egui::Label::new(RichText::new(&r.headline).strong()).wrap());
    let mut apply = false;
    if !r.changes.is_empty() {
        ui.add_space(4.0);
        egui::Grid::new("changes").num_columns(3).striped(true).show(ui, |ui| {
            for c in &r.changes {
                ui.label(c.setting);
                ui.label(RichText::new(format!("{} -> {}", c.from, c.to)).strong());
                ui.label(RichText::new(c.why).weak());
                ui.end_row();
            }
        });
        apply = ui.button("Apply these changes").clicked();
    }
    if let Some(s) = &r.speed {
        ui.add_space(4.0);
        egui::Grid::new("speed").num_columns(2).show(ui, |ui| {
            let mut row = |k: &str, v: String| {
                ui.label(k);
                ui.label(RichText::new(v).strong());
                ui.end_row();
            };
            row(
                "Writing speed (estimate)",
                format!("{} tokens/s", tps_range(s.generate_tps.low, s.generate_tps.high)),
            );
            row(
                "First reply",
                format!(
                    "{} to {}",
                    human_secs(s.first_reply_secs.low),
                    human_secs(s.first_reply_secs.high)
                ),
            );
            row(
                "Later replies",
                format!(
                    "{} to {}",
                    human_secs(s.later_reply_secs.low),
                    human_secs(s.later_reply_secs.high)
                ),
            );
            row("Load from SSD", format!("about {}", human_secs(s.load_secs)));
        });
    }
    if !r.checks.is_empty() {
        ui.add_space(4.0);
        egui::CollapsingHeader::new("All the details")
            .default_open(matches!(r.verdict, Verdict::WontRun | Verdict::Unknown))
            .show(ui, |ui| show_checks(ui, &r.checks));
    }
    apply
}

/// Every template with its result for this model. Returns the chosen one.
fn show_templates(ui: &mut egui::Ui, outcomes: &[Outcome]) -> Option<(&'static str, Settings)> {
    let mut chosen = None;
    ui.label(RichText::new("Templates to try").size(16.0).strong());
    if !outcomes.is_empty() && outcomes.iter().all(|o| o.settings.is_none()) {
        ui.label("None of the templates can make this model fit. Choose a smaller model or file.");
        return None;
    }
    for o in outcomes {
        ui.horizontal_wrapped(|ui| {
            match &o.settings {
                Some(s) => {
                    if ui.button("Use").clicked() {
                        chosen = Some((o.template.name, s.clone()));
                    }
                }
                None => {
                    ui.add_enabled(false, egui::Button::new("Use"));
                }
            }
            ui.label(RichText::new(o.template.name).strong());
            let speed = o
                .report
                .speed
                .as_ref()
                .map(|s| format!(", {} tok/s", tps_range(s.generate_tps.low, s.generate_tps.high)))
                .unwrap_or_default();
            let (text, color) = match (&o.settings, o.report.verdict) {
                (None, _) => ("does not fit".to_string(), level_color(Level::Fail)),
                (Some(s), Verdict::NeedsChanges) => (
                    format!("fits after adjusting: context {}{speed}", s.ctx),
                    level_color(Level::Warn),
                ),
                (Some(s), v) => (
                    format!("context {}{speed}", s.ctx),
                    verdict_color(v),
                ),
            };
            ui.label(RichText::new(text).color(color));
            ui.label(RichText::new(o.template.about).small().weak());
        });
    }
    chosen
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> App {
        let (tx, rx) = channel();
        let root = config::find_root();
        let mut notice = String::new();
        let cfg = Config::load(&root).unwrap_or_else(|e| {
            notice = format!("{e:#}. Using defaults.");
            Config::default()
        });
        let mut app = App {
            tab: Tab::System,
            root,
            cfg,
            client: Client::new(),
            token_input: String::new(),
            tx,
            rx,
            hw: None,
            what_if: None,
            notice,
            query: String::new(),
            gguf_only: true,
            sort: 0,
            results: vec![],
            next_page: None,
            searching: false,
            detail: None,
            detail_request: 0,
            loading_detail: false,
            variant: 0,
            download: None,
            library: vec![],
            model: None,
            profile: String::new(),
            settings: Settings::default(),
            prompt_tokens: 500,
            reply_tokens: 400,
            server: None,
            server_alive: Arc::default(),
            server_failed: false,
            chat: vec![],
            input: String::new(),
            temperature: 0.7,
            chatting: None,
            stats: None,
            status: None,
            watch: Arc::new(AtomicBool::new(false)),
            watch_url: Arc::default(),
        };
        app.scan_library();
        app.detect(&cc.egui_ctx);
        app.start_watcher(&cc.egui_ctx);
        app
    }

    /// Run `job` off the UI thread and wake the UI when it reports.
    fn background(&self, ctx: &egui::Context, job: impl FnOnce(&dyn Fn(Msg)) + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            job(&|m| {
                tx.send(m).ok();
                ctx.request_repaint();
            })
        });
    }

    fn detect(&self, ctx: &egui::Context) {
        let root = self.root.clone();
        self.background(ctx, move |send| send(Msg::Hardware(Hardware::detect(&root, true))));
    }

    /// Polls the server every five seconds while the dashboard is open.
    fn start_watcher(&self, ctx: &egui::Context) {
        let (watch, url) = (self.watch.clone(), self.watch_url.clone());
        self.background(ctx, move |send| {
            let mut sampler = Sampler::new();
            let mut last = Instant::now() - Duration::from_secs(60);
            loop {
                std::thread::sleep(Duration::from_millis(250));
                if !watch.load(Ordering::Relaxed) || last.elapsed() < Duration::from_secs(5) {
                    continue;
                }
                last = Instant::now();
                let base = url.lock().map(|u| u.clone()).unwrap_or_default();
                let gpu = nvidia_live().map(|g| (g.name, g.utilization, g.used_mib, g.total_mib));
                send(Msg::Status(status::poll(&base), sampler.sample(), gpu));
            }
        });
    }

    fn machine(&self) -> Option<Hardware> {
        let mut hw = self.hw.clone()?;
        if let Some((vram, ram)) = self.what_if {
            let bytes = |gb: f32| (gb as f64 * GIB as f64) as u64;
            hw.ram_total = bytes(ram);
            hw.ram_available = bytes(ram * 0.8);
            hw.gpus = if vram <= 0.0 {
                vec![]
            } else {
                vec![Gpu {
                    name: format!("hypothetical {vram:.0} GB GPU"),
                    vendor: Vendor::Nvidia,
                    vram_total: bytes(vram),
                    vram_used: 0,
                    bandwidth_gbs: gpu_bandwidth("", bytes(vram)),
                    unified: false,
                    usable: true,
                }]
            };
        }
        Some(hw)
    }

    fn workload(&self) -> Workload {
        Workload {
            prompt_tokens: self.prompt_tokens,
            reply_tokens: self.reply_tokens,
            calibration: self.cfg.calibration,
        }
    }

    fn scan_library(&mut self) {
        self.library = library::scan(&self.cfg.models_path(&self.root))
            .into_iter()
            .map(|m| {
                let h = gguf::read_file(&m.path).ok();
                (m, h)
            })
            .collect();
        self.model = None;
    }

    /// Path inside the models folder, so that folder names count too.
    fn local_name(&self, m: &LocalModel) -> String {
        m.path
            .strip_prefix(self.cfg.models_path(&self.root))
            .unwrap_or_else(|_| std::path::Path::new(m.path.file_name().unwrap_or_default()))
            .to_string_lossy()
            .replace('\\', "/")
    }

    fn local_role(&self, i: usize) -> Role {
        self.library
            .get(i)
            .map_or(Role::Other, |(m, h)| role_of(&self.local_name(m), h.as_ref()))
    }

    fn local_outcomes(&self, i: usize) -> Vec<Outcome> {
        let (Some((m, header)), Some(hw)) = (self.library.get(i), self.machine()) else {
            return vec![];
        };
        if self.local_role(i) != Role::Model || m.parts_found != m.parts_total {
            return vec![];
        }
        let name = self.local_name(m);
        let model = Model {
            file_name: &name,
            size: m.size,
            gguf: header.as_ref(),
        };
        templates::evaluate(&model, &hw, &self.settings, &self.workload())
    }

    fn local_report(&self, i: usize, s: &Settings) -> Option<Report> {
        let (m, header) = self.library.get(i)?;
        let hw = self.machine()?;
        let name = self.local_name(m);
        let mut r = analyze(
            &Model {
                file_name: &name,
                size: m.size,
                gguf: header.as_ref(),
            },
            &hw,
            s,
            &self.workload(),
        );
        if m.parts_found != m.parts_total {
            r.verdict = Verdict::WontRun;
            r.checks.push(Check {
                level: Level::Fail,
                title: "Split file".into(),
                detail: format!("Only {} of {} parts are present.", m.parts_found, m.parts_total),
            });
        }
        Some(r)
    }

    fn search(&mut self, ctx: &egui::Context, page: Option<String>) {
        self.searching = true;
        let (client, q, gguf, sort) = (
            self.client.clone(),
            self.query.clone(),
            self.gguf_only,
            SORTS[self.sort],
        );
        self.background(ctx, move |send| {
            let append = page.is_some();
            let r = client
                .search(&q, gguf, sort, 30, page.as_deref())
                .map_err(|e| format!("{e:#}"));
            send(Msg::Search(r, append));
        });
    }

    fn open_model(&mut self, ctx: &egui::Context, id: String) {
        self.detail_request += 1;
        self.loading_detail = true;
        self.detail = None;
        self.variant = usize::MAX;
        let (client, n) = (self.client.clone(), self.detail_request);
        self.background(ctx, move |send| {
            let r = client.model(&id).map(|d| {
                let header = d
                    .variants
                    .iter()
                    .find(|v| v.role == Role::Model)
                    .and_then(|v| client.remote_gguf(&d.summary.id, &v.files[0].name).ok());
                (Box::new(d), header)
            });
            send(Msg::Detail(n, r.map_err(|e| format!("{e:#}"))));
        });
    }

    fn start_download(&mut self, ctx: &egui::Context) {
        let Some((d, _)) = &self.detail else { return };
        let Some(v) = d.variants.get(self.variant) else { return };
        let dir = match safe_join(
            &self.cfg.models_path(&self.root),
            d.summary.id.rsplit('/').next().unwrap_or("model"),
        ) {
            Ok(d) => d,
            Err(e) => {
                self.notice = e.to_string();
                return;
            }
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.download = Some((v.label.clone(), 0, v.size, cancel.clone()));
        let (client, id, files, total) = (self.client.clone(), d.summary.id.clone(), v.files.clone(), v.size);
        self.background(ctx, move |send| {
            let mut before = 0;
            let mut first = None;
            let mut last = Instant::now();
            for f in &files {
                let r = client.download(&id, f, &dir, &mut |done, _| {
                    if last.elapsed() > Duration::from_millis(200) {
                        last = Instant::now();
                        send(Msg::Progress(before + done, total));
                    }
                    !cancel.load(Ordering::Relaxed)
                });
                match r {
                    Ok(p) => first = first.or(Some(p)),
                    Err(e) => return send(Msg::Downloaded(Err(format!("{e:#}")))),
                }
                before += f.size;
            }
            send(Msg::Downloaded(first.ok_or_else(|| "nothing to download".into())));
        });
    }

    fn install_runtime(&mut self, ctx: &egui::Context) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.download = Some(("llamafile runtime".into(), 0, 0, cancel.clone()));
        let root = self.root.clone();
        self.background(ctx, move |send| {
            let mut last = Instant::now();
            let r = launch::install_runtime(&root, &mut |done, total| {
                if last.elapsed() > Duration::from_millis(200) {
                    last = Instant::now();
                    send(Msg::Progress(done, total));
                }
                !cancel.load(Ordering::Relaxed)
            });
            send(Msg::Downloaded(r.map_err(|e| format!("{e:#}"))));
        });
    }

    fn start_server(&mut self, ctx: &egui::Context) {
        let Some(i) = self.model.filter(|&i| i < self.library.len()) else {
            self.notice = "Choose a model first.".into();
            return;
        };
        let role = self.local_role(i);
        if role != Role::Model {
            self.notice = format!("That is a {} file. {}", role.label(), role.explain());
            return;
        }
        // "999 layers" means as many as fit; fill in the real number.
        let mut run = self.settings.clone();
        if let Some(n) = self.local_report(i, &run).and_then(|r| r.auto_gpu_layers) {
            run.gpu_layers = n;
        }
        let (m, _) = &self.library[i];
        let Some(runtime) = self.cfg.find_runtime(&self.root) else {
            self.notice = "No runtime found. Open Setup to install one.".into();
            return;
        };
        match launch::spawn(&runtime, &m.path, &run, Some(&self.root.join("server.log"))) {
            Ok(c) => {
                self.server = Some(c);
                self.server_failed = false;
                self.stats = None;
                let alive = Arc::new(AtomicBool::new(true));
                self.server_alive = alive.clone();
                let settings = self.settings.clone();
                self.background(ctx, move |_| {
                    launch::open_when_ready(&settings, || alive.load(Ordering::Relaxed));
                });
                self.notice = "Server starting. Large models take a while to load.".into();
            }
            Err(e) => self.notice = format!("{e:#}"),
        }
    }

    fn stop_server(&mut self) {
        self.server_alive.store(false, Ordering::Relaxed);
        if let Some(mut c) = self.server.take() {
            c.kill().ok();
            c.wait().ok();
            self.notice = "Server stopped.".into();
        }
    }

    fn send_chat(&mut self, ctx: &egui::Context) {
        let text = self.input.trim().to_string();
        if text.is_empty() || self.chatting.is_some() {
            return;
        }
        self.input.clear();
        self.chat.push(("user".into(), text));
        let history = self.chat.clone();
        self.chat.push(("assistant".into(), String::new()));
        let stop = Arc::new(AtomicBool::new(false));
        self.chatting = Some(stop.clone());
        let (base, temp, max) = (
            launch::base_url(&self.settings),
            self.temperature,
            if self.settings.predict > 0 {
                self.settings.predict.min(u32::MAX as i64) as u32
            } else {
                4096
            },
        );
        self.background(ctx, move |send| {
            let r = status::chat(&base, &history, temp, max, &mut |t| {
                send(Msg::ChatText(t.to_string()));
                !stop.load(Ordering::Relaxed)
            });
            send(Msg::ChatDone(r.map_err(|e| format!("{e:#}"))));
        });
    }

    fn receive(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Hardware(h) => {
                    if self.profile.is_empty() {
                        self.settings.threads = h.physical_cores as u32;
                    }
                    self.hw = Some(h);
                }
                Msg::Search(r, append) => {
                    self.searching = false;
                    match r {
                        Ok((list, next)) => {
                            if !append {
                                self.results.clear();
                            }
                            self.results.extend(list);
                            self.next_page = next;
                            self.notice.clear();
                        }
                        Err(e) => self.notice = e,
                    }
                }
                Msg::Detail(n, r) if n == self.detail_request => {
                    self.loading_detail = false;
                    match r {
                        Ok(d) => self.detail = Some(d),
                        Err(e) => self.notice = e,
                    }
                }
                Msg::Detail(..) => {}
                Msg::Progress(done, total) => {
                    if let Some(d) = &mut self.download {
                        (d.1, d.2) = (done, total);
                    }
                }
                Msg::Downloaded(r) => {
                    self.download = None;
                    match r {
                        Ok(p) => {
                            self.notice = format!("Saved {}", p.display());
                            self.scan_library();
                        }
                        Err(e) => self.notice = e,
                    }
                }
                Msg::Status(s, sys, gpu) => self.status = Some((s, sys, gpu)),
                Msg::ChatText(t) => {
                    if let Some(last) = self.chat.last_mut() {
                        last.1.push_str(&t);
                    }
                }
                Msg::ChatDone(r) => {
                    self.chatting = None;
                    match r {
                        Ok(s) => self.stats = Some(s),
                        Err(e) => {
                            self.chat.pop();
                            self.notice = e;
                        }
                    }
                }
            }
        }
    }

    fn system_tab(&mut self, ui: &mut egui::Ui) {
        let Some(hw) = &self.hw else {
            ui.spinner();
            ui.label("Looking at this computer...");
            return;
        };
        ui.heading("This computer");
        egui::Grid::new("hw").num_columns(2).striped(true).show(ui, |ui| {
            let mut row = |k: &str, v: String| {
                ui.label(k);
                ui.label(v);
                ui.end_row();
            };
            row("System", format!("{} {}", hw.os, hw.arch));
            row(
                "Processor",
                format!("{} ({} cores, {} threads)", hw.cpu, hw.physical_cores, hw.logical_cores),
            );
            row(
                "RAM",
                format!(
                    "{} total, {} free",
                    human_bytes(hw.ram_total),
                    human_bytes(hw.ram_available)
                ),
            );
            row("RAM speed", format!("about {:.0} GB/s measured", hw.ram_bandwidth_gbs));
            if hw.gpus.is_empty() {
                row("GPU", "none detected".into());
            }
            for g in &hw.gpus {
                let note = if g.usable {
                    ""
                } else {
                    " (not counted: integrated or unsupported)"
                };
                row("GPU", format!("{}, {}{note}", g.name, human_bytes(g.vram_total)));
            }
            if let Some(d) = hw.disk_free {
                row("Free disk", human_bytes(d));
            }
        });
        if let Some(m) = self.machine() {
            let (on_gpu, total) = capacity(&m);
            ui.separator();
            ui.heading("What this computer can run");
            if on_gpu > 0 {
                ui.label(format!(
                    "Fast (all on the graphics card): model files up to about {}.",
                    human_bytes(on_gpu)
                ));
            }
            ui.label(format!(
                "Possible at all (slower, shared with the CPU): files up to about {}.",
                human_bytes(total)
            ));
            egui::Grid::new("classes").num_columns(3).striped(true).show(ui, |ui| {
                for billions in [1u64, 2, 4, 8, 14, 32, 70] {
                    // A Q4 file is roughly 0.6 GB per billion parameters.
                    let size = billions * 600_000_000;
                    let (text, level) = if size <= on_gpu {
                        ("fast", Level::Ok)
                    } else if size <= total && on_gpu > 0 {
                        ("works, slower", Level::Warn)
                    } else if size <= total {
                        ("works on the CPU", Level::Warn)
                    } else {
                        ("will not run", Level::Fail)
                    };
                    ui.label(format!("{billions}B model (Q4)"));
                    ui.label(human_bytes(size));
                    ui.label(RichText::new(text).color(level_color(level)));
                    ui.end_row();
                }
            });
            ui.label(RichText::new("A rough guide. Each model's own page gives the exact answer.").weak());
            ui.separator();
        }
        if ui.button("Detect again").clicked() {
            self.hw = None;
            self.detect(ui.ctx());
        }
        ui.separator();
        let mut on = self.what_if.is_some();
        if ui
            .checkbox(
                &mut on,
                "What if I had different hardware? (changes every verdict in the app)",
            )
            .changed()
        {
            self.what_if = on.then_some((8.0, 16.0));
        }
        if let Some((vram, ram)) = &mut self.what_if {
            ui.add(egui::Slider::new(vram, 0.0..=96.0).text("GPU memory, GB (0 = none)"));
            ui.add(
                egui::Slider::new(ram, 4.0..=512.0)
                    .logarithmic(true)
                    .text("System RAM, GB"),
            );
        }
    }

    fn catalogue_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Search Hugging Face, e.g. qwen, gemma, llama")
                    .desired_width(320.0),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            egui::ComboBox::from_id_salt("sort")
                .selected_text(SORTS[self.sort])
                .show_ui(ui, |ui| {
                    for (i, s) in SORTS.iter().enumerate() {
                        ui.selectable_value(&mut self.sort, i, *s);
                    }
                });
            ui.checkbox(&mut self.gguf_only, "Only runnable format (GGUF)");
            if ui.button("Search").clicked() || enter {
                self.search(ui.ctx(), None);
            }
            if self.searching {
                ui.spinner();
            }
        });
        ui.separator();
        let mut open = None;
        let mut more = None;
        egui::Panel::left("results").default_size(360.0).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for m in &self.results {
                    let selected = self.detail.as_ref().is_some_and(|d| d.0.summary.id == m.id);
                    if ui.selectable_label(selected, RichText::new(&m.id).strong()).clicked() {
                        open = Some(m.id.clone());
                    }
                    let mut note = format!("{} downloads, {} likes", m.downloads, m.likes);
                    if m.gated {
                        note += ", gated";
                    }
                    if !m.is_gguf {
                        note += ", not GGUF";
                    }
                    ui.label(RichText::new(note).small().weak());
                }
                if let Some(n) = &self.next_page {
                    if !self.searching && ui.button("Load more").clicked() {
                        more = Some(n.clone());
                    }
                }
            });
        });
        egui::CentralPanel::default().show(ui, |ui| self.detail_view(ui));
        if let Some(id) = open {
            self.open_model(ui.ctx(), id);
        }
        if let Some(n) = more {
            self.search(ui.ctx(), Some(n));
        }
    }

    fn detail_view(&mut self, ui: &mut egui::Ui) {
        if self.loading_detail {
            ui.spinner();
            ui.label("Fetching model info...");
            return;
        }
        let Some((d, header)) = &self.detail else {
            ui.label("Search, then select a model to see whether it runs here.");
            return;
        };
        let Some(hw) = self.machine() else { return };
        let load = self.workload();
        let mut download = false;
        let mut apply = None;
        let mut variant = self.variant;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.heading(&d.summary.id);
            let mut facts = vec![];
            if let Some(a) = &d.architecture {
                facts.push(format!("architecture {a}"));
            }
            if let Some(p) = d.parameters {
                facts.push(format!("{:.1}B parameters", p as f64 / 1e9));
            }
            if let Some(c) = d.context_length {
                facts.push(format!("context {c}"));
            }
            if let Some(l) = &d.license {
                facts.push(format!("license {l}"));
            }
            ui.label(facts.join("  |  "));
            ui.hyperlink_to(
                "Open on huggingface.co",
                format!("https://huggingface.co/{}", d.summary.id),
            );
            if d.summary.gated {
                ui.colored_label(
                    level_color(Level::Warn),
                    "Gated: accept the terms on huggingface.co and add your token in Setup.",
                );
            }
            if d.variants.is_empty() {
                ui.colored_label(
                    level_color(Level::Fail),
                    "WILL NOT RUN: this repository has no GGUF files. Search for a GGUF conversion of it.",
                );
                return;
            }
            ui.separator();
            let analyze_one = |i: usize, s: &Settings| {
                let v = &d.variants[i];
                let mut r = analyze(
                    &Model {
                        file_name: &v.files[0].name,
                        size: v.size,
                        gguf: header.as_ref(),
                    },
                    &hw,
                    s,
                    &load,
                );
                if v.parts_missing {
                    r.verdict = Verdict::WontRun;
                    r.headline = "The repository is missing parts of this split model.".into();
                }
                r
            };
            let reports: Vec<Report> = (0..d.variants.len()).map(|i| analyze_one(i, &self.settings)).collect();
            let summary: Vec<(u64, Verdict)> = d.variants.iter().zip(&reports).map(|(v, r)| (v.size, r.verdict)).collect();
            let best = recommend(&summary);
            if variant >= d.variants.len() {
                variant = best.unwrap_or(0);
            }
            match best {
                Some(b) => ui.colored_label(
                    verdict_color(reports[b].verdict),
                    format!("Recommended for this computer: {}", d.variants[b].label),
                ),
                None => ui.colored_label(
                    level_color(Level::Fail),
                    "No chat model in this repository runs on this computer. Try a model with fewer parameters.",
                ),
            };
            let mut table = |ui: &mut egui::Ui, id: &str, helpers: bool| {
                egui::Grid::new(id).num_columns(4).striped(true).show(ui, |ui| {
                    for (i, v) in d.variants.iter().enumerate() {
                        if (v.role != Role::Model) != helpers {
                            continue;
                        }
                        ui.radio_value(&mut variant, i, &v.label);
                        ui.label(human_bytes(v.size));
                        if helpers {
                            ui.label(RichText::new(v.role.label()).color(level_color(Level::Info)));
                        } else {
                            let r = &reports[i];
                            ui.label(RichText::new(r.verdict.label()).color(verdict_color(r.verdict)));
                            ui.label(
                                r.speed
                                    .as_ref()
                                    .map(|s| format!("{} tok/s", tps_range(s.generate_tps.low, s.generate_tps.high)))
                                    .unwrap_or_default(),
                            );
                        }
                        ui.end_row();
                    }
                });
            };
            ui.label(RichText::new("Chat models").strong());
            egui::ScrollArea::horizontal().id_salt("models").show(ui, |ui| table(ui, "variants", false));
            if d.variants.iter().any(|v| v.role != Role::Model) {
                egui::CollapsingHeader::new("Helper files (not chat models)").show(ui, |ui| {
                    egui::ScrollArea::horizontal().id_salt("helpers").show(ui, |ui| table(ui, "helpers", true));
                });
            }
            ui.separator();
            let i = variant.min(d.variants.len() - 1);
            let v = &d.variants[i];
            ui.label(RichText::new(&v.label).monospace());
            if hw.disk_free.is_some_and(|f| f < v.size) {
                ui.colored_label(
                    level_color(Level::Fail),
                    "Not enough free disk space for this download.",
                );
            } else if self.download.is_none() && ui.button(format!("Download {}", human_bytes(v.size))).clicked() {
                download = true;
            }
            let r = &reports[i];
            if show_report(ui, r) {
                apply = r.suggested.clone();
            }
            if v.role == Role::Model && !v.parts_missing {
                ui.separator();
                let model = Model {
                    file_name: &v.files[0].name,
                    size: v.size,
                    gguf: header.as_ref(),
                };
                if let Some((_, s)) = show_templates(ui, &templates::evaluate(&model, &hw, &self.settings, &load)) {
                    apply = Some(s);
                }
            }
        });
        self.variant = variant;
        if let Some(s) = apply {
            self.settings = s;
            self.profile.clear();
            self.notice = "Settings applied. They are used on the Run & play tab.".into();
        }
        if download {
            self.start_download(ui.ctx());
        }
    }

    fn library_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Models on this drive");
            if ui.button("Rescan").clicked() {
                self.scan_library();
            }
        });
        ui.label(format!(
            "{}  (you can also copy .gguf files there, or drop one onto this window)",
            self.cfg.models_path(&self.root).display()
        ));
        ui.separator();
        let mut use_model = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if self.library.is_empty() {
                ui.label("Nothing yet. Download one from the Model catalogue tab.");
            }
            for (i, (m, _)) in self.library.iter().enumerate() {
                ui.horizontal(|ui| {
                    let role = self.local_role(i);
                    if ui.add_enabled(role == Role::Model, egui::Button::new("Use")).clicked() {
                        use_model = Some(i);
                    }
                    ui.label(human_bytes(m.size));
                    if let Some(r) = self.local_report(i, &self.settings) {
                        let text = if role == Role::Model { r.verdict.label() } else { role.label() };
                        ui.label(RichText::new(text).color(verdict_color(r.verdict)))
                            .on_hover_text(r.headline);
                    }
                    ui.label(m.path.file_name().unwrap_or_default().to_string_lossy());
                });
            }
        });
        if let Some(i) = use_model {
            self.model = Some(i);
            self.tab = Tab::Run;
        }
    }

    fn settings_panel(&mut self, ui: &mut egui::Ui) {
        let names: Vec<String> = self.cfg.profiles.keys().cloned().collect();
        let model_name = |m: &LocalModel| m.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let current = self
            .model
            .and_then(|i| self.library.get(i))
            .map(|m| model_name(&m.0))
            .unwrap_or_else(|| "choose a model".into());
        egui::ComboBox::from_label("Model")
            .selected_text(current)
            .width(240.0)
            .show_ui(ui, |ui| {
                for (i, (m, _)) in self.library.iter().enumerate() {
                    if self.local_role(i) != Role::Model {
                        continue;
                    }
                    ui.selectable_value(&mut self.model, Some(i), model_name(m));
                }
            });
        if let Some(i) = self.model {
            egui::CollapsingHeader::new("Templates").default_open(true).show(ui, |ui| {
                if let Some((name, settings)) = show_templates(ui, &self.local_outcomes(i)) {
                    self.notice = format!("Template '{name}' applied. Stop and start the server to use it.");
                    self.profile.clear();
                    self.settings = settings;
                }
            });
        }
        let shown = if self.profile.is_empty() {
            "custom"
        } else {
            &self.profile
        };
        let mut picked = None;
        egui::ComboBox::from_label("Profile")
            .selected_text(shown)
            .show_ui(ui, |ui| {
                for n in &names {
                    if ui.selectable_label(&self.profile == n, n).clicked() {
                        picked = Some(n.clone());
                    }
                }
            });
        if let Some(n) = picked {
            let p = self.cfg.profiles[&n].clone();
            self.settings = p.settings;
            let wanted = library::locate(&self.root.join(&p.model), &self.cfg.models_path(&self.root));
            match self.library.iter().position(|m| m.0.path == wanted) {
                Some(i) => self.model = Some(i),
                None => self.notice = format!("Profile settings applied. Its model is not downloaded ({}).", p.model),
            }
            self.profile = n;
        }
        let s = &mut self.settings;
        egui::Grid::new("settings").num_columns(2).show(ui, |ui| {
            macro_rules! row {
                ($label:expr, $widget:expr) => {
                    ui.label($label);
                    ui.add($widget);
                    ui.end_row();
                };
            }
            row!(
                "Context (CTX)",
                egui::DragValue::new(&mut s.ctx).range(512..=2_000_000).speed(256)
            );
            row!(
                "Max reply (PREDICT)",
                egui::DragValue::new(&mut s.predict).range(-1..=1_000_000).speed(128)
            );
            row!("GPU layers", egui::DragValue::new(&mut s.gpu_layers).range(0..=999));
            row!("CPU threads", egui::DragValue::new(&mut s.threads).range(1..=256));
            row!("Batch", egui::DragValue::new(&mut s.batch).range(32..=4096));
            row!("Micro-batch", egui::DragValue::new(&mut s.ubatch).range(32..=4096));
            row!("Port", egui::DragValue::new(&mut s.port).range(1024..=65535));
            for (label, value, id) in [("KV cache K", &mut s.cache_k, "k"), ("KV cache V", &mut s.cache_v, "v")] {
                ui.label(label);
                egui::ComboBox::from_id_salt(id)
                    .selected_text(value.clone())
                    .show_ui(ui, |ui| {
                        for o in ["f16", "q8_0", "q4_0"] {
                            ui.selectable_value(value, o.to_string(), o);
                        }
                    });
                ui.end_row();
            }
        });
        let mut flash = s.flash_attn != "off";
        if ui.checkbox(&mut flash, "Flash Attention").changed() {
            s.flash_attn = if flash { "on" } else { "off" }.into();
        }
        ui.checkbox(&mut s.no_mmap, "No memory mapping (USB drives)");
        ui.checkbox(&mut s.metrics, "Metrics for the dashboard");
        let mut tools = !s.tools.is_empty();
        if ui.checkbox(&mut tools, "Agent tools in the web UI").changed() {
            s.tools = if tools { "all".into() } else { String::new() };
        }
        if tools {
            ui.colored_label(
                level_color(Level::Warn),
                "The model can read, edit and run commands on this computer. Use only with models you trust.",
            );
        }
        ui.separator();
        ui.label("Time estimate for:");
        ui.add(
            egui::Slider::new(&mut self.prompt_tokens, 10..=100_000)
                .logarithmic(true)
                .text("prompt tokens"),
        );
        ui.add(
            egui::Slider::new(&mut self.reply_tokens, 10..=32_000)
                .logarithmic(true)
                .text("reply tokens"),
        );
    }

    fn run_tab(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("settings_side").default_size(380.0).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                let mut apply = None;
                self.settings_panel(ui);
                ui.separator();
                if let Some(r) = self.model.and_then(|i| self.local_report(i, &self.settings)) {
                    if show_report(ui, &r) {
                        apply = r.suggested;
                    }
                }
                if let Some(s) = apply {
                    self.settings = s;
                }
            });
        });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                if self.server.is_none() {
                    if ui.button("Start server").clicked() {
                        self.start_server(ui.ctx());
                    }
                } else {
                    if ui.button("Stop server").clicked() {
                        self.stop_server();
                    }
                    if ui.button("Open web UI").clicked() {
                        if let Err(e) = open::that(format!("{}/", launch::base_url(&self.settings))) {
                            self.notice = e.to_string();
                        }
                    }
                    ui.label(format!("running at {}", launch::base_url(&self.settings)));
                }
            });
            if self.server_failed {
                if let Some(d) = diagnose(&tail(&self.root.join("server.log"), 16 * 1024)) {
                    ui.colored_label(level_color(Level::Fail), format!("Why it stopped: {}", d.cause));
                    ui.label(format!("What to do: {}", d.fix));
                }
            }
            ui.collapsing("Server log", |ui| {
                if ui.button("Refresh").clicked() {
                    ui.ctx().request_repaint();
                }
                egui::ScrollArea::vertical()
                    .id_salt("log")
                    .max_height(200.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        ui.monospace(tail(&self.root.join("server.log"), 16 * 1024));
                    });
            });
            ui.separator();
            ui.heading("Playground");
            ui.horizontal(|ui| {
                ui.add(egui::Slider::new(&mut self.temperature, 0.0..=2.0).text("temperature"));
                if ui.button("Clear chat").clicked() && self.chatting.is_none() {
                    self.chat.clear();
                }
                if let Some(t) = self.stats.as_ref().and_then(|s| s.generate_tps) {
                    ui.label(format!("measured: {t:.1} tok/s"));
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Try:");
                for (name, text) in PROMPTS {
                    if ui.small_button(*name).clicked() {
                        self.input = (*text).into();
                    }
                }
            });
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::multiline(&mut self.input)
                        .desired_rows(1)
                        .return_key(egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter))
                        .hint_text("Say something")
                        .desired_width(ui.available_width() - 70.0),
                );
                let enter = edit.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                match &self.chatting {
                    Some(stop) => {
                        if ui.button("Stop").clicked() {
                            stop.store(true, Ordering::Relaxed);
                        }
                    }
                    None => {
                        if ui.button("Send").clicked() || enter {
                            self.send_chat(ui.ctx());
                        }
                    }
                }
            });
            egui::ScrollArea::vertical()
                .id_salt("chat")
                .auto_shrink(false)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for (role, text) in &self.chat {
                        ui.label(RichText::new(if role == "user" { "You" } else { "Model" }).strong());
                        ui.add(egui::Label::new(text).wrap());
                        ui.add_space(8.0);
                    }
                });
        });
    }

    fn dashboard_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Status dashboard");
        ui.label(format!(
            "{}  (refreshes every 5 seconds)",
            launch::base_url(&self.settings)
        ));
        let Some((s, (cpu, used, total), gpu)) = &self.status else {
            ui.spinner();
            return;
        };
        let show = |v: Option<f64>| v.map(|v| format!("{v:.1}")).unwrap_or_else(|| "N/A".into());
        egui::Grid::new("status").num_columns(2).striped(true).show(ui, |ui| {
            let mut row = |k: &str, v: String| {
                ui.label(k);
                ui.label(v);
                ui.end_row();
            };
            row("Server", s.health.clone());
            row("Model", s.model.clone().unwrap_or_else(|| "N/A".into()));
            row(
                "Context",
                s.context.map(|c| c.to_string()).unwrap_or_else(|| "N/A".into()),
            );
            row("Prompt speed, tok/s", show(s.prompt_tps));
            row("Writing speed, tok/s", show(s.generate_tps));
            row(
                "Requests",
                format!("processing {}, pending {}", show(s.processing), show(s.pending)),
            );
            row("KV cache tokens", show(s.kv_tokens));
        });
        let bar = |ui: &mut egui::Ui, label: String, frac: f64| {
            ui.add(egui::ProgressBar::new(frac.clamp(0.0, 1.0) as f32).text(label));
        };
        bar(ui, format!("CPU {cpu:.0}%"), cpu / 100.0);
        bar(ui, format!("RAM {used:.1} / {total:.1} GB"), used / total.max(0.1));
        match gpu {
            Some((name, util, mem, cap)) => {
                ui.label(name);
                bar(ui, format!("GPU {util:.0}%"), util / 100.0);
                bar(ui, format!("VRAM {mem:.0} / {cap:.0} MiB"), mem / cap.max(1.0));
            }
            None => {
                ui.label("NVIDIA GPU data unavailable");
            }
        }
        if !s.detail.is_empty() {
            ui.colored_label(level_color(Level::Warn), &s.detail);
        }
    }

    fn setup_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Setup");
        ui.label(format!("Project folder: {}", self.root.display()));
        if ui.button("Create folders and aipendrive.toml").clicked() {
            self.notice = match Config::init(&self.root) {
                Ok(()) => "Project folder is ready.".into(),
                Err(e) => format!("{e:#}"),
            };
        }
        ui.separator();
        match self.cfg.find_runtime(&self.root) {
            Some(r) => {
                ui.label(format!("Runtime: {}", r.display()));
            }
            None => {
                ui.colored_label(level_color(Level::Warn), "No runtime found.");
                ui.label(format!("Downloads llamafile from {}", launch::runtime_url()));
                if self.download.is_none() && ui.button("Download llamafile").clicked() {
                    self.install_runtime(ui.ctx());
                }
            }
        }
        ui.horizontal(|ui| {
            ui.label("Use a different runtime (path to llamafile or llama-server):");
            if ui.text_edit_singleline(&mut self.cfg.runtime).lost_focus() {
                if let Err(e) = self.cfg.save(&self.root) {
                    self.notice = format!("{e:#}");
                }
            }
        });
        ui.separator();
        ui.label(if self.client.has_token() {
            "A Hugging Face token is active."
        } else {
            "No Hugging Face token (only needed for gated or private models)."
        });
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.token_input)
                    .password(true)
                    .hint_text("hf_..."),
            );
            if ui.button("Use for this session").clicked() {
                self.client.set_token(&self.token_input);
                self.token_input.clear();
            }
        });
        ui.label(RichText::new("The token is kept in memory only, never written to the drive.").weak());
    }
}

/// Last `max` bytes of a file, without terminal escape codes.
fn tail(path: &std::path::Path, max: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    f.seek(SeekFrom::Start(len.saturating_sub(max))).ok();
    let mut b = vec![];
    f.take(max).read_to_end(&mut b).ok();
    String::from_utf8_lossy(&b)
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.receive();
        if let Some(code) = self.server.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
            self.server = None;
            self.server_alive.store(false, Ordering::Relaxed);
            self.server_failed = true;
            let why = diagnose(&tail(&self.root.join("server.log"), 16 * 1024)).map_or("See the server log.", |d| d.cause);
            self.notice = format!("The server stopped ({code}). {why}");
        }
        if self.server.is_some() {
            ui.ctx().request_repaint_after(Duration::from_secs(2));
        }
        if let Some(path) = ui.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf())) {
            if let Some(m) = library::describe(&path).filter(|_| path.extension().is_some_and(|e| e == "gguf")) {
                let header = gguf::read_file(&m.path).ok();
                self.library.push((m, header));
                self.model = Some(self.library.len() - 1);
                self.tab = Tab::Run;
            }
        }
        self.watch.store(self.tab == Tab::Dashboard, Ordering::Relaxed);
        if let Ok(mut u) = self.watch_url.lock() {
            *u = launch::base_url(&self.settings);
        }

        egui::Panel::top("tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("AI Pendrive");
                ui.separator();
                for (tab, label) in [
                    (Tab::System, "My system"),
                    (Tab::Catalogue, "Model catalogue"),
                    (Tab::Library, "My models"),
                    (Tab::Run, "Run & play"),
                    (Tab::Dashboard, "Dashboard"),
                    (Tab::Setup, "Setup"),
                ] {
                    ui.selectable_value(&mut self.tab, tab, label);
                }
            });
        });
        let mut cancel = false;
        egui::Panel::bottom("notices").show(ui, |ui| {
            if let Some((name, done, total, _)) = &self.download {
                ui.horizontal(|ui| {
                    cancel = ui.button("Cancel").clicked();
                    let frac = *done as f32 / (*total).max(1) as f32;
                    ui.add(egui::ProgressBar::new(frac).text(format!(
                        "{name}: {} of {}",
                        human_bytes(*done),
                        human_bytes(*total)
                    )));
                });
            }
            ui.label(if self.notice.is_empty() {
                "Estimates are approximate; the playground shows measured speed."
            } else {
                &self.notice
            });
        });
        if cancel {
            if let Some(d) = &self.download {
                d.3.store(true, Ordering::Relaxed);
            }
        }
        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::System => self.system_tab(ui),
            Tab::Catalogue => self.catalogue_tab(ui),
            Tab::Library => self.library_tab(ui),
            Tab::Run => self.run_tab(ui),
            Tab::Dashboard => self.dashboard_tab(ui),
            Tab::Setup => self.setup_tab(ui),
        });
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.stop_server();
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1150.0, 760.0])
            .with_min_inner_size([800.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native("AI Pendrive", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
