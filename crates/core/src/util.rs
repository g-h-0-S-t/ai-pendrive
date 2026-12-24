use std::path::{Component, Path, PathBuf};

pub const GIB: u64 = 1024 * 1024 * 1024;
pub const MIB: u64 = 1024 * 1024;

pub fn human_bytes(b: u64) -> String {
    if b >= GIB {
        format!("{:.2} GB", b as f64 / GIB as f64)
    } else if b >= MIB {
        format!("{:.0} MB", b as f64 / MIB as f64)
    } else {
        format!("{} KB", b / 1024)
    }
}

pub fn human_secs(s: f64) -> String {
    if !s.is_finite() {
        "unknown".into()
    } else if s < 10.0 {
        format!("{s:.1} s")
    } else if s < 90.0 {
        format!("{s:.0} s")
    } else if s < 5400.0 {
        format!("{:.0} min", s / 60.0)
    } else {
        format!("{:.1} h", s / 3600.0)
    }
}

/// Join a path received from a server onto `base`, refusing anything that
/// could escape it (absolute paths, `..`, drive letters, backslashes).
pub fn safe_join(base: &Path, untrusted: &str) -> anyhow::Result<PathBuf> {
    if untrusted.is_empty() || untrusted.contains('\\') || untrusted.contains(':') {
        anyhow::bail!("unsafe file name: {untrusted:?}");
    }
    let p = Path::new(untrusted);
    if !p.components().all(|c| matches!(c, Component::Normal(_))) {
        anyhow::bail!("unsafe file name: {untrusted:?}");
    }
    Ok(base.join(p))
}

/// Remove terminal control characters from text that came from outside.
pub fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// "39-53", or "0.4-0.9" when a model is very slow.
pub fn tps_range(low: f64, high: f64) -> String {
    let n = |v: f64| if v < 10.0 { format!("{v:.1}") } else { format!("{v:.0}") };
    format!("{}-{}", n(low), n(high))
}
