//! Project layout, launch settings and profiles. The four profiles below are
//! the original `start_*.bat` launchers, value for value.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const CONFIG_FILE: &str = "aipendrive.toml";
pub const RUNTIME_VERSION: &str = "0.10.5";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    /// Context window in tokens.
    pub ctx: u64,
    /// Max tokens per reply or tool call; -1 = until the context is full.
    pub predict: i64,
    pub parallel: u32,
    pub threads: u32,
    pub gpu_layers: u32,
    pub batch: u32,
    pub ubatch: u32,
    pub cache_k: String,
    pub cache_v: String,
    pub flash_attn: String,
    pub jinja: bool,
    pub metrics: bool,
    pub no_mmap: bool,
    /// Built-in agent tools ("all" or a comma list). Empty = disabled.
    pub tools: String,
    pub browser_timeout_minutes: u64,
    /// Passed to the runtime unchanged.
    pub extra_args: Vec<String>,
}

impl Default for Settings {
    /// Defaults for a model the user picked. 32K is the smallest context the
    /// original notes found reliable with the web UI. Tools are off.
    fn default() -> Self {
        Settings {
            host: "127.0.0.1".into(),
            port: 8080,
            ctx: 32_768,
            predict: 4096,
            parallel: 1,
            threads: 4,
            gpu_layers: 999,
            batch: 128,
            ubatch: 128,
            cache_k: "q8_0".into(),
            cache_v: "q8_0".into(),
            flash_attn: "on".into(),
            jinja: true,
            metrics: true,
            no_mmap: true,
            tools: String::new(),
            browser_timeout_minutes: 30,
            extra_args: vec![],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub description: String,
    /// Model path, relative to the project root unless absolute.
    pub model: String,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub settings: Settings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Runtime executable (llamafile or llama-server). Empty = auto-find.
    pub runtime: String,
    pub models_dir: String,
    pub profiles: BTreeMap<String, Profile>,
    /// Measured ÷ predicted generation speed, set by `bench`.
    pub calibration: Option<f64>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            runtime: String::new(),
            models_dir: "models".into(),
            profiles: builtin_profiles(),
            calibration: None,
        }
    }
}

pub fn builtin_profiles() -> BTreeMap<String, Profile> {
    let gpu = Settings {
        ctx: 262_144,
        predict: 32_768,
        threads: 8,
        gpu_layers: 999,
        cache_k: "q4_0".into(),
        cache_v: "q4_0".into(),
        tools: "all".into(),
        ..Settings::default()
    };
    let cpu = Settings {
        ctx: 32_768,
        predict: 2048,
        threads: 4,
        gpu_layers: 0,
        batch: 64,
        ubatch: 64,
        ..gpu.clone()
    };
    let make = |dir: &str, size: &str, quant: &str, desc: &str, s: &Settings| {
        let stem = format!("Qwen3.5-{size}-Uncensored-HauhauCS-Aggressive");
        Profile {
            description: desc.into(),
            model: format!("models/{dir}/{stem}-{quant}.gguf"),
            repo: Some(format!("HauhauCS/{stem}")),
            settings: s.clone(),
        }
    };
    BTreeMap::from([
        ("4gb".into(), make("4GB", "2B", "Q8_0", "Approximately 4 GB VRAM", &gpu)),
        (
            "6gb".into(),
            make("6GB", "4B", "Q4_K_M", "Approximately 6 GB VRAM", &gpu),
        ),
        (
            "8gb".into(),
            make("8GB", "9B", "Q4_K_M", "Approximately 8 GB or more VRAM", &gpu),
        ),
        (
            "no_gpu".into(),
            make("no_gpu", "2B", "Q4_K_M", "CPU only, 8 GB system RAM", &cpu),
        ),
    ])
}

/// The portable root: everything is relative to it, so any drive letter works.
pub fn find_root() -> PathBuf {
    if let Some(p) = std::env::var_os("AIPENDRIVE_ROOT") {
        return p.into();
    }
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let cwd = std::env::current_dir().ok();
    for start in [cwd.clone(), exe.clone()].into_iter().flatten() {
        for dir in start.ancestors().take(5) {
            if dir.join(CONFIG_FILE).is_file() || (dir.join("models").is_dir() && dir.join("server").is_dir()) {
                return dir.to_path_buf();
            }
        }
    }
    exe.or(cwd).unwrap_or_else(|| ".".into())
}

impl Config {
    pub fn load(root: &Path) -> Result<Config> {
        let path = root.join(CONFIG_FILE);
        if !path.exists() {
            return Ok(Config::default());
        }
        let text = std::fs::read_to_string(&path)?;
        let mut cfg: Config = toml::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
        for (name, p) in builtin_profiles() {
            cfg.profiles.entry(name).or_insert(p);
        }
        Ok(cfg)
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        std::fs::write(root.join(CONFIG_FILE), toml::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn models_path(&self, root: &Path) -> PathBuf {
        root.join(&self.models_dir)
    }

    /// Configured runtime, else whatever is in `server/`, else on PATH.
    pub fn find_runtime(&self, root: &Path) -> Option<PathBuf> {
        if !self.runtime.is_empty() {
            let p = root.join(&self.runtime);
            return p.is_file().then_some(p);
        }
        let exe = if cfg!(windows) { ".exe" } else { "" };
        let names = [
            format!("llamafile-{RUNTIME_VERSION}.exe"),
            format!("llamafile-{RUNTIME_VERSION}"),
            format!("llamafile{exe}"),
            format!("llama-server{exe}"),
        ];
        // A .exe name only makes sense on Windows, but llamafile itself is a
        // portable binary, so it is accepted everywhere as the old layout did.
        if let Some(p) = names.iter().map(|n| root.join("server").join(n)).find(|p| p.is_file()) {
            return Some(p);
        }
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .flat_map(|d| [format!("llama-server{exe}"), format!("llamafile{exe}")].map(|n| d.join(n)))
            .find(|p| p.is_file())
    }

    /// Create the folder layout and a config file if they are missing.
    pub fn init(root: &Path) -> Result<()> {
        for d in ["server", "models/4GB", "models/6GB", "models/8GB", "models/no_gpu"] {
            std::fs::create_dir_all(root.join(d))?;
        }
        if !root.join(CONFIG_FILE).exists() {
            Config::default().save(root)?;
        }
        Ok(())
    }
}
