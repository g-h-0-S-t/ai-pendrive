//! status.bat, portable: collect everything, draw one frame, wait, repeat.

use aipendrive_core::hardware::{nvidia_live, Sampler};
use aipendrive_core::status::poll;
use anyhow::Result;
use crossterm::{cursor, execute, terminal};
use std::io::Write;
use std::time::Duration;

const BAR: usize = 36;

fn bar(percent: f64) -> String {
    let filled = (percent.clamp(0.0, 100.0) * BAR as f64 / 100.0).round() as usize;
    format!("[{}{}]", "#".repeat(filled), "-".repeat(BAR - filled))
}

fn show(v: Option<f64>, digits: usize) -> String {
    v.map(|v| format!("{v:.digits$}")).unwrap_or_else(|| "N/A".into())
}

pub fn run(base: &str, refresh: u64, once: bool) -> Result<()> {
    let mut out = std::io::stdout();
    let mut sys = Sampler::new();
    let mut first = true;
    loop {
        let s = poll(base);
        let (cpu, used, total) = sys.sample();
        let ram = if total > 0.0 { used / total * 100.0 } else { 0.0 };
        let gpu = nvidia_live();
        let kv = s.kv_ratio.map(|r| if r <= 1.0 { r * 100.0 } else { r }).unwrap_or(0.0);
        let ctx = s.context.map(|c| c.to_string()).unwrap_or_else(|| "N/A".into());
        let rule = format!("  {}", "-".repeat(78));
        let heavy = format!("  {}", "=".repeat(78));
        let mut lines = vec![
            String::new(),
            heavy.clone(),
            "   LOCAL LLM STATUS DASHBOARD".into(),
            heavy.clone(),
            String::new(),
            format!("   SERVER       : {}", s.health),
            format!("   URL          : {base}"),
            format!("   MODEL        : {}", s.model.as_deref().unwrap_or("N/A")),
            format!("   CONTEXT      : {ctx} tokens"),
            String::new(),
            rule.clone(),
            "   THROUGHPUT".into(),
            rule.clone(),
            format!("   Prompt speed : {} tok/s", show(s.prompt_tps, 2)),
            format!("   Generate     : {} tok/s", show(s.generate_tps, 2)),
            format!(
                "   Requests     : processing {}   pending {}",
                show(s.processing, 0),
                show(s.pending, 0)
            ),
            String::new(),
            rule.clone(),
            "   SYSTEM".into(),
            rule.clone(),
            format!("   CPU          : {} {cpu:.1}%", bar(cpu)),
            format!("   System RAM   : {} {ram:.1}%  ({used:.1} / {total:.1} GB)", bar(ram)),
        ];
        match gpu {
            Some(g) => {
                let mem = if g.total_mib > 0.0 {
                    g.used_mib / g.total_mib * 100.0
                } else {
                    0.0
                };
                lines.push(format!("   GPU          : {}", g.name));
                lines.push(format!("   GPU compute  : {} {}%", bar(g.utilization), g.utilization));
                lines.push(format!(
                    "   GPU VRAM     : {} {mem:.1}%  ({} / {} MiB)",
                    bar(mem),
                    g.used_mib,
                    g.total_mib
                ));
                lines.push(format!(
                    "   GPU temp     : {} C   |   GPU power: {} W",
                    g.temperature, g.power
                ));
            }
            None => lines.push("   GPU          : NVIDIA GPU unavailable".into()),
        }
        lines.extend([
            String::new(),
            rule.clone(),
            "   CONTEXT / KV CACHE".into(),
            rule.clone(),
            format!(
                "   KV cache     : {} {kv:.1}%  ({} cached tokens)",
                bar(kv),
                show(s.kv_tokens, 0)
            ),
            format!("   Max context  : {ctx} tokens"),
            "   GPU offload  : the exact layer split is printed once in the server's startup log.".into(),
            String::new(),
            heavy.clone(),
            format!("   Collect -> render -> wait {refresh} seconds -> repeat. Ctrl+C closes."),
            heavy,
        ]);
        if !s.detail.is_empty() {
            lines.push(format!("   Detail: {}", s.detail));
        }
        // Clear only when the next complete frame is ready: no blank flicker.
        if !once {
            if first {
                execute!(out, terminal::Clear(terminal::ClearType::All))?;
                first = false;
            }
            execute!(
                out,
                cursor::MoveTo(0, 0),
                terminal::Clear(terminal::ClearType::FromCursorDown)
            )?;
        }
        writeln!(out, "{}", lines.join("\n"))?;
        out.flush()?;
        if once {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(refresh));
    }
}
