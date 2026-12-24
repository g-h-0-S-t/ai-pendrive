//! Will this model run here, why or why not, and how fast?
//!
//! Every figure is an estimate built from file sizes, the model's own GGUF
//! header and this machine's memory sizes and bandwidth. `bench` measures the
//! real speed and calibrates later estimates.

use crate::config::Settings;
use crate::gguf::GgufInfo;
use crate::hardware::{Hardware, Vendor};
use crate::roles::{role_of, Role};
use crate::util::{human_bytes, human_secs, tps_range, GIB, MIB};

/// Prompt tokens the bundled llamafile 0.10.5 web UI sends on every request,
/// as measured by this project on the CPU-only profile.
pub const WEB_UI_PROMPT_TOKENS: u64 = 19_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Ok,
    Info,
    Warn,
    Fail,
}

#[derive(Debug, Clone)]
pub struct Check {
    pub level: Level,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Excellent,
    Good,
    Usable,
    Slow,
    /// Runs only after changing settings (see `suggested`).
    NeedsChanges,
    WontRun,
    /// A helper file, not something to chat with.
    NotAModel,
    Unknown,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Excellent => "RUNS VERY WELL",
            Verdict::Good => "RUNS WELL",
            Verdict::Usable => "RUNS, MODERATE SPEED",
            Verdict::Slow => "RUNS, BUT SLOWLY",
            Verdict::NeedsChanges => "WILL FAIL AS SET - ONE-CLICK FIX",
            Verdict::NotAModel => "HELPER FILE - NOT A CHAT MODEL",
            Verdict::WontRun => "WILL NOT RUN",
            Verdict::Unknown => "CANNOT TELL",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Range {
    pub low: f64,
    pub high: f64,
}

impl Range {
    pub fn mid(self) -> f64 {
        (self.low * self.high).sqrt()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Memory {
    pub weights: u64,
    pub kv_cache: u64,
    pub buffers: u64,
    pub vram_needed: u64,
    pub vram_usable: u64,
    pub ram_needed: u64,
    pub ram_usable: u64,
}

#[derive(Debug, Clone)]
pub struct Speed {
    pub generate_tps: Range,
    pub prompt_tps: Range,
    pub load_secs: f64,
    /// First message of a session (includes reading the whole system prompt).
    pub first_reply_secs: Range,
    /// Later messages, with the system prompt already cached.
    pub later_reply_secs: Range,
}

/// One setting that must change, and why.
#[derive(Debug, Clone)]
pub struct Change {
    pub setting: &'static str,
    pub from: String,
    pub to: String,
    pub why: &'static str,
}

#[derive(Debug, Clone)]
pub struct Report {
    pub verdict: Verdict,
    /// One or two plain sentences: will it run, and what decides that.
    pub headline: String,
    pub changes: Vec<Change>,
    /// GPU layers to use when the request said "as many as fit" (999).
    pub auto_gpu_layers: Option<u32>,
    pub checks: Vec<Check>,
    pub memory: Memory,
    pub gpu_layers: u32,
    pub total_layers: u32,
    pub speed: Option<Speed>,
    /// Settings that are expected to work, when they differ from the request.
    pub suggested: Option<Settings>,
}

impl Report {
    /// The settings to start with: the request, adjusted where needed.
    pub fn ready_settings(&self, requested: &Settings) -> Settings {
        let mut s = self.suggested.clone().unwrap_or_else(|| requested.clone());
        if let (None, Some(n)) = (&self.suggested, self.auto_gpu_layers) {
            s.gpu_layers = n;
        }
        s
    }
}

#[derive(Debug, Clone)]
pub struct Model<'a> {
    pub file_name: &'a str,
    pub size: u64,
    pub gguf: Option<&'a GgufInfo>,
}

#[derive(Debug, Clone, Copy)]
pub struct Workload {
    pub prompt_tokens: u64,
    pub reply_tokens: u64,
    pub calibration: Option<f64>,
}

impl Default for Workload {
    fn default() -> Self {
        Workload {
            prompt_tokens: 500,
            reply_tokens: 400,
            calibration: None,
        }
    }
}

/// Architectures llama.cpp has long supported. Anything else is flagged, not
/// rejected, because newer runtimes add more.
const KNOWN_ARCHS: &[&str] = &[
    "llama",
    "llama4",
    "qwen",
    "qwen2",
    "qwen2moe",
    "qwen2vl",
    "qwen3",
    "qwen3moe",
    "qwen3next",
    "qwen3vl",
    "qwen3vlmoe",
    "qwen35",
    "qwen35moe",
    "gemma",
    "gemma2",
    "gemma3",
    "gemma3n",
    "gemma4",
    "phi2",
    "phi3",
    "mistral3",
    "mistral4",
    "mixtral",
    "falcon",
    "falcon-h1",
    "gpt2",
    "gptj",
    "gptneox",
    "gpt-oss",
    "mpt",
    "starcoder",
    "starcoder2",
    "stablelm",
    "olmo",
    "olmo2",
    "olmoe",
    "deepseek",
    "deepseek2",
    "deepseek32",
    "command-r",
    "cohere2",
    "glm4",
    "glm4moe",
    "chatglm",
    "granite",
    "granitemoe",
    "granitehybrid",
    "nemotron",
    "nemotron_h",
    "exaone",
    "exaone4",
    "internlm2",
    "minicpm",
    "minicpm3",
    "smollm3",
    "lfm2",
    "mamba",
    "mamba2",
    "rwkv7",
    "jamba",
    "hunyuan-dense",
    "hunyuan-moe",
    "ernie4_5",
    "kimi-k2",
    "minimax-m2",
    "laguna",
];
const EMBEDDING_ARCHS: &[&str] = &["bert", "nomic-bert", "jina-bert-v2", "t5encoder", "modern-bert"];

fn cache_bytes(kind: &str) -> f64 {
    match kind {
        "f32" => 4.0,
        "f16" | "bf16" => 2.0,
        "q8_0" => 34.0 / 32.0,
        "q5_0" | "q5_1" => 22.0 / 32.0,
        "q4_0" => 18.0 / 32.0,
        "q4_1" => 20.0 / 32.0,
        _ => 2.0,
    }
}

pub fn kv_cache_bytes(g: &GgufInfo, ctx: u64, k: &str, v: &str) -> u64 {
    let per_token: f64 = g
        .head_count_kv
        .iter()
        .map(|&h| h as f64 * (g.key_length as f64 * cache_bytes(k) + g.value_length as f64 * cache_bytes(v)))
        .sum();
    (per_token * ctx as f64) as u64
}

struct Fit {
    mem: Memory,
    layers_gpu: u32,
    layers_total: u32,
    gpu_fraction: f64,
    /// Fits at all on this machine.
    fits: bool,
    /// The requested `-ngl` would overflow VRAM.
    overflow: bool,
    fits_right_now: bool,
}

fn fit(model: &Model, g: &GgufInfo, hw: &Hardware, s: &Settings) -> Fit {
    let ctx = effective_ctx(g, s);
    let weights = model.size;
    let kv = kv_cache_bytes(g, ctx, &s.cache_k, &s.cache_v);
    let buffers = 300 * MIB + s.ubatch as u64 * g.embedding_length * 4 * 40;
    let layers_total = g.block_count.max(1);
    let gpu = hw.best_gpu();
    let unified = gpu.is_some_and(|g| g.unified);

    let os_reserve = match hw.os.as_str() {
        "windows" => 2 * GIB,
        _ => 3 * GIB / 2,
    };
    let ram_usable = hw.ram_total.saturating_sub(os_reserve.min(hw.ram_total / 4));
    let vram_usable = gpu
        .map(|g| g.vram_total.saturating_sub(g.vram_used.max(300 * MIB)))
        .unwrap_or(0);

    let want = if gpu.is_some() {
        s.gpu_layers.min(layers_total)
    } else {
        0
    };
    let per_layer = (weights as f64 * 0.95 + kv as f64) / layers_total as f64;
    let room = vram_usable.saturating_sub(buffers) as f64;
    let output = weights as f64 * 0.05;
    let can = if per_layer * layers_total as f64 + output <= room {
        layers_total
    } else {
        ((room / per_layer) as u32).min(layers_total.saturating_sub(1))
    };
    let layers_gpu = want.min(can);
    let gpu_fraction = if layers_gpu == layers_total {
        1.0
    } else {
        0.95 * layers_gpu as f64 / layers_total as f64
    };
    let on_gpu_weights = (weights as f64 * gpu_fraction) as u64;
    let on_gpu_kv = (kv as f64 * layers_gpu as f64 / layers_total as f64) as u64;
    let vram_needed = if layers_gpu > 0 {
        on_gpu_weights + on_gpu_kv + buffers
    } else {
        0
    };
    let ram_needed =
        (weights - on_gpu_weights) + (kv - on_gpu_kv) + if layers_gpu < layers_total { buffers } else { 200 * MIB };
    let system = if unified { ram_needed + vram_needed } else { ram_needed };
    Fit {
        fits: system <= ram_usable,
        fits_right_now: system <= hw.ram_available,
        overflow: want > can,
        layers_gpu,
        layers_total,
        gpu_fraction,
        mem: Memory {
            weights,
            kv_cache: kv,
            buffers,
            vram_needed,
            vram_usable,
            ram_needed,
            ram_usable,
        },
    }
}

fn effective_ctx(g: &GgufInfo, s: &Settings) -> u64 {
    if s.ctx == 0 {
        g.context_length
    } else {
        s.ctx
    }
}

fn speed(model: &Model, g: &GgufInfo, hw: &Hardware, s: &Settings, f: &Fit, load: &Workload) -> Speed {
    // Generating one token reads (nearly) every active weight once, so speed
    // is memory bandwidth divided by the bytes read.
    let active = if g.expert_count > 0 && g.expert_used_count > 0 {
        let used = g.expert_used_count as f64 / g.expert_count as f64;
        model.size as f64 * (0.15 + 0.85 * used.min(1.0))
    } else {
        model.size as f64
    };
    let gpu_bw = hw.best_gpu().map(|g| g.bandwidth_gbs).unwrap_or(1.0) * 1e9;
    let thread_factor = (s.threads as f64 / hw.physical_cores.max(1) as f64)
        .clamp(0.25, 1.0)
        .sqrt();
    let cpu_bw = hw.ram_bandwidth_gbs * 1e9 * thread_factor;
    let rate = |eff_gpu: f64, eff_cpu: f64, overhead: f64| {
        let t = overhead
            + active * f.gpu_fraction / (gpu_bw * eff_gpu)
            + active * (1.0 - f.gpu_fraction) / (cpu_bw * eff_cpu);
        load.calibration.unwrap_or(1.0) / t
    };
    let on_gpu = f.gpu_fraction >= 0.999;
    let overhead = if f.layers_gpu > 0 { 0.004 } else { 0.002 };
    let mut gen = Range {
        low: rate(0.45, 0.5, overhead * 1.5),
        high: rate(0.7, 0.8, overhead * 0.6),
    };
    if load.calibration.is_some() {
        gen = Range {
            low: rate(0.57, 0.63, overhead) * 0.85,
            high: rate(0.57, 0.63, overhead) * 1.15,
        };
    }
    // Prompt reading is batched and compute-bound, much faster on a GPU.
    let (a, b) = if on_gpu {
        (5.0, 14.0)
    } else if f.layers_gpu > 0 {
        (2.0, 6.0)
    } else {
        (1.3, 3.0)
    };
    let prompt = Range {
        low: gen.low * a,
        high: gen.high * b,
    };
    let system = if s.tools.is_empty() { 1000 } else { WEB_UI_PROMPT_TOKENS };
    let reply = if s.predict > 0 {
        load.reply_tokens.min(s.predict as u64)
    } else {
        load.reply_tokens
    };
    let time = |prompt_tokens: u64| Range {
        low: prompt_tokens as f64 / prompt.high + reply as f64 / gen.high,
        high: prompt_tokens as f64 / prompt.low + reply as f64 / gen.low,
    };
    // Loading from a slow stick dominates; assume an ordinary SSD (~500 MB/s).
    Speed {
        generate_tps: gen,
        prompt_tps: prompt,
        load_secs: 2.0 + model.size as f64 / 500e6,
        first_reply_secs: time(load.prompt_tokens + system),
        later_reply_secs: time(load.prompt_tokens),
    }
}

/// Largest context (with progressively smaller KV types) that fits.
fn suggest(model: &Model, g: &GgufInfo, hw: &Hardware, s: &Settings) -> Option<Settings> {
    let mut contexts: Vec<u64> = vec![
        262_144, 196_608, 131_072, 98_304, 65_536, 32_768, 16_384, 8192, 4096, 2048,
    ];
    contexts.retain(|&c| c <= effective_ctx(g, s) && (g.context_length == 0 || c <= g.context_length));
    for ctx in contexts {
        let mut t = s.clone();
        t.ctx = ctx;
        if t.predict > ctx as i64 {
            t.predict = ctx as i64;
        }
        let mut f = fit(model, g, hw, &t);
        if f.overflow && (t.cache_k != "q4_0" || t.cache_v != "q4_0") {
            let mut q = t.clone();
            q.cache_k = "q4_0".into();
            q.cache_v = "q4_0".into();
            q.flash_attn = "on".into();
            let fq = fit(model, g, hw, &q);
            if fq.layers_gpu > f.layers_gpu {
                (t, f) = (q, fq);
            }
        }
        // Prefer a smaller context over pushing layers to the CPU, but stop
        // shrinking at 32K, the smallest size the web UI reliably works with.
        if f.fits && (!f.overflow || ctx <= 32_768) {
            if f.overflow {
                t.gpu_layers = f.layers_gpu;
            }
            if t.threads as usize > hw.physical_cores {
                t.threads = hw.physical_cores as u32;
            }
            return Some(t);
        }
    }
    None
}

/// Rough largest model file that fits: (entirely on the GPU, at all).
pub fn capacity(hw: &Hardware) -> (u64, u64) {
    let reserve = if hw.os == "windows" { 2 * GIB } else { 3 * GIB / 2 };
    let ram = hw.ram_total.saturating_sub(reserve.min(hw.ram_total / 4));
    let gpu = hw.best_gpu();
    let vram = gpu.map_or(0, |g| g.vram_total.saturating_sub(g.vram_used.max(300 * MIB)));
    // Leave room for working buffers and a modest context.
    let spare = GIB;
    let total = if gpu.is_some_and(|g| g.unified) {
        ram
    } else {
        ram + vram
    };
    (vram.saturating_sub(spare), total.saturating_sub(spare))
}

/// Which chat file to suggest: the largest (best quality) that runs well,
/// else the largest that is usable, else the smallest that can run at all.
pub fn recommend(files: &[(u64, Verdict)]) -> Option<usize> {
    let largest = |wanted: &[Verdict]| {
        files
            .iter()
            .enumerate()
            .filter(|(_, f)| wanted.contains(&f.1))
            .max_by_key(|(_, f)| f.0)
            .map(|(i, _)| i)
    };
    largest(&[Verdict::Excellent, Verdict::Good])
        .or_else(|| largest(&[Verdict::Usable]))
        .or_else(|| {
            files
                .iter()
                .enumerate()
                .filter(|(_, f)| matches!(f.1, Verdict::Slow | Verdict::NeedsChanges))
                .min_by_key(|(_, f)| f.0)
                .map(|(i, _)| i)
        })
}

fn changes(from: &Settings, to: &Settings, layers: u32) -> Vec<Change> {
    let mut out = vec![];
    let mut push = |setting, a: String, b: String, why| {
        if a != b {
            out.push(Change {
                setting,
                from: a,
                to: b,
                why,
            });
        }
    };
    push("Context", from.ctx.to_string(), to.ctx.to_string(), "a smaller window needs less memory");
    push(
        "GPU layers",
        from.gpu_layers.min(layers).to_string(),
        to.gpu_layers.min(layers).to_string(),
        "only this many fit in GPU memory; the rest run on the CPU",
    );
    push("KV cache K", from.cache_k.clone(), to.cache_k.clone(), "stores the conversation more compactly");
    push("KV cache V", from.cache_v.clone(), to.cache_v.clone(), "stores the conversation more compactly");
    push("Flash Attention", from.flash_attn.clone(), to.flash_attn.clone(), "needed for a compact cache");
    push("Max reply", from.predict.to_string(), to.predict.to_string(), "cannot exceed the context");
    push("CPU threads", from.threads.to_string(), to.threads.to_string(), "match the physical cores");
    out
}

pub fn analyze(model: &Model, hw: &Hardware, s: &Settings, load: &Workload) -> Report {
    let mut checks: Vec<Check> = vec![];
    let mut add = |level, title: &str, detail: String| {
        checks.push(Check {
            level,
            title: title.into(),
            detail,
        })
    };
    let name = model.file_name.to_lowercase();
    let mut report = Report {
        verdict: Verdict::Unknown,
        headline: String::new(),
        changes: vec![],
        auto_gpu_layers: None,
        checks: vec![],
        memory: Memory {
            weights: model.size,
            ..Default::default()
        },
        gpu_layers: 0,
        total_layers: 0,
        speed: None,
        suggested: None,
    };

    if !name.ends_with(".gguf") {
        add(
            Level::Fail,
            "Format",
            "Not a GGUF file. llamafile and llama.cpp load GGUF only; look for a GGUF conversion of this model.".into(),
        );
        report.verdict = Verdict::WontRun;
        report.headline = "This file is not in the GGUF format the runtime loads. Find a GGUF version of the model.".into();
        report.checks = checks;
        return report;
    }
    let role = role_of(model.file_name, model.gguf);
    if role != Role::Model {
        report.verdict = Verdict::NotAModel;
        report.headline = format!(
            "This is a {} file. {} Pick a chat model file instead.",
            role.label(),
            role.explain()
        );
        report.checks = checks;
        return report;
    }
    let Some(g) = model.gguf.filter(|g| g.block_count > 0 && g.embedding_length > 0) else {
        add(
            Level::Warn,
            "Model details",
            "The GGUF header could not be read, so memory and speed cannot be estimated.".into(),
        );
        report.headline =
            "The file's details could not be read, so this app cannot promise whether it will run.".into();
        report.checks = checks;
        return report;
    };

    let arch = g.architecture.as_str();
    let mut unrunnable = false;
    if EMBEDDING_ARCHS.contains(&arch) {
        add(
            Level::Fail,
            "Model type",
            format!("'{arch}' is an embedding/encoder model. It cannot chat."),
        );
        unrunnable = true;
    } else if KNOWN_ARCHS.contains(&arch) {
        add(
            Level::Ok,
            "Architecture",
            format!("'{arch}' is supported by llama.cpp. Very new releases still need a recent runtime."),
        );
    } else {
        add(
            Level::Warn,
            "Architecture",
            format!(
                "'{arch}' is not in the list this app knows. It loads only if your runtime's llama.cpp is new enough."
            ),
        );
    }
    if g.has_chat_template {
        add(
            Level::Ok,
            "Chat template",
            "The model ships its own chat template.".into(),
        );
    } else {
        add(
            Level::Warn,
            "Chat template",
            "No chat template in the file (often a base model). Chat replies may be poor.".into(),
        );
    }
    match hw.avx2 {
        Some(false) => add(
            Level::Warn,
            "CPU",
            "This CPU has no AVX2; CPU inference will be far slower than estimated.".into(),
        ),
        _ => add(
            Level::Ok,
            "CPU",
            format!("{} with {} physical cores ({}).", hw.cpu, hw.physical_cores, hw.arch),
        ),
    }

    let f = fit(model, g, hw, s);
    let ctx = effective_ctx(g, s);
    if s.ctx == 0 {
        add(
            Level::Warn,
            "Context",
            format!("CTX=0 loads the model's full {ctx} tokens, which can exhaust memory. Set an explicit value."),
        );
    } else if g.context_length > 0 && s.ctx > g.context_length {
        add(
            Level::Warn,
            "Context",
            format!(
                "{} tokens requested, but the model was built for {}.",
                s.ctx, g.context_length
            ),
        );
    }
    if ctx < WEB_UI_PROMPT_TOKENS + 4000 {
        let level = if s.tools.is_empty() { Level::Info } else { Level::Warn };
        add(level, "Context vs web UI", format!("With agent tools on, the llamafile web UI was measured at about {WEB_UI_PROMPT_TOKENS} prompt tokens, so a {ctx}-token context can fail there with 'exceeds the available context size'. The app's own playground sends no such prompt."));
    }
    if s.predict > 0 && s.predict as u64 > ctx {
        add(
            Level::Info,
            "Max reply",
            "PREDICT is larger than CTX; it will be lowered to CTX.".into(),
        );
    }
    if s.cache_v.starts_with('q') && s.flash_attn == "off" {
        add(
            Level::Fail,
            "Flash Attention",
            "A quantized V cache needs Flash Attention. Turn it on or use f16.".into(),
        );
        unrunnable = true;
    }

    add(
        Level::Info,
        "Memory plan",
        format!(
            "Weights {} + KV cache {} ({ctx} tokens, {}/{}) + working buffers about {}.",
            human_bytes(f.mem.weights),
            human_bytes(f.mem.kv_cache),
            s.cache_k,
            s.cache_v,
            human_bytes(f.mem.buffers)
        ),
    );
    if g.hybrid {
        add(
            Level::Info,
            "Hybrid design",
            "This model mixes layer types, so the KV cache estimate is rougher than usual.".into(),
        );
    }

    match hw.best_gpu() {
        None => {
            let ignored: Vec<&str> = hw.gpus.iter().map(|g| g.name.as_str()).collect();
            let why = if ignored.is_empty() { "No usable GPU found".to_string() } else { format!("Not counted for offload: {}", ignored.join(", ")) };
            add(Level::Warn, "GPU", format!("{why}. The model runs entirely on the CPU from system RAM."));
        }
        Some(gpu) if s.gpu_layers == 0 => add(Level::Info, "GPU", format!("{} is present but GPU layers is 0 (CPU only).", gpu.name)),
        Some(gpu) if f.overflow => add(Level::Warn, "GPU memory", format!(
            "{} has {} free for the model. Only about {} of {} layers fit; asking for more (-ngl {}) is likely to run out of memory or spill into much slower shared memory.",
            gpu.name, human_bytes(f.mem.vram_usable), f.layers_gpu, f.layers_total, s.gpu_layers)),
        Some(gpu) if f.layers_gpu == f.layers_total => add(Level::Ok, "GPU memory", format!(
            "All {} layers fit on {}: needs {} of {} free.", f.layers_total, gpu.name, human_bytes(f.mem.vram_needed), human_bytes(f.mem.vram_usable))),
        Some(gpu) => add(Level::Info, "GPU memory", format!("{} of {} layers on {}; the rest on the CPU.", f.layers_gpu, f.layers_total, gpu.name)),
    }
    if f.layers_gpu > 0 && hw.os == "windows" && hw.best_gpu().is_some_and(|g| g.vendor != Vendor::Nvidia) {
        add(
            Level::Info,
            "GPU backend",
            "Non-NVIDIA GPUs on Windows use ROCm or Vulkan; check the startup log for 'offloaded N layers'.".into(),
        );
    }

    if !f.fits {
        add(
            Level::Fail,
            "System RAM",
            format!(
                "Needs {} of system RAM but this machine can give about {} (of {} installed).",
                human_bytes(f.mem.ram_needed),
                human_bytes(f.mem.ram_usable),
                human_bytes(hw.ram_total)
            ),
        );
    } else if !f.fits_right_now {
        add(
            Level::Warn,
            "System RAM",
            format!(
                "Needs {}; only {} is free right now. Close other programs first.",
                human_bytes(f.mem.ram_needed),
                human_bytes(hw.ram_available)
            ),
        );
    } else {
        add(
            Level::Ok,
            "System RAM",
            format!(
                "Needs {}; {} free now.",
                human_bytes(f.mem.ram_needed),
                human_bytes(hw.ram_available)
            ),
        );
    }

    report.memory = f.mem.clone();
    report.gpu_layers = f.layers_gpu;
    report.total_layers = f.layers_total;

    // Decide whether the request works as written, or what would.
    let mut works = f.fits && !f.overflow;
    // 999 means "as many layers as fit", so trimming it is not a change the
    // user needs to make. Above 32K, a smaller context is worth offering first.
    if f.fits && f.overflow && s.gpu_layers >= 999 && ctx <= 32_768 {
        report.auto_gpu_layers = Some(f.layers_gpu);
        works = true;
    }
    if !works {
        report.suggested = suggest(model, g, hw, s).filter(|t| t != s);
    }
    if unrunnable {
        report.verdict = Verdict::WontRun;
        report.headline = checks
            .iter()
            .find(|c| c.level == Level::Fail)
            .map(|c| c.detail.clone())
            .unwrap_or_default();
        report.suggested = None;
        report.checks = checks;
        return report;
    }
    let (run_settings, run_fit) = match &report.suggested {
        Some(t) => (t.clone(), fit(model, g, hw, t)),
        None => (report.ready_settings(s), fit(model, g, hw, &report.ready_settings(s))),
    };
    let gpu_free = f.mem.vram_usable;
    let everything = f.mem.weights + f.mem.kv_cache + f.mem.buffers;
    if !works && report.suggested.is_none() {
        let mut small = s.clone();
        small.ctx = 2048;
        let m = fit(model, g, hw, &small).mem;
        let need = m.weights + m.kv_cache + m.buffers;
        let unified = hw.best_gpu().is_some_and(|g| g.unified);
        let have = m.ram_usable + if unified { 0 } else { m.vram_usable };
        report.headline = format!(
            "Too big for this computer. Even with the smallest context it needs about {}, and only about {} can be used (GPU {} + RAM {}). Look for a file under about {}.",
            human_bytes(need),
            human_bytes(have),
            human_bytes(m.vram_usable),
            human_bytes(m.ram_usable),
            human_bytes(capacity(hw).1),
        );
        add(Level::Fail, "Verdict", report.headline.clone());
        report.verdict = Verdict::WontRun;
        report.checks = checks;
        return report;
    }
    report.headline = if let Some(t) = &report.suggested {
        report.changes = changes(s, t, f.layers_total);
        let why = if f.overflow {
            format!(
                "a {ctx}-token context with every layer on the GPU needs about {}, but {} of GPU memory is free",
                human_bytes(everything),
                human_bytes(gpu_free)
            )
        } else {
            format!(
                "it needs {} of RAM and only about {} can be used",
                human_bytes(f.mem.ram_needed),
                human_bytes(f.mem.ram_usable)
            )
        };
        format!(
            "With your current settings it would fail: {why}. With the {} change(s) below it runs.",
            report.changes.len()
        )
    } else if run_fit.layers_gpu == run_fit.layers_total {
        format!(
            "Runs as set. The whole model fits in GPU memory ({} of {} free), its fastest mode.",
            human_bytes(run_fit.mem.vram_needed),
            human_bytes(run_fit.mem.vram_usable)
        )
    } else if run_fit.layers_gpu > 0 {
        format!(
            "Runs. {} of {} layers go on the GPU and the rest on the CPU, which limits the speed.",
            run_fit.layers_gpu, run_fit.layers_total
        )
    } else {
        format!(
            "Runs on the CPU, using about {} of RAM. Expect modest speed.",
            human_bytes(run_fit.mem.ram_needed)
        )
    };
    if !run_fit.fits_right_now {
        report.headline += &format!(
            " Close other programs first: only {} of RAM is free now.",
            human_bytes(hw.ram_available)
        );
    }
    if !KNOWN_ARCHS.contains(&arch) {
        report.headline += &format!(
            " Not certain: the '{arch}' design is newer than this app knows, so an older runtime may refuse it."
        );
    }
    let sp = speed(model, g, hw, &run_settings, &run_fit, load);
    let tps = sp.generate_tps.mid();
    report.verdict = if !works {
        Verdict::NeedsChanges
    } else if tps >= 25.0 {
        Verdict::Excellent
    } else if tps >= 10.0 {
        Verdict::Good
    } else if tps >= 3.0 {
        Verdict::Usable
    } else {
        Verdict::Slow
    };
    add(
        if tps >= 3.0 { Level::Ok } else { Level::Warn },
        "Speed",
        format!(
            "About {} tokens/s when writing. First reply {} to {}; later replies {} to {}{}.",
            tps_range(sp.generate_tps.low, sp.generate_tps.high),
            human_secs(sp.first_reply_secs.low),
            human_secs(sp.first_reply_secs.high),
            human_secs(sp.later_reply_secs.low),
            human_secs(sp.later_reply_secs.high),
            if load.calibration.is_some() {
                " (calibrated on this machine)"
            } else {
                " (uncalibrated estimate)"
            }
        ),
    );
    add(Level::Info, "Quality", quality_note(model.file_name));
    report.speed = Some(sp);
    report.checks = checks;
    report
}

fn quality_note(file: &str) -> String {
    let u = file.rsplit('/').next().unwrap_or(file).to_uppercase();
    let note = if u.contains("F16") || u.contains("F32") {
        "Full precision: best quality, largest size."
    } else if u.contains("Q8") {
        "Q8: practically the same as full precision."
    } else if u.contains("Q6") || u.contains("Q5") {
        "Q5/Q6: very close to full precision."
    } else if u.contains("Q4") {
        "Q4: the usual balance of size and quality."
    } else if u.contains("Q3") || u.contains("Q2") || u.contains("IQ1") {
        "Q2/Q3: small and fast, with noticeably weaker answers."
    } else {
        "Quantization not recognised from the file name."
    };
    note.into()
}
