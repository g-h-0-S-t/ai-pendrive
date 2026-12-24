//! Ready-made launch settings for common uses. Host, port, agent tools and
//! extra arguments are always kept from the user's current settings.

use crate::analyze::{analyze, Model, Report, Verdict, Workload};
use crate::config::Settings;
use crate::hardware::Hardware;

#[derive(Debug, Clone, Copy)]
pub struct Template {
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    ctx: u64,
    predict: i64,
    cache: &'static str,
    batch: u32,
    ubatch: u32,
    gpu_layers: u32,
}

const fn t(
    id: &'static str,
    name: &'static str,
    about: &'static str,
    ctx: u64,
    predict: i64,
    cache: &'static str,
    batch: u32,
    ubatch: u32,
    gpu_layers: u32,
) -> Template {
    Template {
        id,
        name,
        about,
        ctx,
        predict,
        cache,
        batch,
        ubatch,
        gpu_layers,
    }
}

pub const TEMPLATES: &[Template] = &[
    t("first-run", "Safe first run", "Smallest memory use. Start here to see if a model loads at all.", 4096, 512, "q8_0", 64, 64, 999),
    t("quick-chat", "Quick chat", "Short questions and answers, fast to load.", 8192, 1024, "q8_0", 128, 128, 999),
    t("balanced", "Balanced", "Everyday use; enough room for the web UI.", 32_768, 4096, "q8_0", 128, 128, 999),
    t("writing", "Writing and study", "Long replies: essays, notes, explanations.", 16_384, 8192, "q8_0", 128, 128, 999),
    t("coding", "Coding", "Room for source files and long code replies.", 65_536, 16_384, "q8_0", 128, 128, 999),
    t("documents", "Long documents", "Paste big files or logs and ask about them.", 131_072, 4096, "q4_0", 128, 128, 999),
    t("huge", "Huge context", "The largest window; needs the most memory.", 262_144, 32_768, "q4_0", 128, 128, 999),
    t("fast", "Faster prompts", "Reads long prompts faster, using more memory.", 8192, 2048, "f16", 512, 256, 999),
    t("low-memory", "Low memory", "Squeezes into small GPUs and low RAM.", 4096, 1024, "q4_0", 64, 64, 999),
    t("cpu-only", "CPU only", "Ignores the graphics card; slow but predictable.", 8192, 1024, "q8_0", 64, 64, 0),
];

pub fn find(id: &str) -> Option<&'static Template> {
    TEMPLATES.iter().find(|t| t.id == id)
}

impl Template {
    pub fn apply(&self, current: &Settings) -> Settings {
        Settings {
            ctx: self.ctx,
            predict: self.predict,
            cache_k: self.cache.into(),
            cache_v: self.cache.into(),
            flash_attn: "on".into(),
            batch: self.batch,
            ubatch: self.ubatch,
            gpu_layers: self.gpu_layers,
            ..current.clone()
        }
    }
}

/// How a template does with one model on one machine.
pub struct Outcome {
    pub template: &'static Template,
    pub report: Report,
    /// Ready to start: the template, adjusted where this machine needs it.
    pub settings: Option<Settings>,
}

pub fn evaluate(model: &Model, hw: &Hardware, current: &Settings, load: &Workload) -> Vec<Outcome> {
    TEMPLATES
        .iter()
        .map(|template| {
            let wanted = template.apply(current);
            let report = analyze(model, hw, &wanted, load);
            let settings = match report.verdict {
                Verdict::WontRun | Verdict::NotAModel => None,
                _ => Some(report.ready_settings(&wanted)),
            };
            Outcome {
                template,
                report,
                settings,
            }
        })
        .collect()
}
