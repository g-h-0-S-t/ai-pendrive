//! The built-in profiles must produce the same runtime command line as the
//! original Windows launchers (kept under tests/fixtures).

use aipendrive_core::config::builtin_profiles;
use aipendrive_core::launch::build_args;
use std::collections::HashMap;
use std::path::Path;

/// A tiny evaluator for the `set "K=V"` lines and the launch block.
fn bat_args(bat: &str) -> Vec<String> {
    let mut vars: HashMap<String, String> = HashMap::new();
    for line in bat.lines().map(str::trim) {
        if let Some(kv) = line.strip_prefix("set \"").and_then(|l| l.strip_suffix('"')) {
            if let Some((k, v)) = kv.split_once('=') {
                // The first assignment is the configuration value.
                vars.entry(k.into()).or_insert_with(|| v.into());
            }
        }
    }
    let expand = |v: &HashMap<String, String>, text: &str| {
        let mut s = text.to_string();
        for (k, val) in v {
            s = s.replace(&format!("%{k}%"), val);
        }
        s
    };
    let tier = vars.get("TIER").cloned();
    let pick = |v: &HashMap<String, String>, name: &str| match &tier {
        Some(t) => v[&format!("{name}_{t}GB")].clone(),
        None => v[name].clone(),
    };
    for name in ["THREADS", "GPU_LAYERS", "BATCH", "UBATCH", "CACHE_K", "CACHE_V"] {
        let val = pick(&vars, name);
        vars.insert(name.into(), val);
    }
    let model = match &tier {
        Some(t) => vars[&format!("MODEL_{t}GB")].clone(),
        None => vars["MODEL_NOGPU"].clone(),
    };
    vars.insert("MODEL".into(), model.replace('\\', "/"));
    vars.insert("METRICS_FLAG".into(), "--metrics".into());
    vars.insert("NO_MMAP_FLAG".into(), "--no-mmap".into());
    vars.insert("TOOLS_FLAG".into(), format!("--tools {}", vars["TOOLS"]));

    let start = bat.find("\"%LLAMA%\" --server").expect("launch block");
    let block = &bat[start..start + bat[start..].find("echo.").unwrap()];
    let joined = block.replace('^', " ").replace("\"%LLAMA%\"", "");
    expand(&vars, &joined)
        .split_whitespace()
        .map(|a| a.trim_matches('"').to_string())
        .collect()
}

#[test]
fn profiles_match_the_original_launchers() {
    for (name, bat) in [
        ("4gb", include_str!("fixtures/start_4gb_gpu.bat")),
        ("6gb", include_str!("fixtures/start_6gb_gpu.bat")),
        ("8gb", include_str!("fixtures/start_8gb_gpu.bat")),
        ("no_gpu", include_str!("fixtures/start_no_gpu.bat")),
    ] {
        let p = &builtin_profiles()[name];
        let ours = build_args(
            Path::new("server/llamafile-0.10.5.exe"),
            Path::new(&p.model),
            &p.settings,
        );
        assert_eq!(ours, bat_args(bat), "profile {name}");
    }
}
