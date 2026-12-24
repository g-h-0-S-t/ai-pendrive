//! Models already on disk, including split (multi-part) GGUF files.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct LocalModel {
    pub path: PathBuf,
    pub size: u64,
    pub parts_found: u32,
    pub parts_total: u32,
}

/// `name-00002-of-00005.gguf` -> ("name", 2, 5)
pub fn split_part(file: &str) -> Option<(&str, u32, u32)> {
    let stem = file.strip_suffix(".gguf")?;
    let (rest, total) = stem.rsplit_once("-of-")?;
    let (prefix, index) = rest.rsplit_once('-')?;
    if total.len() != 5 || index.len() != 5 {
        return None;
    }
    Some((prefix, index.parse().ok()?, total.parse().ok()?))
}

pub fn describe(path: &Path) -> Option<LocalModel> {
    let size = path.metadata().ok()?.len();
    let name = path.file_name()?.to_str()?;
    let Some((prefix, _, total)) = split_part(name) else {
        return Some(LocalModel {
            path: path.into(),
            size,
            parts_found: 1,
            parts_total: 1,
        });
    };
    let dir = path.parent()?;
    let mut sum = 0;
    let mut found = 0;
    for i in 1..=total.min(1000) {
        if let Ok(m) = dir.join(format!("{prefix}-{i:05}-of-{total:05}.gguf")).metadata() {
            sum += m.len();
            found += 1;
        }
    }
    let first = dir.join(format!("{prefix}-00001-of-{total:05}.gguf"));
    Some(LocalModel {
        path: first,
        size: sum,
        parts_found: found,
        parts_total: total,
    })
}

pub fn scan(dir: &Path) -> Vec<LocalModel> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<LocalModel>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            let path = e.path();
            if kind.is_dir() && depth < 5 {
                walk(&path, depth + 1, out);
            } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("gguf")) {
                if let Some(m) = describe(&path) {
                    if !out.iter().any(|o| o.path == m.path) {
                        out.push(m);
                    }
                }
            }
        }
    }
    let mut out = vec![];
    walk(dir, 0, &mut out);
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// A profile's model: at its stated path, else the same file name anywhere
/// under the models folder (the catalogue downloads into per-repo folders).
pub fn locate(wanted: &Path, models_dir: &Path) -> PathBuf {
    if wanted.is_file() {
        return wanted.into();
    }
    scan(models_dir)
        .into_iter()
        .map(|m| m.path)
        .find(|p| p.file_name() == wanted.file_name())
        .unwrap_or_else(|| wanted.into())
}
