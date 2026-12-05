use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use process_data::ProcessData;
use serde_json::Value;

#[derive(Debug, Clone, Default)]
pub struct LlamaSlotSummary {
    pub total_slots: usize,
    pub busy_slots: usize,
    pub n_ctx: u64,
    pub last_prompt_tokens: u64,
    pub last_decoded_tokens: u64,
}

#[derive(Debug, Clone, Default)]
pub struct LlamaModelTelemetry {
    pub model_id: String,
    pub status: String, // "loaded", "unloaded", "loading"
    pub router_port: u16,
    pub worker_port: Option<u16>,
    pub model_path: Option<String>,
    pub model_ftype: Option<String>,
    pub build_info: Option<String>,
    pub modalities: Vec<String>,
    pub is_sleeping: bool,
    pub slots: Option<LlamaSlotSummary>,
    pub target_v100_cuda: bool,
}

#[derive(Debug, Clone, Default)]
pub struct LlamaServerInstance {
    pub port: u16,
    pub is_router: bool,
    pub build_info: String,
    pub max_instances: Option<u64>,
    pub models_autoload: bool,
    pub target_v100_cuda: bool,
    pub loaded_count: usize,
    pub total_presets: usize,
    pub models: Vec<LlamaModelTelemetry>,
}

#[derive(Debug, Clone, Default)]
pub struct LlamaProbeSnapshot {
    pub servers: Vec<LlamaServerInstance>,
    /// Keyed by model alias/id (lowercase) -> live telemetry
    pub by_model_alias: HashMap<String, LlamaModelTelemetry>,
    /// Keyed by worker port -> live telemetry
    pub by_worker_port: HashMap<u16, LlamaModelTelemetry>,
}

static PROBE_CACHE: LazyLock<Mutex<Option<(Instant, LlamaProbeSnapshot)>>> =
    LazyLock::new(|| Mutex::new(None));

#[must_use]
pub fn probe_llama_servers(processes: &[ProcessData]) -> LlamaProbeSnapshot {
    if let Ok(guard) = PROBE_CACHE.lock()
        && let Some((last_time, ref snapshot)) = *guard
        && last_time.elapsed() < Duration::from_millis(1800)
    {
        return snapshot.clone();
    }

    let mut candidate_ports = BTreeSet::new();
    let mut port_is_v100: HashMap<u16, bool> = HashMap::new();

    for p in processes {
        if let Some(ref ai) = p.ai_info
            && let Some(port) = ai.server_port
            && port > 0
        {
            candidate_ports.insert(port);
            let is_v100 = p.commandline.contains("v100")
                || p.commandline.contains("cuda")
                || p.gpu_usage_stats.values().any(|s| {
                    matches!(s, process_data::gpu_usage::GpuUsageStats::NvidiaStats { .. })
                });
            port_is_v100
                .entry(port)
                .and_modify(|v| *v |= is_v100)
                .or_insert(is_v100);
        }
    }

    let mut snapshot = LlamaProbeSnapshot::default();

    for port in candidate_ports {
        let target_v100_cuda = port_is_v100.get(&port).copied().unwrap_or(false);
        if let Some(instance) = probe_single_port(port, target_v100_cuda) {
            for m in &instance.models {
                if m.status == "loaded" {
                    snapshot
                        .by_model_alias
                        .insert(m.model_id.to_ascii_lowercase(), m.clone());
                    if let Some(wp) = m.worker_port {
                        snapshot.by_worker_port.insert(wp, m.clone());
                    }
                }
            }
            snapshot.servers.push(instance);
        }
    }

    if let Ok(mut guard) = PROBE_CACHE.lock() {
        *guard = Some((Instant::now(), snapshot.clone()));
    }

    snapshot
}

fn decode_chunked_body(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len());
    let mut pos = 0;
    while pos < raw.len() {
        let line_end = raw[pos..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .map(|p| pos + p)?;
        let size_str = std::str::from_utf8(&raw[pos..line_end])
            .ok()?
            .split(';')
            .next()?
            .trim();
        let chunk_size = usize::from_str_radix(size_str, 16).ok()?;
        pos = line_end + 2;
        if chunk_size == 0 {
            break;
        }
        if pos + chunk_size > raw.len() {
            return None;
        }
        out.extend_from_slice(&raw[pos..pos + chunk_size]);
        pos += chunk_size;
        if pos + 2 <= raw.len() && &raw[pos..pos + 2] == b"\r\n" {
            pos += 2;
        }
    }
    Some(out)
}

fn http_get_json(port: u16, path: &str) -> Option<Value> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(150)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(150)));

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;

    let mut response = Vec::with_capacity(16 * 1024);
    stream
        .take(512 * 1024)
        .read_to_end(&mut response)
        .ok()?;

    let header_end = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)?;
    let header_str = std::str::from_utf8(&response[..header_end]).ok()?;
    let first_line = header_str.lines().next()?;
    if !first_line.contains("200") {
        return None;
    }

    let body = &response[header_end..];
    if header_str
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        let decoded = decode_chunked_body(body)?;
        serde_json::from_slice(&decoded).ok()
    } else {
        serde_json::from_slice(body).ok()
    }
}

fn parse_slots_json(slots_val: &Value) -> Option<LlamaSlotSummary> {
    let arr = slots_val.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let total_slots = arr.len();
    let mut busy_slots = 0;
    let mut n_ctx = 0;
    let mut last_prompt_tokens = 0;
    let mut last_decoded_tokens = 0;

    for slot in arr {
        if slot
            .get("is_processing")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            busy_slots += 1;
        }
        if let Some(c) = slot.get("n_ctx").and_then(Value::as_u64) {
            n_ctx = n_ctx.max(c);
        }
        if let Some(pt) = slot.get("n_prompt_tokens").and_then(Value::as_u64) {
            last_prompt_tokens = last_prompt_tokens.max(pt);
        }
        if let Some(next_tok) = slot.get("next_token").and_then(Value::as_array)
            && let Some(first) = next_tok.first()
            && let Some(dec) = first.get("n_decoded").and_then(Value::as_u64)
        {
            last_decoded_tokens = last_decoded_tokens.max(dec);
        }
    }

    Some(LlamaSlotSummary {
        total_slots,
        busy_slots,
        n_ctx,
        last_prompt_tokens,
        last_decoded_tokens,
    })
}

fn encode_query_param(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
fn extract_modalities(props: &Value) -> Vec<String> {
    let mut mods = Vec::new();
    if let Some(m) = props.get("modalities").and_then(Value::as_object) {
        for (k, v) in m {
            if v.as_bool().unwrap_or(false) {
                mods.push(k.clone());
            }
        }
    }
    mods.sort();
    mods
}

fn probe_single_port(port: u16, mut target_v100_cuda: bool) -> Option<LlamaServerInstance> {
    let props = http_get_json(port, "/props")?;
    let role = props
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("worker");
    let build_info = props
        .get("build_info")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    if role == "router" {
        let max_instances = props.get("max_instances").and_then(Value::as_u64);
        let models_autoload = props
            .get("models_autoload")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let mut models = Vec::new();
        let mut loaded_count = 0;

        if let Some(models_resp) = http_get_json(port, "/models")
            && let Some(data_arr) = models_resp.get("data").and_then(Value::as_array)
        {
            for item in data_arr {
                let Some(id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let status_obj = item.get("status");
                let status = status_obj
                    .and_then(|s| s.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();

                let mut worker_port = None;
                let mut model_path = None;
                let mut item_v100 = target_v100_cuda;

                if let Some(args) = status_obj
                    .and_then(|s| s.get("args"))
                    .and_then(Value::as_array)
                {
                    let str_args: Vec<&str> = args.iter().filter_map(Value::as_str).collect();
                    let mut idx = 0;
                    while idx < str_args.len() {
                        match str_args[idx] {
                            "--port" => {
                                if let Some(p_str) = str_args.get(idx + 1) {
                                    worker_port = p_str.parse::<u16>().ok().filter(|&p| p > 0);
                                    idx += 1;
                                }
                            }
                            "--model" | "-m" => {
                                if let Some(m_str) = str_args.get(idx + 1) {
                                    model_path = Some((*m_str).to_string());
                                    idx += 1;
                                }
                            }
                            "--v100-oculink" => {
                                item_v100 = true;
                                target_v100_cuda = true;
                            }
                            _ => {}
                        }
                        idx += 1;
                    }
                }

                let mut model_ftype = None;
                let mut modalities = Vec::new();
                let mut is_sleeping = false;
                let mut slots = None;

                if status == "loaded" {
                    loaded_count += 1;
                    let encoded_id = encode_query_param(id);
                    if let Some(m_props) =
                        http_get_json(port, &format!("/props?model={encoded_id}"))
                    {
                        model_ftype = m_props
                            .get("model_ftype")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                        if model_path.is_none() {
                            model_path = m_props
                                .get("model_path")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned);
                        }
                        modalities = extract_modalities(&m_props);
                        is_sleeping = m_props
                            .get("is_sleeping")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                    }
                    if let Some(m_slots) =
                        http_get_json(port, &format!("/slots?model={encoded_id}"))
                    {
                        slots = parse_slots_json(&m_slots);
                    }
                }

                models.push(LlamaModelTelemetry {
                    model_id: id.to_string(),
                    status,
                    router_port: port,
                    worker_port,
                    model_path,
                    model_ftype,
                    build_info: Some(build_info.clone()),
                    modalities,
                    is_sleeping,
                    slots,
                    target_v100_cuda: item_v100,
                });
            }
        }

        models.sort_by(|a, b| {
            let a_loaded = a.status == "loaded";
            let b_loaded = b.status == "loaded";
            b_loaded
                .cmp(&a_loaded)
                .then_with(|| a.model_id.cmp(&b.model_id))
        });

        let total_presets = models.len();
        Some(LlamaServerInstance {
            port,
            is_router: true,
            build_info,
            max_instances,
            models_autoload,
            target_v100_cuda,
            loaded_count,
            total_presets,
            models,
        })
    } else {
        let model_id = props
            .get("model_alias")
            .and_then(Value::as_str)
            .unwrap_or("llama-server")
            .to_string();
        let model_path = props
            .get("model_path")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let model_ftype = props
            .get("model_ftype")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let modalities = extract_modalities(&props);
        let is_sleeping = props
            .get("is_sleeping")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let slots = http_get_json(port, "/slots").and_then(|v| parse_slots_json(&v));

        let telemetry = LlamaModelTelemetry {
            model_id,
            status: "loaded".to_string(),
            router_port: port,
            worker_port: Some(port),
            model_path,
            model_ftype,
            build_info: Some(build_info.clone()),
            modalities,
            is_sleeping,
            slots,
            target_v100_cuda,
        };

        Some(LlamaServerInstance {
            port,
            is_router: false,
            build_info,
            max_instances: Some(1),
            models_autoload: false,
            target_v100_cuda,
            loaded_count: 1,
            total_presets: 1,
            models: vec![telemetry],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_live_llama_server_probing() {
        for port in [9090u16, 9091u16] {
            if let Some(instance) = probe_single_port(port, port == 9091) {
                eprintln!(
                    "Probed llama-server on port {}: is_router={}, build={}, loaded={}/{}",
                    instance.port,
                    instance.is_router,
                    instance.build_info,
                    instance.loaded_count,
                    instance.total_presets
                );
                for m in instance.models.iter().take(5) {
                    eprintln!(
                        "  Model {}: status={}, worker_port={:?}, ftype={:?}, modalities={:?}, slots={:?}",
                        m.model_id, m.status, m.worker_port, m.model_ftype, m.modalities, m.slots
                    );
                }
                assert!(!instance.build_info.is_empty());
            }
        }
    }
}
