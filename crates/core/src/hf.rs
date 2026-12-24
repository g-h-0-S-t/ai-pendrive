//! Hugging Face Hub: catalogue search, model details, remote GGUF inspection
//! and resumable, checksum-verified downloads.

use crate::gguf::{self, GgufInfo};
use crate::library::split_part;
use crate::roles::{role_of_name, Role};
use crate::util::{clean, safe_join};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct ModelSummary {
    pub id: String,
    pub downloads: u64,
    pub likes: u64,
    pub pipeline: String,
    pub gated: bool,
    pub is_gguf: bool,
    pub updated: String,
}

#[derive(Debug, Clone, Default)]
pub struct RepoFile {
    pub name: String,
    pub size: u64,
    pub sha256: Option<String>,
}

/// One loadable choice in a repository: a GGUF file, or all parts of a split.
#[derive(Debug, Clone)]
pub struct Variant {
    pub label: String,
    pub quant: String,
    pub files: Vec<RepoFile>,
    pub size: u64,
    pub parts_missing: bool,
    /// Chat model, or a helper that only works next to one.
    pub role: Role,
}

#[derive(Debug, Clone, Default)]
pub struct ModelDetail {
    pub summary: ModelSummary,
    pub files: Vec<RepoFile>,
    pub variants: Vec<Variant>,
    pub architecture: Option<String>,
    pub context_length: Option<u64>,
    pub parameters: Option<u64>,
    pub license: Option<String>,
    pub safetensors: bool,
}

#[derive(Clone)]
pub struct Client {
    base: String,
    token: Option<String>,
    agent: ureq::Agent,
}

pub const SORTS: &[&str] = &["downloads", "likes", "trendingScore", "lastModified"];

fn token_from_env() -> Option<String> {
    for var in ["HF_TOKEN", "HUGGING_FACE_HUB_TOKEN"] {
        if let Ok(t) = std::env::var(var) {
            if !t.trim().is_empty() {
                return Some(t.trim().into());
            }
        }
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let t = std::fs::read_to_string(Path::new(&home).join(".cache/huggingface/token")).ok()?;
    (!t.trim().is_empty()).then(|| t.trim().into())
}

fn encode(s: &str, keep_slash: bool) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b'/' if keep_slash => "/".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Accepts `owner/name`, a huggingface.co URL or `hf://owner/name`.
pub fn repo_id(input: &str) -> Result<String> {
    let s = input.trim();
    let s = s.strip_prefix("hf://").unwrap_or(s);
    let s = s.strip_prefix("https://huggingface.co/").unwrap_or(s);
    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).take(2).collect();
    let valid = |p: &&str| *p != "." && *p != ".." && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if parts.is_empty() || !parts.iter().all(valid) {
        bail!("not a Hugging Face model id: {input:?}");
    }
    Ok(parts.join("/"))
}

fn quant_of(name: &str) -> String {
    let stem = name.rsplit('/').next().unwrap_or(name).trim_end_matches(".gguf");
    let stem = split_part(name)
        .map(|p| p.0.rsplit('/').next().unwrap_or(p.0))
        .unwrap_or(stem);
    stem.rsplit(['-', '.'])
        .find(|t| {
            let u = t.to_uppercase();
            let digit_at = |i: usize| u.as_bytes().get(i).is_some_and(u8::is_ascii_digit);
            (u.starts_with('Q') && digit_at(1))
                || (u.starts_with("IQ") && digit_at(2))
                || matches!(u.as_str(), "F16" | "F32" | "BF16")
        })
        .map(str::to_uppercase)
        .unwrap_or_else(|| "?".into())
}

pub fn group_variants(files: &[RepoFile]) -> Vec<Variant> {
    let mut out: Vec<Variant> = vec![];
    let mut expected: Vec<u32> = vec![];
    // Names that could escape the download folder are never offered.
    let safe = |f: &&RepoFile| f.name.to_lowercase().ends_with(".gguf") && safe_join(Path::new("m"), &f.name).is_ok();
    for f in files.iter().filter(safe) {
        let (label, total) = match split_part(&f.name) {
            Some((prefix, _, total)) => (format!("{prefix}.gguf"), total),
            None => (f.name.clone(), 1),
        };
        match out.iter().position(|v| v.label == label) {
            Some(i) => {
                out[i].size += f.size;
                out[i].files.push(f.clone());
            }
            None => {
                expected.push(total);
                out.push(Variant {
                    quant: quant_of(&f.name),
                    role: role_of_name(&f.name),
                    size: f.size,
                    files: vec![f.clone()],
                    parts_missing: false,
                    label,
                });
            }
        }
    }
    for (v, total) in out.iter_mut().zip(expected) {
        v.files.sort_by(|a, b| a.name.cmp(&b.name));
        v.parts_missing = v.files.len() != total as usize;
    }
    out.sort_by_key(|v| (v.role, v.size));
    out
}

fn summary_from(v: &Value) -> ModelSummary {
    let s = |k: &str| clean(v.get(k).and_then(Value::as_str).unwrap_or(""));
    let has_tag = |t: &str| {
        v.get("tags")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| x == t))
    };
    ModelSummary {
        id: {
            let id = s("id");
            if id.is_empty() {
                s("modelId")
            } else {
                id
            }
        },
        downloads: v["downloads"].as_u64().unwrap_or(0),
        likes: v["likes"].as_u64().unwrap_or(0),
        pipeline: s("pipeline_tag"),
        // `false`, or the string "auto"/"manual".
        gated: v["gated"].as_str().is_some() || v["gated"] == true,
        is_gguf: has_tag("gguf") || s("library_name") == "gguf",
        updated: s("lastModified").chars().take(10).collect(),
    }
}

pub fn detail_from(v: &Value) -> ModelDetail {
    let files: Vec<RepoFile> = v["siblings"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| {
                    Some(RepoFile {
                        name: f["rfilename"].as_str()?.into(),
                        size: f["size"].as_u64().or_else(|| f["lfs"]["size"].as_u64()).unwrap_or(0),
                        sha256: f["lfs"]["sha256"]
                            .as_str()
                            .or_else(|| f["lfs"]["oid"].as_str())
                            .map(Into::into),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let mut summary = summary_from(v);
    summary.is_gguf |= files.iter().any(|f| f.name.ends_with(".gguf"));
    ModelDetail {
        variants: group_variants(&files),
        architecture: v["gguf"]["architecture"]
            .as_str()
            .or_else(|| v["config"]["model_type"].as_str())
            .map(clean),
        context_length: v["gguf"]["context_length"].as_u64(),
        parameters: v["gguf"]["total"]
            .as_u64()
            .or_else(|| v["safetensors"]["total"].as_u64()),
        license: v["cardData"]["license"].as_str().map(clean),
        safetensors: files.iter().any(|f| f.name.ends_with(".safetensors")),
        files,
        summary,
    }
}

impl Client {
    /// `HF_ENDPOINT` selects a mirror or a private hub, as the `hf` CLI does.
    pub fn new() -> Client {
        let base = std::env::var("HF_ENDPOINT").unwrap_or_else(|_| "https://huggingface.co".into());
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .user_agent("ai-pendrive/0.2")
            .build()
            .into();
        Client {
            base: base.trim_end_matches('/').into(),
            token: token_from_env(),
            agent,
        }
    }

    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    /// Kept in memory only. ureq drops the header on redirects to other hosts.
    pub fn set_token(&mut self, token: &str) {
        self.token = (!token.trim().is_empty()).then(|| token.trim().into());
    }

    fn get(&self, url: &str, range: Option<String>) -> Result<ureq::http::Response<ureq::Body>> {
        let mut req = self.agent.get(url);
        if let Some(t) = &self.token {
            req = req.header("Authorization", &format!("Bearer {t}"));
        }
        if let Some(r) = range {
            req = req.header("Range", &r);
        }
        let res = req.call().with_context(|| format!("could not reach {}", self.base))?;
        match res.status().as_u16() {
            200 | 206 | 416 => Ok(res),
            401 | 403 => bail!("access denied: this model may be gated or private. Accept its terms on huggingface.co, then set HF_TOKEN"),
            404 => bail!("not found on Hugging Face"),
            429 => bail!("Hugging Face rate limit reached; wait a minute (a token raises the limit)"),
            s => bail!("Hugging Face returned HTTP {s}"),
        }
    }

    fn json(&self, url: &str) -> Result<(Value, Option<String>)> {
        let mut res = self.get(url, None)?;
        let next = res
            .headers()
            .get("link")
            .and_then(|l| l.to_str().ok())
            .and_then(next_link)
            // The token travels with the request, so never leave the hub.
            .filter(|n| n.starts_with(&format!("{}/", self.base)));
        let text = res.body_mut().with_config().limit(32 * 1024 * 1024).read_to_string()?;
        Ok((
            serde_json::from_str(&text).context("unexpected reply from Hugging Face")?,
            next,
        ))
    }

    /// The whole public catalogue, page by page. Pass the returned cursor as
    /// `page` to get the next page.
    pub fn search(
        &self,
        query: &str,
        gguf_only: bool,
        sort: &str,
        limit: u32,
        page: Option<&str>,
    ) -> Result<(Vec<ModelSummary>, Option<String>)> {
        let url = match page {
            Some(p) => p.to_string(),
            None => {
                let mut u = format!(
                    "{}/api/models?limit={}&full=true&sort={}&direction=-1",
                    self.base,
                    limit.clamp(1, 100),
                    encode(sort, false)
                );
                if !query.is_empty() {
                    u += &format!("&search={}", encode(query, false));
                }
                if gguf_only {
                    u += "&filter=gguf";
                }
                u
            }
        };
        let (v, next) = self.json(&url)?;
        let list = v.as_array().context("unexpected search reply")?;
        Ok((list.iter().map(summary_from).collect(), next))
    }

    pub fn model(&self, id: &str) -> Result<ModelDetail> {
        let id = repo_id(id)?;
        let (v, _) = self.json(&format!("{}/api/models/{}?blobs=true", self.base, encode(&id, true)))?;
        Ok(detail_from(&v))
    }

    pub fn file_url(&self, id: &str, file: &str) -> String {
        format!("{}/{}/resolve/main/{}", self.base, encode(id, true), encode(file, true))
    }

    /// Read only the GGUF header of a remote file (no full download).
    pub fn remote_gguf(&self, id: &str, file: &str) -> Result<GgufInfo> {
        let url = self.file_url(&repo_id(id)?, file);
        let res = self.get(&url, Some("bytes=0-67108863".into()))?;
        let reader = res.into_body().into_reader().take(64 * 1024 * 1024);
        gguf::parse(std::io::BufReader::with_capacity(1 << 20, reader))
    }

    /// Download into `dir`, resuming a `.part` file. `progress(done, total)`
    /// returns false to cancel.
    pub fn download(
        &self,
        id: &str,
        file: &RepoFile,
        dir: &Path,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<PathBuf> {
        let id = repo_id(id)?;
        let dest = safe_join(dir, &file.name)?;
        if dest.is_file() && (file.size == 0 || dest.metadata()?.len() == file.size) {
            return Ok(dest);
        }
        std::fs::create_dir_all(dest.parent().context("bad destination")?)?;
        let part = PathBuf::from(format!("{}.part", dest.display()));
        let mut done = part.metadata().map(|m| m.len()).unwrap_or(0);
        if file.size > 0 && done > file.size {
            done = 0;
        }
        if file.size > 0 {
            if let Some(free) = crate::hardware::disk_free(dest.parent().unwrap_or(dir)) {
                if free < file.size - done {
                    bail!(
                        "not enough disk space: need {}, have {}",
                        crate::util::human_bytes(file.size - done),
                        crate::util::human_bytes(free)
                    );
                }
            }
        }
        if file.size == 0 || done < file.size {
            let res = self.get(
                &self.file_url(&id, &file.name),
                (done > 0).then(|| format!("bytes={done}-")),
            )?;
            let status = res.status().as_u16();
            if status == 416 {
                bail!("server refused to resume; delete {} and retry", part.display());
            }
            if status == 200 {
                done = 0; // server ignored the range: start over
            }
            let mut out = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(done > 0)
                .truncate(done == 0)
                .open(&part)?;
            let mut body = res.into_body().into_reader();
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = body
                    .read(&mut buf)
                    .context("download interrupted (run it again to resume)")?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])?;
                done += n as u64;
                if !progress(done, file.size) {
                    bail!("download cancelled (run it again to resume)");
                }
            }
            out.flush()?;
        }
        if file.size > 0 && done != file.size {
            bail!(
                "incomplete download ({done} of {} bytes); run it again to resume",
                file.size
            );
        }
        if let Some(want) = &file.sha256 {
            let mut hasher = Sha256::new();
            std::io::copy(&mut std::fs::File::open(&part)?, &mut hasher)?;
            let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
            if !got.eq_ignore_ascii_case(want) {
                std::fs::remove_file(&part)?;
                bail!("checksum mismatch; the corrupt download was removed");
            }
        }
        std::fs::rename(&part, &dest)?;
        Ok(dest)
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

/// `<url>; rel="next", <url>; rel="prev"`
pub fn next_link(header: &str) -> Option<String> {
    header.split(", <").find(|p| p.contains("rel=\"next\"")).and_then(|p| {
        let p = p.trim_start_matches('<');
        p.split_once('>').map(|(u, _)| u.to_string())
    })
}
