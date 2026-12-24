//! Turn the runtime's log into a plain explanation and a next step.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    pub cause: &'static str,
    pub fix: &'static str,
}

/// First match wins, so the most specific patterns come first.
const RULES: &[(&[&str], &str, &str)] = &[
    (
        &["wrong number of tensors", "missing tensor", "done_getting_tensors"],
        "The file's contents don't match what this runtime expects. Either it is a helper file (draft/MTP/DFlash) loaded as if it were a model, or its format is newer than the runtime.",
        "Choose a chat model file (no 'mtp', 'dflash' or 'mmproj' in its name). If it already is one, use a newer llama.cpp llama-server (Setup tab).",
    ),
    (
        &["unknown model architecture", "unknown pre-tokenizer"],
        "The model's design is newer than this runtime.",
        "Use a newer llama.cpp llama-server (Setup tab), or pick an older model family.",
    ),
    (
        &["out of memory", "outofdevicememory", "failed to allocate", "unable to allocate", "cannot allocate", "failed to create context"],
        "The computer ran out of GPU memory or RAM while loading.",
        "Apply the 'Low memory' template, lower the context or GPU layers, close other programs, or use a smaller file.",
    ),
    (
        &["exceeds the available context", "context size exceeded"],
        "The prompt is longer than the context window.",
        "Use a larger context (the Balanced or Coding template), or turn agent tools off.",
    ),
    (
        &["invalid magic", "tensor data is not within", "data is corrupted", "failed to read magic"],
        "The file is damaged or incomplete.",
        "Delete it and download it again.",
    ),
    (
        &["address already in use", "couldn't bind", "failed to bind"],
        "Another program is already using the port.",
        "Stop the other server, or change the port.",
    ),
    (
        &["failed to load model", "model loading error"],
        "The runtime could not load this file.",
        "Read the first error line in the log. Try the 'Safe first run' template, or a different file.",
    ),
];

pub fn diagnose(log: &str) -> Option<Diagnosis> {
    let lower = log.to_lowercase();
    RULES
        .iter()
        .find(|(needles, _, _)| needles.iter().any(|n| lower.contains(n)))
        .map(|&(_, cause, fix)| Diagnosis { cause, fix })
}
