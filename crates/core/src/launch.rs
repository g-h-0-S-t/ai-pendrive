//! Building the runtime command line, starting it and opening the browser.

use crate::config::{Settings, RUNTIME_VERSION};
use anyhow::{bail, Context, Result};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub fn is_llama_server(runtime: &Path) -> bool {
    runtime
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("llama-server"))
}

/// Same flags, same order as the original launchers.
pub fn build_args(runtime: &Path, model: &Path, s: &Settings) -> Vec<String> {
    let mut a: Vec<String> = vec![];
    if !is_llama_server(runtime) {
        a.push("--server".into());
    }
    let mut pair = |flag: &str, value: String| {
        a.push(flag.into());
        a.push(value);
    };
    pair("-m", model.display().to_string());
    pair("--host", s.host.clone());
    pair("--port", s.port.to_string());
    if s.jinja {
        a.push("--jinja".into());
    }
    let predict = if s.ctx > 0 && s.predict > s.ctx as i64 {
        s.ctx as i64
    } else {
        s.predict
    };
    for (flag, value) in [
        ("-c", s.ctx.to_string()),
        ("-n", predict.to_string()),
        ("-np", s.parallel.to_string()),
        ("-ngl", s.gpu_layers.to_string()),
        ("-t", s.threads.to_string()),
        ("--flash-attn", s.flash_attn.clone()),
        ("--cache-type-k", s.cache_k.clone()),
        ("--cache-type-v", s.cache_v.clone()),
        ("--batch-size", s.batch.to_string()),
        ("--ubatch-size", s.ubatch.to_string()),
    ] {
        a.push(flag.into());
        a.push(value);
    }
    if s.metrics {
        a.push("--metrics".into());
    }
    if s.no_mmap {
        a.push("--no-mmap".into());
    }
    if !s.tools.is_empty() {
        a.push("--tools".into());
        a.push(s.tools.clone());
    }
    a.extend(s.extra_args.iter().cloned());
    a
}

fn is_local(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// Agent tools can run shell commands, so they never face a network.
pub fn check_safety(s: &Settings) -> Result<()> {
    let tools = !s.tools.is_empty() || s.extra_args.iter().any(|a| a.starts_with("--tools"));
    let host_override = s.extra_args.iter().any(|a| a.starts_with("--host"));
    if tools && (!is_local(&s.host) || host_override) {
        bail!("refusing to start: agent tools (which can run shell commands) with a non-local host would let others on the network control this computer. Turn tools off or use 127.0.0.1.");
    }
    Ok(())
}

pub fn base_url(s: &Settings) -> String {
    let host = match s.host.as_str() {
        "0.0.0.0" => "127.0.0.1".to_string(),
        "::" => "[::1]".to_string(),
        h if h.contains(':') => format!("[{h}]"),
        h => h.to_string(),
    };
    format!("http://{host}:{}", s.port)
}

fn command(runtime: &Path, args: &[String]) -> Command {
    // llamafile is an "actually portable executable": on Linux/macOS it may
    // need to be started through sh when the kernel cannot run it directly.
    let ape = !cfg!(windows) && {
        let mut magic = [0u8; 2];
        std::fs::File::open(runtime)
            .and_then(|mut f| f.read_exact(&mut magic))
            .is_ok()
            && &magic == b"MZ"
    };
    let mut c = if ape {
        let mut c = Command::new("sh");
        c.arg(runtime);
        c
    } else {
        Command::new(runtime)
    };
    c.args(args);
    c
}

pub fn spawn(runtime: &Path, model: &Path, s: &Settings, log: Option<&Path>) -> Result<Child> {
    check_safety(s)?;
    if !runtime.is_file() {
        bail!("runtime not found: {}", runtime.display());
    }
    if !model.is_file() {
        bail!("model not found: {}", model.display());
    }
    if std::net::TcpListener::bind((s.host.as_str(), s.port)).is_err() {
        bail!(
            "cannot use {}:{} (is another server already running there?)",
            s.host,
            s.port
        );
    }
    let mut c = command(runtime, &build_args(runtime, model, s));
    if let Some(log) = log {
        let file = std::fs::File::create(log)?;
        c.stdout(file.try_clone()?).stderr(file).stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
    }
    c.spawn()
        .with_context(|| format!("could not start {}", runtime.display()))
}

pub fn healthy(base: &str) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(2)))
        .proxy(None)
        .build()
        .into();
    agent.get(&format!("{base}/health")).call().is_ok()
}

/// Wait until the server answers, then open the browser. Stops early when
/// `keep_waiting` returns false (for example, the server process exited).
pub fn open_when_ready(s: &Settings, keep_waiting: impl Fn() -> bool) -> bool {
    let base = base_url(s);
    let deadline = Instant::now() + Duration::from_secs(s.browser_timeout_minutes * 60);
    while Instant::now() < deadline && keep_waiting() {
        if healthy(&base) {
            return open::that(format!("{base}/")).is_ok();
        }
        std::thread::sleep(Duration::from_millis(750));
    }
    false
}

pub fn runtime_url() -> String {
    format!("https://github.com/mozilla-ai/llamafile/releases/download/{RUNTIME_VERSION}/llamafile-{RUNTIME_VERSION}")
}

/// Fetch the official llamafile release into `server/`.
pub fn install_runtime(root: &Path, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<PathBuf> {
    let name = if cfg!(windows) {
        format!("llamafile-{RUNTIME_VERSION}.exe")
    } else {
        format!("llamafile-{RUNTIME_VERSION}")
    };
    let dir = root.join("server");
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(name);
    if dest.is_file() {
        return Ok(dest);
    }
    let part = dest.with_extension("part");
    let res = ureq::get(&runtime_url()).call().context("download failed")?;
    let total = res.body().content_length().unwrap_or(0);
    let mut body = res.into_body().into_reader();
    let mut out = std::fs::File::create(&part)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0;
    loop {
        let n = body.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        done += n as u64;
        if !progress(done, total) {
            bail!("cancelled");
        }
    }
    if total > 0 && done != total {
        bail!("incomplete download");
    }
    drop(out);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&part, &dest)?;
    Ok(dest)
}
