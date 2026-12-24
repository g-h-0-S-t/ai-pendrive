//! Minimal, bounds-checked GGUF header reader.
//!
//! Only the metadata block is read, and reading stops as soon as the tokenizer
//! section starts after the fields needed for sizing have been seen. That lets
//! the same code inspect a remote file from its first few megabytes.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Read;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GgufInfo {
    pub architecture: String,
    pub name: Option<String>,
    /// `general.type`: model, adapter, mmproj...
    pub general_type: Option<String>,
    pub size_label: Option<String>,
    pub block_count: u32,
    pub context_length: u64,
    pub embedding_length: u64,
    /// Attention heads per layer used by the KV cache (0 = layer keeps no KV).
    pub head_count_kv: Vec<u32>,
    pub key_length: u64,
    pub value_length: u64,
    pub expert_count: u32,
    pub expert_used_count: u32,
    pub has_chat_template: bool,
    pub parameter_count: Option<u64>,
    /// Hybrid/recurrent designs make the KV estimate less certain.
    pub hybrid: bool,
}

const MAX_STRING: u64 = 16 * 1024 * 1024;
const MAX_ARRAY: u64 = 4_000_000;
const MAX_KEYS: u64 = 100_000;

#[derive(Debug, Clone)]
enum Value {
    Int(u64),
    Str(String),
    Ints(Vec<u64>),
    Other,
}

struct R<T: Read>(T);

impl<T: Read> R<T> {
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut b = [0u8; N];
        self.0.read_exact(&mut b).context("GGUF header is truncated")?;
        Ok(b)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }
    fn skip(&mut self, n: u64) -> Result<()> {
        let got = std::io::copy(&mut (&mut self.0).take(n), &mut std::io::sink())?;
        if got != n {
            bail!("GGUF header is truncated");
        }
        Ok(())
    }
    fn string(&mut self) -> Result<String> {
        let len = self.u64()?;
        if len > MAX_STRING {
            bail!("GGUF string is unreasonably long ({len} bytes)");
        }
        let mut b = vec![0; len as usize];
        self.0.read_exact(&mut b).context("GGUF header is truncated")?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }
    fn scalar_size(t: u32) -> Option<u64> {
        Some(match t {
            0 | 1 | 7 => 1,
            2 | 3 => 2,
            4..=6 => 4,
            10..=12 => 8,
            _ => return None,
        })
    }
    fn int(&mut self, t: u32) -> Result<u64> {
        Ok(match t {
            0 | 7 => self.bytes::<1>()?[0] as u64,
            1 => (self.bytes::<1>()?[0] as i8).max(0) as u64,
            2 => u16::from_le_bytes(self.bytes()?) as u64,
            3 => i16::from_le_bytes(self.bytes()?).max(0) as u64,
            4 => self.u32()? as u64,
            5 => i32::from_le_bytes(self.bytes()?).max(0) as u64,
            10 => self.u64()?,
            11 => i64::from_le_bytes(self.bytes()?).max(0) as u64,
            _ => bail!("not an integer type"),
        })
    }
    fn value(&mut self, t: u32, keep: bool) -> Result<Value> {
        match t {
            8 => Ok(Value::Str(self.string()?)),
            9 => {
                let et = self.u32()?;
                let n = self.u64()?;
                if n > MAX_ARRAY {
                    bail!("GGUF array is unreasonably long ({n} items)");
                }
                if et == 8 {
                    for _ in 0..n {
                        let len = self.u64()?;
                        if len > MAX_STRING {
                            bail!("GGUF string is unreasonably long");
                        }
                        self.skip(len)?;
                    }
                    return Ok(Value::Other);
                }
                let size = Self::scalar_size(et).context("unsupported GGUF array type")?;
                if keep && !matches!(et, 6 | 12) && n <= 4096 {
                    let mut v = Vec::with_capacity(n as usize);
                    for _ in 0..n {
                        v.push(self.int(et)?);
                    }
                    Ok(Value::Ints(v))
                } else {
                    self.skip(n * size)?;
                    Ok(Value::Other)
                }
            }
            6 | 12 => {
                self.skip(Self::scalar_size(t).unwrap_or(4))?;
                Ok(Value::Other)
            }
            _ => Ok(Value::Int(self.int(t)?)),
        }
    }
}

pub fn parse(reader: impl Read) -> Result<GgufInfo> {
    let mut r = R(reader);
    if &r.bytes::<4>()? != b"GGUF" {
        bail!("not a GGUF file (bad magic number)");
    }
    let version = r.u32()?;
    if !(2..=3).contains(&version) {
        bail!("unsupported GGUF version {version}");
    }
    let _tensor_count = r.u64()?;
    let kv = r.u64()?;
    if kv > MAX_KEYS {
        bail!("GGUF declares an unreasonable number of keys");
    }
    let mut map: HashMap<String, Value> = HashMap::new();
    let mut has_template = false;
    for _ in 0..kv {
        let key = r.string()?;
        let t = r.u32()?;
        // The tokenizer arrays are large; once the sizing fields are known and
        // the template has been seen there is nothing left worth reading.
        if key.starts_with("tokenizer.") && has_template && complete(&map) {
            break;
        }
        if key == "tokenizer.chat_template" {
            has_template = true;
        }
        let keep = !key.starts_with("tokenizer.");
        let v = match r.value(t, keep) {
            Ok(v) => v,
            // A partial download is still useful if the sizing fields arrived.
            Err(e) if complete(&map) => {
                let _ = e;
                break;
            }
            Err(e) => return Err(e),
        };
        if keep {
            map.insert(key, v);
        }
    }
    build(&map, has_template)
}

fn complete(map: &HashMap<String, Value>) -> bool {
    let Some(Value::Str(a)) = map.get("general.architecture") else {
        return false;
    };
    [
        "block_count",
        "context_length",
        "embedding_length",
        "attention.head_count",
    ]
    .iter()
    .all(|k| map.contains_key(&format!("{a}.{k}")))
}

fn build(map: &HashMap<String, Value>, has_chat_template: bool) -> Result<GgufInfo> {
    let s = |k: &str| match map.get(k) {
        Some(Value::Str(s)) => Some(s.clone()),
        _ => None,
    };
    let arch = s("general.architecture").context("GGUF has no general.architecture")?;
    let int = |k: &str| match map.get(&format!("{arch}.{k}")) {
        Some(Value::Int(n)) => Some(*n),
        Some(Value::Ints(v)) => v.iter().copied().max(),
        _ => None,
    };
    let block_count = int("block_count").unwrap_or(0).min(4096) as u32;
    let embedding_length = int("embedding_length").unwrap_or(0);
    let heads = int("attention.head_count").unwrap_or(0);
    let head_count_kv: Vec<u32> = match map.get(&format!("{arch}.attention.head_count_kv")) {
        Some(Value::Ints(v)) => v.iter().map(|&x| x.min(4096) as u32).collect(),
        Some(Value::Int(n)) => vec![(*n).min(4096) as u32; block_count as usize],
        _ => vec![heads.min(4096) as u32; block_count as usize],
    };
    let head_dim = if heads > 0 { embedding_length / heads } else { 0 };
    let hybrid = head_count_kv.contains(&0) || map.keys().any(|k| k.contains(".ssm.") || k.contains(".rwkv."));
    Ok(GgufInfo {
        name: s("general.name"),
        general_type: s("general.type"),
        size_label: s("general.size_label"),
        block_count,
        context_length: int("context_length").unwrap_or(0),
        embedding_length,
        head_count_kv,
        key_length: int("attention.key_length").unwrap_or(head_dim),
        value_length: int("attention.value_length").unwrap_or(head_dim),
        expert_count: int("expert_count").unwrap_or(0) as u32,
        expert_used_count: int("expert_used_count").unwrap_or(0) as u32,
        has_chat_template,
        parameter_count: match map.get("general.parameter_count") {
            Some(Value::Int(n)) => Some(*n),
            _ => None,
        },
        hybrid,
        architecture: arch,
    })
}

pub fn read_file(path: &std::path::Path) -> Result<GgufInfo> {
    let f = std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    parse(std::io::BufReader::with_capacity(1 << 20, f))
}
