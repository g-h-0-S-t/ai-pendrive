use aipendrive_core::analyze::{analyze, capacity, recommend, Level, Model, Report, Verdict, Workload};
use aipendrive_core::config::{Config, Settings};
use aipendrive_core::gguf::{self, GgufInfo};
use aipendrive_core::hardware::{self, Hardware};
use aipendrive_core::hf::{Client, ModelDetail};
use aipendrive_core::roles::Role;
use aipendrive_core::templates::{self, TEMPLATES};
use aipendrive_core::util::{human_bytes, human_secs, safe_join, tps_range, GIB};
use aipendrive_core::{config, diagnose, launch, library, status};
use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use std::io::Write;
use std::path::{Path, PathBuf};

mod dashboard;

#[derive(Parser)]
#[command(
    name = "aipendrive",
    version,
    about = "Portable local LLMs: find a model, check it fits, run it."
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

/// Pretend to be a different machine ("would it run on a 12 GB card?").
#[derive(Args, Clone)]
struct WhatIf {
    /// GPU memory in GB (0 = no GPU)
    #[arg(long)]
    vram: Option<f64>,
    /// System RAM in GB
    #[arg(long)]
    ram: Option<f64>,
    /// GPU memory bandwidth in GB/s
    #[arg(long)]
    gpu_bandwidth: Option<f64>,
}

#[derive(Args, Clone)]
struct Tuning {
    /// Start from a profile's settings (4gb, 6gb, 8gb, no_gpu, or your own)
    #[arg(long)]
    profile: Option<String>,
    /// Apply a ready-made template (see `aipendrive templates`)
    #[arg(long)]
    template: Option<String>,
    #[arg(long)]
    ctx: Option<u64>,
    #[arg(long, allow_hyphen_values = true)]
    predict: Option<i64>,
    #[arg(long)]
    threads: Option<u32>,
    #[arg(long)]
    gpu_layers: Option<u32>,
    #[arg(long)]
    batch: Option<u32>,
    #[arg(long)]
    ubatch: Option<u32>,
    #[arg(long)]
    cache_k: Option<String>,
    #[arg(long)]
    cache_v: Option<String>,
    #[arg(long, value_parser = ["on", "off", "auto"])]
    flash_attn: Option<String>,
    #[arg(long)]
    host: Option<String>,
    #[arg(long)]
    port: Option<u16>,
    /// Agent tools: "all", a comma list, or "" to disable
    #[arg(long)]
    tools: Option<String>,
    /// Use memory mapping (drops --no-mmap)
    #[arg(long)]
    mmap: bool,
    /// Extra runtime argument (repeatable)
    #[arg(long = "arg", allow_hyphen_values = true)]
    extra: Vec<String>,
}

impl Tuning {
    fn parse_defaults() -> Tuning {
        Tuning {
            profile: None,
            template: None,
            ctx: None,
            predict: None,
            threads: None,
            gpu_layers: None,
            batch: None,
            ubatch: None,
            cache_k: None,
            cache_v: None,
            flash_attn: None,
            host: None,
            port: None,
            tools: None,
            mmap: false,
            extra: vec![],
        }
    }

    fn settings(&self, cfg: &Config, hw: Option<&Hardware>) -> Result<Settings> {
        let mut s = match &self.profile {
            Some(p) => cfg
                .profiles
                .get(p)
                .with_context(|| format!("unknown profile {p:?}"))?
                .settings
                .clone(),
            None => {
                let mut s = Settings::default();
                if let Some(hw) = hw {
                    s.threads = hw.physical_cores as u32;
                }
                s
            }
        };
        if let Some(id) = &self.template {
            let t = templates::find(id).with_context(|| format!("unknown template {id:?} (see `aipendrive templates`)"))?;
            s = t.apply(&s);
        }
        macro_rules! set {
            ($($f:ident => $t:ident),*) => { $( if let Some(v) = &self.$f { s.$t = v.clone(); } )* };
        }
        set!(ctx => ctx, predict => predict, threads => threads, gpu_layers => gpu_layers,
             batch => batch, ubatch => ubatch, cache_k => cache_k, cache_v => cache_v,
             flash_attn => flash_attn, host => host, port => port, tools => tools);
        if self.mmap {
            s.no_mmap = false;
        }
        s.extra_args.extend(self.extra.clone());
        Ok(s)
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Create the folder layout and aipendrive.toml
    Setup,
    /// Show this computer's CPU, RAM, GPU and disk
    Hw,
    /// Search the Hugging Face catalogue
    Search {
        query: Vec<String>,
        /// Include models that are not GGUF (they cannot run directly)
        #[arg(long)]
        all: bool,
        #[arg(long, default_value = "downloads", value_parser = ["downloads", "likes", "trendingScore", "lastModified"])]
        sort: String,
        #[arg(long, default_value_t = 20)]
        limit: u32,
        /// Number of result pages to fetch
        #[arg(long, default_value_t = 1)]
        pages: u32,
    },
    /// List a repository's files and say which ones run here
    Inspect {
        repo: String,
        #[command(flatten)]
        tuning: Tuning,
        #[command(flatten)]
        what_if: WhatIf,
    },
    /// Full report for one model: a local path, a profile's model, or repo + file
    Check {
        /// Path to a .gguf file, or a repository id
        model: Option<String>,
        /// File inside the repository
        file: Option<String>,
        /// Length of your prompt in tokens (for the time estimate)
        #[arg(long, default_value_t = 500)]
        prompt: u64,
        /// Length of the reply in tokens
        #[arg(long, default_value_t = 400)]
        reply: u64,
        #[command(flatten)]
        tuning: Tuning,
        #[command(flatten)]
        what_if: WhatIf,
    },
    /// Download a model (resumes, verifies the checksum)
    Download {
        repo: String,
        /// File name, or a quantization such as Q4_K_M
        file: String,
        /// Destination folder (default: models/<repo name>)
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// List models on disk
    List,
    /// Show launch profiles
    Profiles,
    /// List ready-made templates, or show how each does with a local model
    Templates { model: Option<PathBuf> },
    /// Start the server and open the web UI
    Run {
        /// Model file (default: the profile's model)
        model: Option<PathBuf>,
        #[command(flatten)]
        tuning: Tuning,
        /// Runtime executable (llamafile or llama-server)
        #[arg(long)]
        runtime: Option<PathBuf>,
        /// Print the command instead of running it
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        no_browser: bool,
        /// Start even if the model is not expected to fit
        #[arg(long)]
        force: bool,
    },
    /// Live terminal dashboard for a running server
    Status {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8080)]
        port: u16,
        #[arg(long, default_value_t = 5)]
        refresh: u64,
        /// Print one frame and exit
        #[arg(long)]
        once: bool,
    },
    /// Measure real speed on a running server and calibrate the estimates
    Bench {
        /// The model the server has loaded
        model: PathBuf,
        #[command(flatten)]
        tuning: Tuning,
    },
    /// Download the official llamafile runtime into server/
    Runtime,
    /// Explain why the server failed, from its log
    Explain {
        #[arg(default_value = "server.log")]
        log: PathBuf,
    },
}

fn apply(mut hw: Hardware, w: &WhatIf) -> Hardware {
    use hardware::{Gpu, Vendor};
    let bytes = |gb: f64| (gb.max(0.0) * GIB as f64) as u64;
    if let Some(r) = w.ram {
        hw.ram_total = bytes(r);
        hw.ram_available = bytes(r * 0.8);
    }
    if let Some(v) = w.vram {
        hw.gpus = if v <= 0.0 {
            vec![]
        } else {
            vec![Gpu {
                name: format!("hypothetical {v} GB GPU"),
                vendor: Vendor::Nvidia,
                vram_total: bytes(v),
                vram_used: 0,
                bandwidth_gbs: hardware::gpu_bandwidth("", bytes(v)),
                unified: false,
                usable: true,
            }]
        };
    }
    if let (Some(bw), Some(g)) = (w.gpu_bandwidth, hw.gpus.first_mut()) {
        g.bandwidth_gbs = bw.max(1.0);
    }
    hw
}

fn print_report(r: &Report) {
    println!("\n  VERDICT: {}", r.verdict.label());
    println!("  {}\n", r.headline);
    for c in &r.changes {
        println!("  CHANGE  {}: {} -> {}  ({})", c.setting, c.from, c.to, c.why);
    }
    for c in &r.checks {
        let tag = match c.level {
            Level::Ok => " OK ",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Fail => "FAIL",
        };
        println!("  [{tag}] {}: {}", c.title, c.detail);
    }
    if let Some(s) = &r.speed {
        println!(
            "\n  Model load from an SSD: about {} (a USB stick can be many times slower).",
            human_secs(s.load_secs)
        );
    }
    println!();
}

fn show_hw(hw: &Hardware) {
    println!("OS        : {} {}", hw.os, hw.arch);
    println!(
        "CPU       : {} ({} cores, {} threads)",
        hw.cpu, hw.physical_cores, hw.logical_cores
    );
    println!(
        "RAM       : {} total, {} free",
        human_bytes(hw.ram_total),
        human_bytes(hw.ram_available)
    );
    println!("RAM speed : about {:.0} GB/s measured", hw.ram_bandwidth_gbs);
    let (on_gpu, total) = capacity(hw);
    println!(
        "Can run   : files up to about {} fully on the GPU, {} at all",
        human_bytes(on_gpu),
        human_bytes(total)
    );
    if hw.gpus.is_empty() {
        println!("GPU       : none detected");
    }
    for g in &hw.gpus {
        println!(
            "GPU       : {} - {} ({}){}",
            g.name,
            human_bytes(g.vram_total),
            if g.unified { "shared with system RAM" } else { "VRAM" },
            if g.usable {
                ""
            } else {
                " [not counted: integrated or unsupported]"
            }
        );
    }
    if let Some(d) = hw.disk_free {
        println!("Disk free : {}", human_bytes(d));
    }
}

fn variant_report(
    detail: &ModelDetail,
    index: usize,
    header: Option<&GgufInfo>,
    hw: &Hardware,
    s: &Settings,
    load: &Workload,
) -> Report {
    let v = &detail.variants[index];
    let mut r = analyze(
        &Model {
            file_name: &v.files[0].name,
            size: v.size,
            gguf: header,
        },
        hw,
        s,
        load,
    );
    if v.parts_missing {
        r.verdict = aipendrive_core::analyze::Verdict::WontRun;
        r.checks.push(aipendrive_core::analyze::Check {
            level: Level::Fail,
            title: "Split file".into(),
            detail: "The repository is missing parts of this split model.".into(),
        });
    }
    r
}

/// All quantizations share one architecture, so one header is enough.
fn header_for(client: &Client, detail: &ModelDetail) -> Option<GgufInfo> {
    let v = detail.variants.iter().find(|v| v.role == Role::Model)?;
    match client.remote_gguf(&detail.summary.id, &v.files[0].name) {
        Ok(h) => Some(h),
        Err(e) => {
            eprintln!("warning: could not read the model header: {e:#}");
            None
        }
    }
}

fn progress_printer() -> impl FnMut(u64, u64) -> bool {
    let mut last = std::time::Instant::now();
    move |done, total| {
        if last.elapsed().as_millis() > 300 || done == total {
            last = std::time::Instant::now();
            let pct = if total > 0 {
                done as f64 * 100.0 / total as f64
            } else {
                0.0
            };
            eprint!("\r  {} / {} ({pct:.1}%)   ", human_bytes(done), human_bytes(total));
            std::io::stderr().flush().ok();
        }
        true
    }
}

fn main() {
    if let Err(e) = real_main() {
        eprintln!("\nERROR: {e:#}");
        std::process::exit(1);
    }
}

fn real_main() -> Result<()> {
    let cli = Cli::parse();
    let root = config::find_root();
    let mut cfg = Config::load(&root)?;
    let detect = || Hardware::detect(&root, true);
    let workload = |cfg: &Config, prompt, reply| Workload {
        prompt_tokens: prompt,
        reply_tokens: reply,
        calibration: cfg.calibration,
    };

    match cli.command {
        Cmd::Setup => {
            Config::init(&root)?;
            println!("Project ready in {}", root.display());
            match cfg.find_runtime(&root) {
                Some(r) => println!("Runtime: {}", r.display()),
                None => {
                    println!("No runtime yet. Run `aipendrive runtime`, or put llamafile / llama-server in server/.")
                }
            }
        }
        Cmd::Hw => show_hw(&detect()),
        Cmd::Search {
            query,
            all,
            sort,
            limit,
            pages,
        } => {
            let client = Client::new();
            let mut page: Option<String> = None;
            println!("{:<70} {:>11} {:>7}  NOTES", "MODEL", "DOWNLOADS", "LIKES");
            for _ in 0..pages.max(1) {
                let (list, next) = client.search(&query.join(" "), !all, &sort, limit, page.as_deref())?;
                for m in list {
                    let mut notes = vec![];
                    if !m.is_gguf {
                        notes.push("not GGUF: won't run directly");
                    }
                    if m.gated {
                        notes.push("gated: needs HF_TOKEN");
                    }
                    println!("{:<70} {:>11} {:>7}  {}", m.id, m.downloads, m.likes, notes.join(", "));
                }
                page = next;
                if page.is_none() {
                    break;
                }
            }
            println!("\nNext: aipendrive inspect <MODEL>");
        }
        Cmd::Inspect { repo, tuning, what_if } => {
            let client = Client::new();
            let detail = client.model(&repo)?;
            let hw = apply(detect(), &what_if);
            let s = tuning.settings(&cfg, Some(&hw))?;
            println!(
                "{}  ({} downloads, {} likes)",
                detail.summary.id, detail.summary.downloads, detail.summary.likes
            );
            if let Some(a) = &detail.architecture {
                println!("architecture: {a}");
            }
            if let Some(l) = &detail.license {
                println!("license: {l}");
            }
            if detail.summary.gated {
                println!("This model is gated: accept its terms on huggingface.co and set HF_TOKEN.");
            }
            if detail.variants.is_empty() {
                println!(
                    "\nWILL NOT RUN: no GGUF files here{}. Search for \"{} GGUF\" to find a conversion.",
                    if detail.safetensors {
                        " (only safetensors weights)"
                    } else {
                        ""
                    },
                    detail.summary.id.rsplit('/').next().unwrap_or_default()
                );
                return Ok(());
            }
            let header = header_for(&client, &detail);
            println!(
                "\n{:<10} {:>10}  {:<32} {:>13}  FILE",
                "QUANT", "SIZE", "ON THIS MACHINE", "TOKENS/S"
            );
            let mut summary = vec![];
            for (i, v) in detail.variants.iter().enumerate() {
                let r = variant_report(&detail, i, header.as_ref(), &hw, &s, &workload(&cfg, 500, 400));
                let tps = r
                    .speed
                    .as_ref()
                    .map(|s| tps_range(s.generate_tps.low, s.generate_tps.high))
                    .unwrap_or_else(|| "-".into());
                summary.push((v.size, r.verdict));
                let verdict = if v.role == Role::Model {
                    r.verdict.label().to_string()
                } else {
                    format!("helper: {}", v.role.label())
                };
                println!(
                    "{:<10} {:>10}  {:<32} {:>13}  {}",
                    v.quant,
                    human_bytes(v.size),
                    verdict,
                    tps,
                    v.files[0].name
                );
            }
            match recommend(&summary) {
                Some(i) => println!("\nRecommended here: {}", detail.variants[i].files[0].name),
                None => println!("\nNo chat model here runs on this computer. Try one with fewer parameters."),
            }
            println!("Why: aipendrive check {} <FILE>", detail.summary.id);
        }
        Cmd::Check {
            model,
            file,
            prompt,
            reply,
            tuning,
            what_if,
        } => {
            let hw = apply(detect(), &what_if);
            let s = tuning.settings(&cfg, Some(&hw))?;
            let load = workload(&cfg, prompt, reply);
            let model = match model {
                Some(m) => m,
                None => {
                    let p = tuning
                        .profile
                        .as_ref()
                        .context("give a model, a repository, or --profile")?;
                    root.join(&cfg.profiles[p].model).display().to_string()
                }
            };
            let path = Path::new(&model);
            if file.is_none() && path.is_file() {
                let m = library::describe(path).context("cannot read model")?;
                let header = gguf::read_file(&m.path).map_err(|e| eprintln!("warning: {e:#}")).ok();
                let name = m.path.file_name().unwrap_or_default().to_string_lossy();
                println!("{name}  ({})", human_bytes(m.size));
                if m.parts_found != m.parts_total {
                    bail!(
                        "WILL NOT RUN: only {} of {} split parts are present",
                        m.parts_found,
                        m.parts_total
                    );
                }
                print_report(&analyze(
                    &Model {
                        file_name: &name,
                        size: m.size,
                        gguf: header.as_ref(),
                    },
                    &hw,
                    &s,
                    &load,
                ));
            } else {
                // A profile whose model is not downloaded yet is checked online.
                let (repo, file) = match (file, &tuning.profile) {
                    (Some(f), _) => (model, f),
                    (None, Some(p)) if cfg.profiles[p].repo.is_some() => {
                        let pr = &cfg.profiles[p];
                        let f = Path::new(&pr.model)
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        (pr.repo.clone().unwrap_or_default(), f)
                    }
                    _ => bail!("{model} is not a file. To check online: aipendrive check <repo> <file>"),
                };
                let client = Client::new();
                let detail = client.model(&repo)?;
                let i = find_variant(&detail, &file)?;
                let header = client
                    .remote_gguf(&detail.summary.id, &detail.variants[i].files[0].name)
                    .map_err(|e| eprintln!("warning: {e:#}"))
                    .ok();
                let v = &detail.variants[i];
                println!("{} / {}  ({})", detail.summary.id, v.label, human_bytes(v.size));
                if let Some(free) = hw.disk_free {
                    if free < v.size {
                        println!(
                            "  [FAIL] Disk: download needs {}, only {} free.",
                            human_bytes(v.size),
                            human_bytes(free)
                        );
                    }
                }
                print_report(&variant_report(&detail, i, header.as_ref(), &hw, &s, &load));
            }
        }
        Cmd::Download { repo, file, dir } => {
            let client = Client::new();
            let detail = client.model(&repo)?;
            let v = &detail.variants[find_variant(&detail, &file)?];
            if v.parts_missing {
                bail!("the repository is missing parts of this split model");
            }
            let dir = match dir {
                Some(d) => d,
                None => safe_join(
                    &cfg.models_path(&root),
                    detail.summary.id.rsplit('/').next().unwrap_or("model"),
                )?,
            };
            for f in &v.files {
                eprintln!("{}", f.name);
                let path = client.download(&detail.summary.id, f, &dir, &mut progress_printer())?;
                eprintln!("\n  saved {}", path.display());
            }
        }
        Cmd::List => {
            let found = library::scan(&cfg.models_path(&root));
            if found.is_empty() {
                println!(
                    "No models in {}. Try `aipendrive search qwen`.",
                    cfg.models_path(&root).display()
                );
            }
            for m in found {
                let missing = if m.parts_found != m.parts_total {
                    "  [INCOMPLETE]"
                } else {
                    ""
                };
                println!("{:>10}  {}{missing}", human_bytes(m.size), m.path.display());
            }
        }
        Cmd::Templates { model } => match model {
            None => {
                for t in TEMPLATES {
                    println!("{:<12} {:<18} {}", t.id, t.name, t.about);
                }
                println!("\nUse one with: aipendrive run <model> --template <id>");
            }
            Some(path) => {
                let hw = detect();
                let s = Tuning::parse_defaults().settings(&cfg, Some(&hw))?;
                let m = library::describe(&path).context("cannot read model")?;
                let header = gguf::read_file(&m.path).ok();
                let name = m.path.file_name().unwrap_or_default().to_string_lossy();
                let model = Model {
                    file_name: &name,
                    size: m.size,
                    gguf: header.as_ref(),
                };
                for o in templates::evaluate(&model, &hw, &s, &workload(&cfg, 500, 400)) {
                    let result = match &o.settings {
                        Some(s) if o.report.suggested.is_some() => {
                            format!("fits after adjusting (context {})", s.ctx)
                        }
                        Some(s) => format!("{} (context {})", o.report.verdict.label(), s.ctx),
                        None => o.report.verdict.label().to_string(),
                    };
                    println!("{:<12} {result}", o.template.id);
                }
            }
        },
        Cmd::Profiles => {
            for (name, p) in &cfg.profiles {
                let s = &p.settings;
                println!("{name:<8} {}\n         model {}\n         ctx {} predict {} ngl {} threads {} batch {} KV {}/{} tools {}",
                    p.description, p.model, s.ctx, s.predict, s.gpu_layers, s.threads, s.batch, s.cache_k, s.cache_v,
                    if s.tools.is_empty() { "off" } else { &s.tools });
                if let Some(r) = &p.repo {
                    let file = Path::new(&p.model).file_name().unwrap_or_default().to_string_lossy();
                    let dir = Path::new(&p.model).parent().unwrap_or(Path::new("models"));
                    println!("         get: aipendrive download {r} {file} --dir {}", dir.display());
                }
            }
        }
        Cmd::Run {
            model,
            tuning,
            runtime,
            dry_run,
            no_browser,
            force,
        } => {
            if model.is_none() && tuning.profile.is_none() {
                bail!("give a model file or --profile (4gb, 6gb, 8gb, no_gpu)");
            }
            let hw = detect();
            let mut s = tuning.settings(&cfg, Some(&hw))?;
            let model = match model {
                Some(m) => m,
                None => library::locate(
                    &root.join(&cfg.profiles[tuning.profile.as_ref().context("no profile")?].model),
                    &cfg.models_path(&root),
                ),
            };
            let runtime = match runtime.or_else(|| cfg.find_runtime(&root)) {
                Some(r) => r,
                None if dry_run => root
                    .join("server")
                    .join(format!("llamafile-{}.exe", config::RUNTIME_VERSION)),
                None => bail!("no runtime found. Run `aipendrive runtime` (see server/instructions.txt)"),
            };
            if dry_run {
                launch::check_safety(&s)?;
                let args = launch::build_args(&runtime, &model, &s);
                println!("{} {}", runtime.display(), args.join(" "));
                return Ok(());
            }
            if !model.is_file() {
                bail!("model not found: {} (see `aipendrive profiles`)", model.display());
            }
            if let Some(m) = library::describe(&model) {
                let header = gguf::read_file(&m.path).ok();
                let name = m.path.file_name().unwrap_or_default().to_string_lossy();
                let report = analyze(
                    &Model {
                        file_name: &name,
                        size: m.size,
                        gguf: header.as_ref(),
                    },
                    &hw,
                    &s,
                    &workload(&cfg, 500, 400),
                );
                print_report(&report);
                if let Some(n) = report.auto_gpu_layers {
                    s.gpu_layers = n;
                }
                if matches!(report.verdict, Verdict::WontRun | Verdict::NotAModel) && !force {
                    bail!("not starting; use --force to try anyway");
                }
            }
            println!("============================================================================");
            println!("LOCAL LLM SERVER STARTING");
            println!("Model      : {}", model.display());
            println!("Runtime    : {}", runtime.display());
            println!("Server URL : {}/", launch::base_url(&s));
            println!("Context    : {} tokens, max reply {}", s.ctx, s.predict);
            println!("Agent tools: {}", if s.tools.is_empty() { "off" } else { &s.tools });
            if !s.tools.is_empty() {
                println!("WARNING    : tools let the model read, write and run commands on this computer.");
            }
            println!("Press Ctrl+C to stop the server.");
            println!("============================================================================");
            let mut child = launch::spawn(&runtime, &model, &s, None)?;
            if !no_browser {
                let s = s.clone();
                // Ends with the process: main exits once the server does.
                std::thread::spawn(move || launch::open_when_ready(&s, || true));
            }
            let code = child.wait()?;
            println!("\nServer stopped.");
            if !code.success() {
                bail!("runtime exited with {code}");
            }
        }
        Cmd::Status {
            host,
            port,
            refresh,
            once,
        } => {
            let s = Settings {
                host,
                port,
                ..Settings::default()
            };
            dashboard::run(&launch::base_url(&s), refresh.max(1), once)?;
        }
        Cmd::Bench { model, tuning } => {
            let hw = detect();
            let s = tuning.settings(&cfg, Some(&hw))?;
            let m = library::describe(&model).context("cannot read model")?;
            if m.size < GIB / 2 {
                bail!("models under 500 MB are too small to calibrate from; use a real one");
            }
            let header = gguf::read_file(&m.path)?;
            let name = m.path.file_name().unwrap_or_default().to_string_lossy();
            let report = analyze(
                &Model {
                    file_name: &name,
                    size: m.size,
                    gguf: Some(&header),
                },
                &hw,
                &s,
                &Workload::default(),
            );
            let predicted = report.speed.context("no estimate for this model")?.generate_tps.mid();
            println!("Asking the server for a short reply...");
            let prompt = [(
                "user".to_string(),
                "Explain how a bicycle works, in detail.".to_string(),
            )];
            let stats = status::chat(&launch::base_url(&s), &prompt, 0.7, 200, &mut |_| true)?;
            let measured = stats.generate_tps.context("the server did not report timings")?;
            cfg.calibration = Some((measured / predicted).clamp(0.1, 10.0));
            cfg.save(&root)?;
            println!(
                "Predicted {predicted:.1} tok/s, measured {measured:.1} tok/s. Saved calibration to {}.",
                config::CONFIG_FILE
            );
        }
        Cmd::Explain { log } => {
            let bytes = std::fs::read(&log).with_context(|| format!("cannot read {}", log.display()))?;
            match diagnose::diagnose(&String::from_utf8_lossy(&bytes)) {
                Some(d) => println!("Why: {}\nWhat to do: {}", d.cause, d.fix),
                None => println!("No known failure found in this log."),
            }
        }
        Cmd::Runtime => {
            println!("Downloading {}", launch::runtime_url());
            let p = launch::install_runtime(&root, &mut progress_printer())?;
            println!("\nRuntime ready: {}", p.display());
        }
    }
    Ok(())
}

/// Match an exact file name, the split label, or a quantization tag.
fn find_variant(d: &ModelDetail, wanted: &str) -> Result<usize> {
    d.variants
        .iter()
        .position(|v| v.label == wanted || v.files.iter().any(|f| f.name == wanted))
        .or_else(|| {
            d.variants
                .iter()
                .position(|v| v.role == Role::Model && v.quant.eq_ignore_ascii_case(wanted))
        })
        .with_context(|| format!("no GGUF file or quantization {wanted:?} in {}", d.summary.id))
}
