//! What a GGUF file is for. Repositories mix chat models with helper files
//! that load only next to a model, and those must never be rated as models.

use crate::gguf::GgufInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Role {
    #[default]
    Model,
    /// Speculative-decoding helper (MTP, DFlash, EAGLE, draft).
    Draft,
    /// Vision or audio add-on.
    Projector,
    /// LoRA / adapter applied on top of a model.
    Adapter,
    /// Calibration data and other pieces.
    Other,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Role::Model => "chat model",
            Role::Draft => "speed-up draft",
            Role::Projector => "vision/audio add-on",
            Role::Adapter => "adapter",
            Role::Other => "support file",
        }
    }

    pub fn explain(self) -> &'static str {
        match self {
            Role::Model => "A model you can chat with.",
            Role::Draft => {
                "A small helper that makes a big model write faster (speculative decoding). It cannot chat on its own."
            }
            Role::Projector => "Lets its main model read images or audio. It cannot chat on its own.",
            Role::Adapter => "A small set of changes applied on top of a base model. It cannot chat on its own.",
            Role::Other => "Extra data that some tools use. It cannot chat on its own.",
        }
    }
}

/// Judge by path inside a repository or on disk. A repository or model name
/// that merely mentions MTP (built-in MTP heads) is still a chat model.
pub fn role_of_name(path: &str) -> Role {
    let lower = path.to_lowercase().replace('\\', "/");
    let mut parts: Vec<&str> = lower.split('/').collect();
    let file = parts.pop().unwrap_or_default();
    let folder = parts.last().copied().unwrap_or_default();
    let stem = file.strip_suffix(".gguf").unwrap_or(file);
    let tokens: Vec<&str> = stem.split(['-', '_', '.']).collect();
    let has = |t: &str| tokens.contains(&t);
    if stem.contains("mmproj") {
        Role::Projector
    } else if tokens.first() == Some(&"mtp")
        || tokens.iter().any(|t| t.starts_with("dflash") || t.starts_with("dspark") || t.starts_with("eagle3"))
        || has("draft")
        || has("drafter")
        || matches!(folder, "mtp" | "draft" | "drafts" | "drafter")
        || folder.starts_with("dflash")
    {
        Role::Draft
    } else if has("lora") || has("adapter") {
        Role::Adapter
    } else if stem.contains("imatrix") && tokens.len() <= 3 || stem.starts_with("ggml-vocab") || folder == "engram" {
        Role::Other
    } else {
        Role::Model
    }
}

/// The header is more reliable than the name when it is available.
pub fn role_of(path: &str, header: Option<&GgufInfo>) -> Role {
    if let Some(g) = header {
        let arch = g.architecture.to_lowercase();
        if arch == "clip" || g.general_type.as_deref() == Some("mmproj") {
            return Role::Projector;
        }
        if g.general_type.as_deref() == Some("adapter") {
            return Role::Adapter;
        }
        if arch.contains("dflash") || arch.contains("eagle3") || arch.ends_with("assistant") {
            return Role::Draft;
        }
    }
    role_of_name(path)
}
