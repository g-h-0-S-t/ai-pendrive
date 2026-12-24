use aipendrive_core::analyze::*;
use aipendrive_core::config::{builtin_profiles, Config, Settings};
use aipendrive_core::gguf::{self, GgufInfo};
use aipendrive_core::hardware::{Gpu, Hardware, Vendor};
use aipendrive_core::hf::{detail_from, next_link, repo_id};
use aipendrive_core::launch::check_safety;
use aipendrive_core::library::split_part;
use aipendrive_core::roles::{role_of_name, Role};
use aipendrive_core::diagnose::diagnose;
use aipendrive_core::templates;
use aipendrive_core::status::metric;
use aipendrive_core::util::{safe_join, GIB};
use std::path::Path;

fn s(out: &mut Vec<u8>, v: &str) {
    out.extend((v.len() as u64).to_le_bytes());
    out.extend(v.as_bytes());
}

fn sample_gguf() -> Vec<u8> {
    let mut o = b"GGUF".to_vec();
    o.extend(3u32.to_le_bytes());
    o.extend(0u64.to_le_bytes());
    o.extend(8u64.to_le_bytes());
    s(&mut o, "general.architecture");
    o.extend(8u32.to_le_bytes());
    s(&mut o, "llama");
    for (k, v) in [
        ("block_count", 28u32),
        ("context_length", 131072),
        ("embedding_length", 4096),
        ("attention.head_count", 32),
        ("attention.head_count_kv", 8),
    ] {
        s(&mut o, &format!("llama.{k}"));
        o.extend(4u32.to_le_bytes());
        o.extend(v.to_le_bytes());
    }
    s(&mut o, "tokenizer.ggml.tokens");
    o.extend(9u32.to_le_bytes());
    o.extend(8u32.to_le_bytes());
    o.extend(3u64.to_le_bytes());
    for t in ["a", "b", "c"] {
        s(&mut o, t);
    }
    s(&mut o, "tokenizer.chat_template");
    o.extend(8u32.to_le_bytes());
    s(&mut o, "{{ x }}");
    o
}

fn llama() -> GgufInfo {
    gguf::parse(&sample_gguf()[..]).unwrap()
}

fn machine(vram_gb: u64, ram_gb: u64) -> Hardware {
    Hardware {
        os: "windows".into(),
        arch: "x86_64".into(),
        cpu: "test".into(),
        physical_cores: 8,
        logical_cores: 16,
        ram_total: ram_gb * GIB,
        ram_available: ram_gb * GIB * 3 / 4,
        avx2: Some(true),
        disk_free: None,
        ram_bandwidth_gbs: 30.0,
        gpus: if vram_gb == 0 {
            vec![]
        } else {
            vec![Gpu {
                name: "RTX 3060".into(),
                vendor: Vendor::Nvidia,
                vram_total: vram_gb * GIB,
                vram_used: 0,
                bandwidth_gbs: 360.0,
                unified: false,
                usable: true,
            }]
        },
    }
}

fn run(file: &str, size_gb: f64, hw: &Hardware, s: &Settings) -> Report {
    let g = llama();
    analyze(
        &Model {
            file_name: file,
            size: (size_gb * GIB as f64) as u64,
            gguf: Some(&g),
        },
        hw,
        s,
        &Workload::default(),
    )
}

#[test]
fn reads_gguf_header() {
    let g = llama();
    assert_eq!(
        (g.architecture.as_str(), g.block_count, g.key_length),
        ("llama", 28, 128)
    );
    assert_eq!(g.head_count_kv, vec![8; 28]);
    assert!(g.has_chat_template);
}

#[test]
fn rejects_bad_and_truncated_files() {
    assert!(gguf::parse(&b"PK\x03\x04junk"[..]).is_err());
    assert!(gguf::parse(&sample_gguf()[..40]).is_err());
    let mut huge = b"GGUF".to_vec();
    huge.extend(3u32.to_le_bytes());
    huge.extend(0u64.to_le_bytes());
    huge.extend(1u64.to_le_bytes());
    huge.extend(u64::MAX.to_le_bytes());
    assert!(gguf::parse(&huge[..]).is_err());
}

/// The RAM BUDGET table in the original start_no_gpu.bat.
#[test]
fn kv_cache_matches_the_original_table() {
    let g = llama();
    for (ctx, f16, q4) in [(8192, 0.88, 0.25), (16384, 1.75, 0.49), (32768, 3.50, 0.98)] {
        let gib = |k| kv_cache_bytes(&g, ctx, k, k) as f64 / GIB as f64;
        assert!((gib("f16") - f16).abs() < 0.01, "{ctx}: {}", gib("f16"));
        assert!((gib("q4_0") - q4).abs() < 0.01, "{ctx}: {}", gib("q4_0"));
    }
}

#[test]
fn small_model_fits_the_gpu() {
    let r = run("m-Q4_K_M.gguf", 4.0, &machine(12, 32), &Settings::default());
    assert_eq!(r.gpu_layers, r.total_layers);
    assert!(
        matches!(r.verdict, Verdict::Excellent | Verdict::Good),
        "{:?}",
        r.verdict
    );
}

#[test]
fn oversized_context_gets_a_working_suggestion() {
    let r = run(
        "m-Q4_K_M.gguf",
        4.5,
        &machine(8, 16),
        &builtin_profiles()["8gb"].settings,
    );
    assert_eq!(r.verdict, Verdict::NeedsChanges);
    let t = r.suggested.expect("suggestion");
    assert!(t.ctx < 262_144);
    let again = run("m-Q4_K_M.gguf", 4.5, &machine(8, 16), &t);
    assert_ne!(again.verdict, Verdict::NeedsChanges);
}

#[test]
fn huge_model_will_not_run() {
    let r = run("m-Q8_0.gguf", 80.0, &machine(8, 16), &Settings::default());
    assert_eq!(r.verdict, Verdict::WontRun);
    assert!(r.checks.iter().any(|c| c.level == Level::Fail));
}

#[test]
fn non_gguf_and_projectors_are_flagged() {
    let verdict = |f| run(f, 1.0, &machine(8, 16), &Settings::default()).verdict;
    assert_eq!(verdict("model.safetensors"), Verdict::WontRun);
    assert_eq!(verdict("mmproj-F16.gguf"), Verdict::NotAModel);
}

#[test]
fn cpu_only_is_slower_than_gpu() {
    let gpu = run("m.gguf", 4.0, &machine(12, 32), &Settings::default())
        .speed
        .unwrap();
    let cpu = run("m.gguf", 4.0, &machine(0, 32), &Settings::default()).speed.unwrap();
    assert!(gpu.generate_tps.low > cpu.generate_tps.high);
}

#[test]
fn agent_tools_never_face_the_network() {
    let mut st = builtin_profiles()["4gb"].settings.clone();
    assert!(check_safety(&st).is_ok());
    st.host = "0.0.0.0".into();
    assert!(check_safety(&st).is_err());
    st.tools.clear();
    assert!(check_safety(&st).is_ok());
}

#[test]
fn server_supplied_paths_cannot_escape() {
    for bad in ["../x", "/etc/passwd", "a\\b", "C:x", ""] {
        assert!(safe_join(Path::new("models"), bad).is_err(), "{bad}");
    }
    assert!(safe_join(Path::new("models"), "sub/m.gguf").is_ok());
    assert!(repo_id("../..").is_err());
    assert_eq!(repo_id("https://huggingface.co/a/b/tree/main").unwrap(), "a/b");
}

#[test]
fn groups_split_files_and_reads_quantization() {
    let v = serde_json::json!({"id":"a/b","gated":"manual","siblings":[
        {"rfilename":"m-Q4_K_M-00002-of-00002.gguf","size":10},
        {"rfilename":"m-Q4_K_M-00001-of-00002.gguf","size":20},
        {"rfilename":"m-IQ3_XS.gguf","size":5},
        {"rfilename":"mmproj-F16.gguf","size":1},
        {"rfilename":"../evil.gguf","size":1},
        {"rfilename":"x-Q8_0-00001-of-00002.gguf","size":1}]});
    let d = detail_from(&v);
    assert!(d.summary.gated);
    assert!(d.variants.iter().all(|x| !x.label.contains("..")));
    let split = d.variants.iter().find(|x| x.quant == "Q4_K_M").unwrap();
    assert_eq!((split.size, split.parts_missing), (30, false));
    assert!(split.files[0].name.contains("00001"));
    assert!(d.variants.iter().any(|x| x.quant == "IQ3_XS"));
    assert!(d.variants.iter().any(|x| x.quant == "Q8_0" && x.parts_missing));
    assert_eq!(d.variants.last().unwrap().role, Role::Projector);
    assert_eq!(split_part("a-00001-of-00003.gguf"), Some(("a", 1, 3)));
}

#[test]
fn parses_pagination_metrics_and_config() {
    assert_eq!(
        next_link("<https://h/api?c=1>; rel=\"next\"").as_deref(),
        Some("https://h/api?c=1")
    );
    let m = "# HELP x\nllamacpp:kv_cache_tokens 12\nllamacpp:kv_cache_tokens_extra 9\n";
    assert_eq!(metric(m, "llamacpp:kv_cache_tokens"), Some(12.0));
    let text = toml::to_string_pretty(&Config::default()).unwrap();
    let back: Config = toml::from_str(&text).unwrap();
    assert_eq!(back.profiles["no_gpu"].settings.ctx, 32_768);
}

/// File names from the repository that exposed the bug.
#[test]
fn helper_files_are_never_rated_as_models() {
    for (name, role) in [
        ("Qwen4-35B-A3B-Q4_K_M.gguf", Role::Model),
        ("Qwen3.5-9B-The-Defiant-MAX-MTP-Q4_K_M.gguf", Role::Model),
        ("mtp-Qwen4-35B-A3B-Q8_0.gguf", Role::Draft),
        ("dflash2/Qwen4-35B-A3B-Dflash2-Q8_0.gguf", Role::Draft),
        ("mmproj-Qwen4-35B-A3B-BF16.gguf", Role::Projector),
        ("engram/x-Q5_1.gguf", Role::Other),
        ("Q4_K_M/m-Q4_K_M-00001-of-00002.gguf", Role::Model),
    ] {
        assert_eq!(role_of_name(name), role, "{name}");
    }
    let r = run("dflash2/m-Dflash2-Q8_0.gguf", 0.4, &machine(4, 16), &Settings::default());
    assert_eq!(r.verdict, Verdict::NotAModel);
    assert!(r.speed.is_none());
}

#[test]
fn every_verdict_explains_itself() {
    for (size, hw) in [(4.0, machine(12, 32)), (6.0, machine(4, 16)), (80.0, machine(4, 16))] {
        let r = run("m-Q4_K_M.gguf", size, &hw, &Settings::default());
        assert!(!r.headline.is_empty());
    }
    // Partial offload with "999 layers" is handled for the user.
    let r = run("m-Q4_K_M.gguf", 6.0, &machine(4, 16), &Settings::default());
    assert!(r.suggested.is_none() && r.auto_gpu_layers.is_some(), "{}", r.headline);
    assert!(r.ready_settings(&Settings::default()).gpu_layers < 28);
    let r = run("m-Q4_K_M.gguf", 4.5, &machine(8, 16), &builtin_profiles()["8gb"].settings);
    assert!(r.changes.iter().any(|c| c.setting == "Context"));
}

#[test]
fn templates_give_settings_that_work() {
    let g = llama();
    let model = Model { file_name: "m-Q4_K_M.gguf", size: 3 * GIB, gguf: Some(&g) };
    for hw in [machine(0, 8), machine(4, 16), machine(24, 64)] {
        for o in templates::evaluate(&model, &hw, &Settings::default(), &Workload::default()) {
            if let Some(s) = o.settings {
                let again = analyze(&model, &hw, &s, &Workload::default());
                assert!(
                    !matches!(again.verdict, Verdict::NeedsChanges | Verdict::WontRun),
                    "{} {}",
                    o.template.id,
                    again.headline
                );
            }
        }
    }
}

#[test]
fn explains_the_reported_log() {
    let log = "E llama_model_load: error loading model: done_getting_tensors: wrong number of tensors; expected 81, got 58\nfailed to load model";
    assert!(diagnose(log).unwrap().cause.contains("helper file"));
    assert!(diagnose("server is listening").is_none());
}
