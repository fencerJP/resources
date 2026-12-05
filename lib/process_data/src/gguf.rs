use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GgufMetaValue {
    UInt(u64),
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    UIntArray(Vec<u64>),
}

impl GgufMetaValue {
    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::UInt(v) => Some(*v),
            Self::Int(v) if *v >= 0 => Some(*v as u64),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GgufSummary {
    pub path: String,
    pub file_size: u64,
    pub name: String,
    pub arch: String,
    pub kind: String,
    pub quant: String,
    pub params_label: String,
    pub n_params: u64,
    pub n_layers: u32,
    pub ctx_train: Option<u64>,
    pub sliding_window: Option<u64>,
    pub tensor_bytes: u64,
    pub token_embd_bytes: u64,
    pub output_bytes: u64,
    pub gpu_weights_all_layers: u64,
    pub kv_bytes_per_token_f16: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct GgufInfo {
    pub path: String,
    pub file_size: u64,
    pub version: u32,
    pub metadata: HashMap<String, GgufMetaValue>,
    pub n_params: u64,
    pub tensor_bytes: u64,
    pub layer_bytes: BTreeMap<u32, u64>,
    pub token_embd_bytes: u64,
    pub output_bytes: u64,
    pub other_bytes: u64,
}

impl GgufInfo {
    #[must_use]
    pub fn arch(&self) -> &str {
        self.metadata
            .get("general.architecture")
            .and_then(GgufMetaValue::as_str)
            .unwrap_or("?")
    }

    #[must_use]
    pub fn meta(&self, suffix: &str) -> Option<&GgufMetaValue> {
        let arch = self.arch();
        self.metadata.get(&format!("{arch}.{suffix}"))
    }

    #[must_use]
    pub fn name(&self) -> String {
        self.metadata
            .get("general.name")
            .and_then(GgufMetaValue::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                Path::new(&self.path)
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| self.path.clone())
            })
    }

    #[must_use]
    pub fn quant(&self) -> String {
        let Some(ft) = self
            .metadata
            .get("general.file_type")
            .and_then(GgufMetaValue::as_u64)
        else {
            return "?".to_string();
        };
        file_type_name(ft as u32)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("type{ft}"))
    }

    #[must_use]
    pub fn n_layers(&self) -> u32 {
        self.meta("block_count")
            .and_then(GgufMetaValue::as_u64)
            .unwrap_or(self.layer_bytes.len() as u64) as u32
    }

    #[must_use]
    pub fn ctx_train(&self) -> Option<u64> {
        self.meta("context_length").and_then(GgufMetaValue::as_u64)
    }

    #[must_use]
    pub fn sliding_window(&self) -> Option<u64> {
        self.meta("attention.sliding_window")
            .and_then(GgufMetaValue::as_u64)
    }

    #[must_use]
    pub fn causal(&self) -> bool {
        self.meta("attention.causal")
            .and_then(GgufMetaValue::as_bool)
            .unwrap_or(true)
    }

    #[must_use]
    pub fn kind(&self) -> &'static str {
        let general_type = self
            .metadata
            .get("general.type")
            .and_then(GgufMetaValue::as_str)
            .unwrap_or("model");
        if self.arch() == "clip" || general_type == "mmproj" {
            return "vision projector";
        }
        if general_type == "adapter" {
            return "LoRA adapter";
        }
        if self.meta("decision.type").is_some() {
            return "decision model";
        }
        if let Some(pooling) = self.meta("pooling_type").and_then(GgufMetaValue::as_u64) {
            return if pooling == 4 {
                "reranker"
            } else {
                "embedding model"
            };
        }
        if self.metadata.keys().any(|k| k.starts_with("stt.")) {
            return "speech model";
        }
        if self.n_layers() > 0 && self.ctx_train().is_some() && self.causal() {
            return "LLM";
        }
        "model"
    }

    #[must_use]
    pub fn params_label(&self) -> String {
        let n = self.n_params as f64;
        if n >= 1e9 {
            format!("{:.1}B", n / 1e9)
        } else if n >= 1e6 {
            format!("{:.0}M", n / 1e6)
        } else {
            self.n_params.to_string()
        }
    }

    #[must_use]
    pub fn gpu_weight_bytes(&self, n_gpu_layers: Option<i32>) -> u64 {
        let l = self.n_layers().max(self.layer_bytes.len() as u32);
        let ngl = match n_gpu_layers {
            None => l + 1,
            Some(v) if v < 0 => l + 1,
            Some(v) => v as u32,
        };
        if ngl == 0 {
            return 0;
        }
        let first_gpu = l.saturating_sub(ngl);
        let mut total: u64 = self
            .layer_bytes
            .iter()
            .filter(|&(&idx, _)| idx >= first_gpu)
            .map(|(_, &b)| b)
            .sum();
        if ngl > l {
            total = total.saturating_add(self.output_bytes);
        }
        if self.layer_bytes.is_empty() {
            total = self.tensor_bytes;
        }
        total
    }

    #[must_use]
    pub fn kv_bytes_per_token(&self, type_bytes: f64) -> Option<u64> {
        let l = self.n_layers() as usize;
        if l == 0 {
            return None;
        }
        let n_head = match self.meta("attention.head_count") {
            Some(GgufMetaValue::UInt(v)) => Some(*v),
            Some(GgufMetaValue::UIntArray(arr)) => arr.iter().copied().max(),
            _ => None,
        };
        let n_embd = self
            .meta("embedding_length")
            .and_then(GgufMetaValue::as_u64);
        let head_dim = match (n_embd, n_head) {
            (Some(e), Some(h)) if h > 0 => Some(e / h),
            _ => None,
        };
        let k_len = self
            .meta("attention.key_length")
            .and_then(GgufMetaValue::as_u64)
            .or(head_dim)?;
        let v_len = self
            .meta("attention.value_length")
            .and_then(GgufMetaValue::as_u64)
            .or(head_dim)?;
        if k_len == 0 || v_len == 0 {
            return None;
        }

        let per_layer: Vec<u64> = match self.meta("attention.head_count_kv") {
            Some(GgufMetaValue::UInt(v)) => vec![*v; l],
            Some(GgufMetaValue::UIntArray(arr)) => arr.iter().copied().take(l).collect(),
            None => vec![n_head?; l],
            _ => return None,
        };

        let mut elems: u64 = per_layer
            .into_iter()
            .map(|h| h.saturating_mul(k_len + v_len))
            .sum();
        if let Some(interval) = self
            .meta("full_attention_interval")
            .and_then(GgufMetaValue::as_u64)
            .filter(|&iv| iv > 1)
        {
            elems /= interval;
        }
        if elems == 0 {
            return None;
        }
        Some((elems as f64 * type_bytes) as u64)
    }

    #[must_use]
    pub fn to_summary(&self) -> GgufSummary {
        GgufSummary {
            path: self.path.clone(),
            file_size: self.file_size,
            name: self.name(),
            arch: self.arch().to_string(),
            kind: self.kind().to_string(),
            quant: self.quant(),
            params_label: self.params_label(),
            n_params: self.n_params,
            n_layers: self.n_layers(),
            ctx_train: self.ctx_train(),
            sliding_window: self.sliding_window(),
            tensor_bytes: self.tensor_bytes,
            token_embd_bytes: self.token_embd_bytes,
            output_bytes: self.output_bytes,
            gpu_weights_all_layers: self.gpu_weight_bytes(None),
            kv_bytes_per_token_f16: self.kv_bytes_per_token(2.0),
        }
    }
}

fn file_type_name(ft: u32) -> Option<&'static str> {
    match ft {
        0 => Some("F32"),
        1 => Some("F16"),
        2 => Some("Q4_0"),
        3 => Some("Q4_1"),
        7 => Some("Q8_0"),
        8 => Some("Q5_0"),
        9 => Some("Q5_1"),
        10 => Some("Q2_K"),
        11 => Some("Q3_K_S"),
        12 => Some("Q3_K_M"),
        13 => Some("Q3_K_L"),
        14 => Some("Q4_K_S"),
        15 => Some("Q4_K_M"),
        16 => Some("Q5_K_S"),
        17 => Some("Q5_K_M"),
        18 => Some("Q6_K"),
        19 => Some("IQ2_XXS"),
        20 => Some("IQ2_XS"),
        21 => Some("Q2_K_S"),
        22 => Some("IQ3_XS"),
        23 => Some("IQ3_XXS"),
        24 => Some("IQ1_S"),
        25 => Some("IQ4_NL"),
        26 => Some("IQ3_S"),
        27 => Some("IQ3_M"),
        28 => Some("IQ2_S"),
        29 => Some("IQ2_M"),
        30 => Some("IQ4_XS"),
        31 => Some("IQ1_M"),
        32 => Some("BF16"),
        36 => Some("TQ1_0"),
        37 => Some("TQ2_0"),
        38 => Some("MXFP4_MOE"),
        _ => None,
    }
}

struct GgufReader<R: Read + Seek> {
    r: R,
    version: u32,
}

impl<R: Read + Seek> GgufReader<R> {
    fn read_u8(&mut self) -> std::io::Result<u8> {
        let mut b = [0u8; 1];
        self.r.read_exact(&mut b)?;
        Ok(b[0])
    }

    fn read_i8(&mut self) -> std::io::Result<i8> {
        Ok(self.read_u8()? as i8)
    }

    fn read_u16(&mut self) -> std::io::Result<u16> {
        let mut b = [0u8; 2];
        self.r.read_exact(&mut b)?;
        Ok(u16::from_le_bytes(b))
    }

    fn read_i16(&mut self) -> std::io::Result<i16> {
        let mut b = [0u8; 2];
        self.r.read_exact(&mut b)?;
        Ok(i16::from_le_bytes(b))
    }

    fn read_u32(&mut self) -> std::io::Result<u32> {
        let mut b = [0u8; 4];
        self.r.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn read_i32(&mut self) -> std::io::Result<i32> {
        let mut b = [0u8; 4];
        self.r.read_exact(&mut b)?;
        Ok(i32::from_le_bytes(b))
    }

    fn read_f32(&mut self) -> std::io::Result<f32> {
        let mut b = [0u8; 4];
        self.r.read_exact(&mut b)?;
        Ok(f32::from_le_bytes(b))
    }

    fn read_u64(&mut self) -> std::io::Result<u64> {
        let mut b = [0u8; 8];
        self.r.read_exact(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    fn read_i64(&mut self) -> std::io::Result<i64> {
        let mut b = [0u8; 8];
        self.r.read_exact(&mut b)?;
        Ok(i64::from_le_bytes(b))
    }

    fn read_f64(&mut self) -> std::io::Result<f64> {
        let mut b = [0u8; 8];
        self.r.read_exact(&mut b)?;
        Ok(f64::from_le_bytes(b))
    }

    fn read_length(&mut self) -> std::io::Result<u64> {
        if self.version >= 2 {
            self.read_u64()
        } else {
            Ok(self.read_u32()? as u64)
        }
    }

    fn read_string(&mut self) -> std::io::Result<String> {
        let len = self.read_length()?;
        if len > 16 * 1024 * 1024 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "GGUF string too large",
            ));
        }
        let mut buf = vec![0u8; len as usize];
        self.r.read_exact(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    fn skip_string(&mut self) -> std::io::Result<()> {
        let len = self.read_length()?;
        self.r.seek(SeekFrom::Current(len as i64))?;
        Ok(())
    }

    fn scalar_size(vtype: u32) -> Option<usize> {
        match vtype {
            0 | 1 | 7 => Some(1),
            2 | 3 => Some(2),
            4..=6 => Some(4),
            10..=12 => Some(8),
            _ => None,
        }
    }

    fn read_value(&mut self, vtype: u32) -> std::io::Result<GgufMetaValue> {
        match vtype {
            0 => Ok(GgufMetaValue::UInt(self.read_u8()? as u64)),
            1 => Ok(GgufMetaValue::Int(self.read_i8()? as i64)),
            2 => Ok(GgufMetaValue::UInt(self.read_u16()? as u64)),
            3 => Ok(GgufMetaValue::Int(self.read_i16()? as i64)),
            4 => Ok(GgufMetaValue::UInt(self.read_u32()? as u64)),
            5 => Ok(GgufMetaValue::Int(self.read_i32()? as i64)),
            6 => Ok(GgufMetaValue::Float(self.read_f32()? as f64)),
            7 => Ok(GgufMetaValue::Bool(self.read_u8()? != 0)),
            8 => Ok(GgufMetaValue::Str(self.read_string()?)),
            9 => {
                let etype = self.read_u32()?;
                let n = self.read_length()?;
                if let Some(sz) = Self::scalar_size(etype) {
                    if n <= 4096 && (etype == 0 || etype == 2 || etype == 4 || etype == 10) {
                        let mut out = Vec::with_capacity(n as usize);
                        for _ in 0..n {
                            let val = match etype {
                                0 => self.read_u8()? as u64,
                                2 => self.read_u16()? as u64,
                                4 => self.read_u32()? as u64,
                                10 => self.read_u64()?,
                                _ => 0,
                            };
                            out.push(val);
                        }
                        return Ok(GgufMetaValue::UIntArray(out));
                    }
                    let skip_bytes = (sz as u64).saturating_mul(n);
                    self.r.seek(SeekFrom::Current(skip_bytes as i64))?;
                    return Ok(GgufMetaValue::Str(format!("<array[{n}]>")));
                }
                if etype == 8 {
                    for _ in 0..n {
                        self.skip_string()?;
                    }
                    return Ok(GgufMetaValue::Str(format!("<string[{n}]>")));
                }
                for _ in 0..n {
                    let _ = self.read_value(etype)?;
                }
                Ok(GgufMetaValue::Str(format!("<array[{n}]>")))
            }
            10 => Ok(GgufMetaValue::UInt(self.read_u64()?)),
            11 => Ok(GgufMetaValue::Int(self.read_i64()?)),
            12 => Ok(GgufMetaValue::Float(self.read_f64()?)),
            _ => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown GGUF value type {vtype}"),
            )),
        }
    }
}

static GGUF_CACHE: LazyLock<Mutex<HashMap<(String, u64, u64), Option<GgufInfo>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[must_use]
pub fn read_gguf<P: AsRef<Path>>(path: P) -> Option<GgufInfo> {
    let path_ref = path.as_ref();
    let meta = std::fs::metadata(path_ref).ok()?;
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let key = (path_ref.to_string_lossy().to_string(), size, mtime);

    if let Ok(guard) = GGUF_CACHE.lock()
        && let Some(cached) = guard.get(&key)
    {
        return cached.clone();
    }

    let parsed = parse_gguf_uncached(path_ref, size);
    if let Ok(mut guard) = GGUF_CACHE.lock() {
        if guard.len() >= 64 {
            guard.clear();
        }
        guard.insert(key, parsed.clone());
    }
    parsed
}

fn parse_gguf_uncached(path: &Path, size: u64) -> Option<GgufInfo> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);

    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic).ok()?;
    if &magic != b"GGUF" {
        return None;
    }

    let mut v_bytes = [0u8; 4];
    reader.read_exact(&mut v_bytes).ok()?;
    let version = u32::from_le_bytes(v_bytes);

    let mut r = GgufReader { r: reader, version };
    let n_tensors = r.read_length().ok()?;
    let n_kv = r.read_length().ok()?;
    if n_tensors > 200_000 || n_kv > 100_000 {
        return None;
    }

    let mut metadata = HashMap::new();
    for _ in 0..n_kv {
        let key = r.read_string().ok()?;
        let vtype = r.read_u32().ok()?;
        let val = r.read_value(vtype).ok()?;
        metadata.insert(key, val);
    }

    let mut tensors: Vec<(u64, String, u64)> = Vec::with_capacity(n_tensors as usize);
    for _ in 0..n_tensors {
        let name = r.read_string().ok()?;
        let n_dims = r.read_u32().ok()?;
        if n_dims > 16 {
            return None;
        }
        let mut n_elems = 1u64;
        for _ in 0..n_dims {
            let dim = r.read_length().ok()?;
            n_elems = n_elems.saturating_mul(dim);
        }
        let _ggml_type = r.read_u32().ok()?;
        let offset = r.read_u64().ok()?;
        tensors.push((offset, name, n_elems));
    }

    let align = metadata
        .get("general.alignment")
        .and_then(GgufMetaValue::as_u64)
        .unwrap_or(32)
        .max(1);
    let stream_pos = r.r.stream_position().ok()?;
    let data_start = stream_pos.saturating_add(align - 1) / align * align;

    tensors.sort_by_key(|t| t.0);

    let mut info = GgufInfo {
        path: path.to_string_lossy().to_string(),
        file_size: size,
        version,
        metadata,
        n_params: 0,
        tensor_bytes: 0,
        layer_bytes: BTreeMap::new(),
        token_embd_bytes: 0,
        output_bytes: 0,
        other_bytes: 0,
    };

    let mut names = HashSet::new();
    for i in 0..tensors.len() {
        let (offset, ref name, n_elems) = tensors[i];
        let end = if i + 1 < tensors.len() {
            tensors[i + 1].0
        } else {
            size.saturating_sub(data_start)
        };
        let nbytes = end.saturating_sub(offset);
        info.n_params = info.n_params.saturating_add(n_elems);
        info.tensor_bytes = info.tensor_bytes.saturating_add(nbytes);
        names.insert(name.as_str());

        if let Some(rest) = name.strip_prefix("blk.")
            && let Some((idx_str, _)) = rest.split_once('.')
            && let Ok(idx) = idx_str.parse::<u32>()
        {
            *info.layer_bytes.entry(idx).or_insert(0) += nbytes;
        } else if name.starts_with("token_embd.") {
            info.token_embd_bytes = info.token_embd_bytes.saturating_add(nbytes);
        } else if name.starts_with("output") {
            info.output_bytes = info.output_bytes.saturating_add(nbytes);
        } else {
            info.other_bytes = info.other_bytes.saturating_add(nbytes);
        }
    }

    if !names.contains("output.weight") && !info.layer_bytes.is_empty() {
        info.output_bytes = info.output_bytes.saturating_add(info.token_embd_bytes);
    }

    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_real_host_gguf_models() {
        let candidates = [
            "/opt/models/Qwen-3.5-4B/Qwen3.5-4B-IQ4_NL.gguf",
            "/opt/models/Qwen-3.5-4B/mmproj-BF16.gguf",
            "/opt/models/qwen3.5-0.8b/Qwen3.5-0.8B-Q4_K_M.gguf",
            "/opt/models/nomic-embed-text-v1.5/nomic-embed-text-v1.5.Q8_0.gguf",
        ];

        let mut parsed_count = 0;
        for path in candidates {
            if Path::new(path).exists() {
                let info = read_gguf(path).expect("Failed to parse existing GGUF file");
                let summary = info.to_summary();
                eprintln!(
                    "Parsed GGUF {}: name={}, arch={}, kind={}, quant={}, params={}, layers={}, weights={} MiB, kv_f16={:?} B/tok",
                    path,
                    summary.name,
                    summary.arch,
                    summary.kind,
                    summary.quant,
                    summary.params_label,
                    summary.n_layers,
                    summary.gpu_weights_all_layers / (1024 * 1024),
                    summary.kv_bytes_per_token_f16
                );
                assert!(summary.tensor_bytes > 0);
                parsed_count += 1;
            }
        }
        if Path::new("/opt/models/Qwen-3.5-4B/Qwen3.5-4B-IQ4_NL.gguf").exists() {
            assert!(parsed_count >= 2);
        }
    }
}
