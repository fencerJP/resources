use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use crate::gguf::{GgufSummary, read_gguf};
use crate::gpu_usage::{GpuIdentifier, GpuUsageStats};

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AiProcessInfo {
    pub category: String,
    pub kind_label: String,
    pub runtime_label: String,
    pub model_name: Option<String>,
    pub model_path: Option<String>,
    pub mmproj_path: Option<String>,
    pub primary_gguf: Option<GgufSummary>,
    pub mmproj_gguf: Option<GgufSummary>,
    pub ctx_tokens: Option<u64>,
    pub n_gpu_layers: Option<i32>,
    pub kv_type_k: String,
    pub kv_type_v: String,
    pub server_port: Option<u16>,
    pub is_router: bool,
    pub weights_vram_bytes: u64,
    pub mmproj_vram_bytes: u64,
    pub kv_cache_vram_bytes: u64,
    pub compute_vram_bytes: u64,
    pub runtime_overhead_bytes: u64,
    pub whats_inside: String,
}

#[derive(Clone)]
struct CachedAiScan {
    total_gpu_bytes: u64,
    commandline: String,
    info: AiProcessInfo,
}

static AI_SCAN_CACHE: LazyLock<Mutex<HashMap<libc::pid_t, CachedAiScan>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const KV_TYPE_BYTES: &[(&str, f64)] = &[
    ("f32", 4.0),
    ("f16", 2.0),
    ("bf16", 2.0),
    ("q8_0", 1.0625),
    ("q5_0", 0.6875),
    ("q5_1", 0.75),
    ("q4_0", 0.5625),
    ("q4_1", 0.625),
    ("iq4_nl", 0.5625),
];

fn kv_elem_bytes(kv_type: &str) -> f64 {
    let lower = kv_type.to_ascii_lowercase();
    for &(name, bytes) in KV_TYPE_BYTES {
        if name == lower {
            return bytes;
        }
    }
    2.0
}

#[must_use]
pub fn inspect_process_ai(
    pid: libc::pid_t,
    comm: &str,
    commandline: &str,
    gpu_stats: & std::collections::BTreeMap<GpuIdentifier, GpuUsageStats>,
    has_npu: bool,
) -> Option<AiProcessInfo> {
    let total_gpu_bytes: u64 = gpu_stats.values().filter_map(GpuUsageStats::mem_bytes).sum();
    let any_kfd = gpu_stats.values().any(GpuUsageStats::is_kfd);
    let has_gpu_entry = !gpu_stats.is_empty();

    let comm_lower = comm.to_ascii_lowercase();
    let cmd_lower = commandline.to_ascii_lowercase();
    if matches!(
        comm_lower.as_str(),
        "docker-init" | "tini" | "dumb-init" | "containerd-shim"
    ) && !has_gpu_entry
    {
        return None;
    }
    let is_ai_candidate_name = comm_lower.contains("llama")
        || comm_lower.contains("ollama")
        || comm_lower.contains("vllm")
        || comm_lower.contains("kobold")
        || comm_lower.contains("whisper")
        || comm_lower.contains("comfy")
        || cmd_lower.contains("llama-server")
        || cmd_lower.contains("llama-cli")
        || cmd_lower.contains("comfyui")
        || cmd_lower.contains("immich_ml")
        || cmd_lower.contains(".gguf");

    if !has_gpu_entry && !has_npu && !is_ai_candidate_name {
        return None;
    }

    if let Ok(guard) = AI_SCAN_CACHE.lock()
        && let Some(cached) = guard.get(&pid)
    {
        let diff = cached.total_gpu_bytes.abs_diff(total_gpu_bytes);
        if cached.commandline == commandline && diff < 32 * 1024 * 1024 {
            return Some(cached.info.clone());
        }
    }

    let info = compute_ai_process_info(
        pid,
        comm,
        commandline,
        total_gpu_bytes,
        any_kfd,
        gpu_stats,
        has_npu,
    );

    if let Ok(mut guard) = AI_SCAN_CACHE.lock() {
        if guard.len() > 512 {
            guard.clear();
        }
        guard.insert(
            pid,
            CachedAiScan {
                total_gpu_bytes,
                commandline: commandline.to_string(),
                info: info.clone(),
            },
        );
    }

    Some(info)
}

fn resolve_container_path(pid: libc::pid_t, raw_path: &str) -> PathBuf {
    let direct = PathBuf::from(raw_path);
    if direct.exists() {
        return direct;
    }

    let proc_root = PathBuf::from(format!("/proc/{pid}/root/{}", raw_path.trim_start_matches('/')));
    if proc_root.exists() {
        return proc_root;
    }

    // Fallback: parse world-readable /proc/<pid>/mountinfo for bind mounts (e.g. /opt/models -> /models)
    let mountinfo_path = if Path::new(&format!("/proc/{pid}/mountinfo")).exists() {
        format!("/proc/{pid}/mountinfo")
    } else {
        format!("/run/host/proc/{pid}/mountinfo")
    };
    if let Ok(mountinfo) = std::fs::read_to_string(mountinfo_path) {
        for line in mountinfo.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() >= 5 {
                let root_dir = fields[3];
                let mount_point = fields[4];
                if mount_point != "/"
                    && (raw_path == mount_point
                        || raw_path.starts_with(&format!("{mount_point}/")))
                {
                    let suffix = raw_path.strip_prefix(mount_point).unwrap_or("");
                    let translated = PathBuf::from(format!("{root_dir}{suffix}"));
                    if translated.exists() {
                        return translated;
                    }
                    let host_translated = PathBuf::from(format!("/run/host{root_dir}{suffix}"));
                    if host_translated.exists() {
                        return host_translated;
                    }
                }
            }
        }
    }

    if let Some(rest) = raw_path.strip_prefix("/models/") {
        for prefix in ["/opt/models/", "/run/host/opt/models/"] {
            let candidate = PathBuf::from(format!("{prefix}{rest}"));
            if candidate.exists() {
                return candidate;
            }
        }
    }

    direct
}

struct ParsedCli {
    model_path: Option<String>,
    mmproj_path: Option<String>,
    alias: Option<String>,
    ctx_size: Option<u64>,
    n_gpu_layers: Option<i32>,
    kv_type_k: String,
    kv_type_v: String,
    port: Option<u16>,
    is_router: bool,
    is_embedding_flag: bool,
    no_kv_offload: bool,
}

fn parse_cli_args(commandline: &str) -> ParsedCli {
    let tokens: Vec<&str> = if commandline.contains('\0') {
        commandline.split('\0').filter(|s| !s.is_empty()).collect()
    } else {
        commandline.split_whitespace().collect()
    };

    let mut out = ParsedCli {
        model_path: None,
        mmproj_path: None,
        alias: None,
        ctx_size: None,
        n_gpu_layers: None,
        kv_type_k: "f16".to_string(),
        kv_type_v: "f16".to_string(),
        port: None,
        is_router: false,
        is_embedding_flag: false,
        no_kv_offload: false,
    };

    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        let next = tokens.get(i + 1).copied();
        match tok {
            "-m" | "--model" => {
                if let Some(val) = next {
                    out.model_path = Some(val.to_string());
                    i += 1;
                }
            }
            "--mmproj" => {
                if let Some(val) = next {
                    out.mmproj_path = Some(val.to_string());
                    i += 1;
                }
            }
            "-a" | "--alias" => {
                if let Some(val) = next {
                    out.alias = Some(val.to_string());
                    i += 1;
                }
            }
            "-c" | "--ctx-size" => {
                if let Some(val) = next {
                    out.ctx_size = val.parse::<u64>().ok();
                    i += 1;
                }
            }
            "-ngl" | "--gpu-layers" | "--n-gpu-layers" => {
                if let Some(val) = next {
                    out.n_gpu_layers = if val.eq_ignore_ascii_case("all") {
                        Some(-1)
                    } else {
                        val.parse::<i32>().ok()
                    };
                    i += 1;
                }
            }
            "-ctk" | "--cache-type-k" => {
                if let Some(val) = next {
                    out.kv_type_k = val.to_string();
                    i += 1;
                }
            }
            "-ctv" | "--cache-type-v" => {
                if let Some(val) = next {
                    out.kv_type_v = val.to_string();
                    i += 1;
                }
            }
            "--port" => {
                if let Some(val) = next {
                    out.port = val.parse::<u16>().ok();
                    i += 1;
                }
            }
            "--models-dir" | "--models-preset" => {
                out.is_router = true;
            }
            "--embeddings" | "--embedding" | "--reranking" => {
                out.is_embedding_flag = true;
            }
            "-nkvo" | "--no-kv-offload" => {
                out.no_kv_offload = true;
            }
            _ => {
                if tok.ends_with(".gguf") && out.model_path.is_none() {
                    out.model_path = Some(tok.to_string());
                }
            }
        }
        i += 1;
    }

    out
}

fn scan_maps_runtimes_and_models(pid: libc::pid_t) -> (Vec<&'static str>, Option<String>) {
    let Ok(maps) = std::fs::read_to_string(format!("/proc/{pid}/maps")) else {
        return (Vec::new(), None);
    };

    let mut runtimes = Vec::new();
    let mut mapped_gguf = None;

    for line in maps.lines() {
        let Some(path_idx) = line.find('/') else {
            continue;
        };
        let path = line[path_idx..].trim();
        let lower = path.to_ascii_lowercase();

        if lower.ends_with(".gguf") && mapped_gguf.is_none() {
            mapped_gguf = Some(path.to_string());
        }

        let tag = if lower.contains("libllama") {
            Some("llama.cpp")
        } else if lower.contains("libggml") {
            Some("ggml")
        } else if lower.contains("libtorch") || lower.contains("/torch/lib/") {
            Some("PyTorch")
        } else if lower.contains("libonnxruntime") {
            Some("ONNX RT")
        } else if lower.contains("libamdhip64") || lower.contains("librocblas") {
            Some("ROCm/HIP")
        } else if lower.contains("libcudart")
            || lower.contains("libcublas")
            || lower.contains("libggml-cuda")
        {
            Some("CUDA")
        } else if lower.contains("libvulkan") {
            Some("Vulkan")
        } else {
            None
        };

        if let Some(t) = tag
            && !runtimes.contains(&t)
        {
            runtimes.push(t);
        }
    }

    (runtimes, mapped_gguf)
}

fn compute_ai_process_info(
    pid: libc::pid_t,
    comm: &str,
    commandline: &str,
    total_gpu_bytes: u64,
    any_kfd: bool,
    gpu_stats: &std::collections::BTreeMap<GpuIdentifier, GpuUsageStats>,
    has_npu: bool,
) -> AiProcessInfo {
    let cli = parse_cli_args(commandline);
    let (mut runtimes, mapped_gguf) = scan_maps_runtimes_and_models(pid);

    let comm_lower = comm.to_ascii_lowercase();
    let cmd_lower = commandline.to_ascii_lowercase();

    if (comm_lower.contains("llama") || cmd_lower.contains("llama-server"))
        && !runtimes.contains(&"llama.cpp")
    {
        runtimes.insert(0, "llama.cpp");
    }
    if cmd_lower.contains("comfyui") && !runtimes.contains(&"PyTorch") {
        runtimes.insert(0, "PyTorch");
    }
    if cmd_lower.contains("immich_ml") && !runtimes.contains(&"ONNX RT") {
        runtimes.insert(0, "ONNX RT");
    }
    if any_kfd && !runtimes.contains(&"ROCm/HIP") {
        runtimes.push("ROCm/HIP");
    }
    if gpu_stats
        .values()
        .any(|s| matches!(s, GpuUsageStats::NvidiaStats { .. }))
        && (comm_lower.contains("llama") || cmd_lower.contains("v100") || cmd_lower.contains("cuda"))
        && !runtimes.contains(&"CUDA")
    {
        runtimes.push("CUDA");
    }
    if has_npu && !runtimes.contains(&"XDNA/NPU") {
        runtimes.push("XDNA/NPU");
    }

    let raw_model_path = cli.model_path.or(mapped_gguf);
    let resolved_model_path = raw_model_path
        .as_deref()
        .map(|p| resolve_container_path(pid, p));
    let resolved_mmproj_path = cli
        .mmproj_path
        .as_deref()
        .map(|p| resolve_container_path(pid, p));

    let primary_gguf_info = resolved_model_path.as_deref().and_then(read_gguf);
    let mmproj_gguf_info = resolved_mmproj_path.as_deref().and_then(read_gguf);

    let primary_summary = primary_gguf_info.as_ref().map(|g| g.to_summary());
    let mmproj_summary = mmproj_gguf_info.as_ref().map(|g| g.to_summary());

    let model_name = cli
        .alias
        .clone()
        .or_else(|| primary_summary.as_ref().map(|s| s.name.clone()))
        .or_else(|| {
            raw_model_path.as_deref().and_then(|p| {
                Path::new(p)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
            })
        });

    let (category, kind_label) = classify_workload(
        &comm_lower,
        &cmd_lower,
        &runtimes,
        primary_summary.as_ref(),
        cli.is_router,
        cli.is_embedding_flag,
    );

    let runtime_label = if !runtimes.is_empty() {
        runtimes.join("+")
    } else if category == "Compositor" {
        "Wayland/DRM".to_string()
    } else if category == "Browser" {
        "WebGL/WebGPU".to_string()
    } else {
        "DRM/GPU".to_string()
    };

    // Compute VRAM breakdown into Weights, Vision Projector (mmproj), KV Cache, Compute Buffers, Runtime Overhead
    let mut weights_vram_bytes = 0u64;
    let mut mmproj_vram_bytes = 0u64;
    let mut kv_cache_vram_bytes = 0u64;
    let mut compute_vram_bytes = 0u64;

    if let Some(ref gguf) = primary_gguf_info {
        weights_vram_bytes = gguf.gpu_weight_bytes(cli.n_gpu_layers);
        if let Some(ref mm) = mmproj_gguf_info
            && cli.n_gpu_layers != Some(0)
        {
            mmproj_vram_bytes = mm.tensor_bytes;
        }

        let ctx = cli.ctx_size.or_else(|| gguf.ctx_train()).unwrap_or(4096);
        let kv_type_bytes =
            (kv_elem_bytes(&cli.kv_type_k) + kv_elem_bytes(&cli.kv_type_v)) / 2.0;

        if cli.n_gpu_layers != Some(0) && !cli.no_kv_offload {
            if let Some(bpt) = gguf.kv_bytes_per_token(kv_type_bytes) {
                kv_cache_vram_bytes = ctx.saturating_mul(bpt);
            }
        }
    }

    // Reconcile estimates with observed total_gpu_bytes when the process holds GPU memory
    if total_gpu_bytes > 0 && (weights_vram_bytes > 0 || mmproj_vram_bytes > 0) {
        let model_sum = weights_vram_bytes.saturating_add(mmproj_vram_bytes);
        if model_sum > total_gpu_bytes {
            // Partially offloaded or compressed in VRAM
            weights_vram_bytes = total_gpu_bytes.saturating_sub(mmproj_vram_bytes.min(total_gpu_bytes / 4));
            mmproj_vram_bytes = total_gpu_bytes.saturating_sub(weights_vram_bytes);
            kv_cache_vram_bytes = 0;
        } else {
            let remaining = total_gpu_bytes - model_sum;
            if kv_cache_vram_bytes == 0 && remaining > 128 * 1024 * 1024 {
                // On unified-memory APUs (ROCm KFD), KV cache + recurrent state is in the same KFD allocation pool
                if let Some(ref gguf) = primary_gguf_info {
                    let ctx = cli.ctx_size.or_else(|| gguf.ctx_train()).unwrap_or(4096);
                    let kv_type_bytes =
                        (kv_elem_bytes(&cli.kv_type_k) + kv_elem_bytes(&cli.kv_type_v)) / 2.0;
                    if let Some(bpt) = gguf.kv_bytes_per_token(kv_type_bytes) {
                        kv_cache_vram_bytes = ctx.saturating_mul(bpt).min(remaining * 3 / 4);
                    }
                }
            } else if kv_cache_vram_bytes > remaining {
                kv_cache_vram_bytes = remaining * 3 / 4;
            }
            let after_kv = remaining.saturating_sub(kv_cache_vram_bytes);
            compute_vram_bytes = (after_kv / 2).min(512 * 1024 * 1024);
        }
    }

    let accounted = weights_vram_bytes
        .saturating_add(mmproj_vram_bytes)
        .saturating_add(kv_cache_vram_bytes)
        .saturating_add(compute_vram_bytes);
    let runtime_overhead_bytes = total_gpu_bytes.saturating_sub(accounted);

    let ctx_tokens = cli
        .ctx_size
        .or_else(|| primary_summary.as_ref().and_then(|s| s.ctx_train));

    let whats_inside = build_whats_inside(
        &category,
        &kind_label,
        model_name.as_deref(),
        primary_summary.as_ref(),
        mmproj_summary.as_ref(),
        ctx_tokens,
        cli.is_router,
        cli.port,
        &comm_lower,
        &cmd_lower,
    );

    AiProcessInfo {
        category,
        kind_label,
        runtime_label,
        model_name,
        model_path: resolved_model_path.map(|p| p.to_string_lossy().to_string()),
        mmproj_path: resolved_mmproj_path.map(|p| p.to_string_lossy().to_string()),
        primary_gguf: primary_summary,
        mmproj_gguf: mmproj_summary,
        ctx_tokens,
        n_gpu_layers: cli.n_gpu_layers,
        kv_type_k: cli.kv_type_k,
        kv_type_v: cli.kv_type_v,
        server_port: cli.port,
        is_router: cli.is_router,
        weights_vram_bytes,
        mmproj_vram_bytes,
        kv_cache_vram_bytes,
        compute_vram_bytes,
        runtime_overhead_bytes,
        whats_inside,
    }
}

fn classify_workload(
    comm_lower: &str,
    cmd_lower: &str,
    runtimes: &[&str],
    gguf: Option<&GgufSummary>,
    is_router: bool,
    is_embedding_flag: bool,
) -> (String, String) {
    if is_router {
        return ("LLM".to_string(), "LLM router".to_string());
    }
    if let Some(g) = gguf {
        return match g.kind.as_str() {
            "embedding model" | "reranker" => ("AI".to_string(), g.kind.clone()),
            "vision projector" | "speech model" | "decision model" => {
                ("AI".to_string(), g.kind.clone())
            }
            _ => {
                if is_embedding_flag {
                    ("AI".to_string(), "embedding model".to_string())
                } else {
                    ("LLM".to_string(), "LLM".to_string())
                }
            }
        };
    }
    if is_embedding_flag {
        return ("AI".to_string(), "embedding model".to_string());
    }
    if comm_lower.contains("llama")
        || comm_lower.contains("ollama")
        || comm_lower.contains("vllm")
        || comm_lower.contains("kobold")
    {
        return ("LLM".to_string(), "LLM".to_string());
    }
    if cmd_lower.contains("comfyui") || cmd_lower.contains("stable-diffusion") {
        return ("AI".to_string(), "diffusion".to_string());
    }
    if cmd_lower.contains("immich_ml")
        || runtimes.contains(&"PyTorch")
        || runtimes.contains(&"ONNX RT")
    {
        return ("AI".to_string(), "AI inference".to_string());
    }
    if comm_lower == "gnome-shell"
        || comm_lower == "kwin_wayland"
        || comm_lower == "sway"
        || comm_lower == "hyprland"
        || comm_lower == "mutter"
        || comm_lower == "xorg"
        || comm_lower == "xwayland"
    {
        return ("Compositor".to_string(), "compositor".to_string());
    }
    if comm_lower.contains("firefox")
        || comm_lower.contains("chrome")
        || comm_lower.contains("chromium")
        || comm_lower.contains("brave")
        || comm_lower.contains("vivaldi")
    {
        return ("Browser".to_string(), "browser".to_string());
    }
    if comm_lower.contains("gnome-remote-de")
        || comm_lower.contains("obs")
        || comm_lower.contains("ffmpeg")
        || comm_lower.contains("mpv")
    {
        return ("Video".to_string(), "video/capture".to_string());
    }
    if comm_lower.contains("steam") || cmd_lower.contains("proton") || cmd_lower.contains("wine") {
        return ("3D/Game".to_string(), "3D/game".to_string());
    }
    if runtimes.contains(&"ROCm/HIP") || runtimes.contains(&"CUDA") {
        return ("Compute".to_string(), "compute".to_string());
    }
    ("System/App".to_string(), "graphics/UI".to_string())
}

#[allow(clippy::too_many_arguments)]
fn build_whats_inside(
    category: &str,
    kind_label: &str,
    model_name: Option<&str>,
    primary_gguf: Option<&GgufSummary>,
    mmproj_gguf: Option<&GgufSummary>,
    ctx_tokens: Option<u64>,
    is_router: bool,
    port: Option<u16>,
    comm_lower: &str,
    cmd_lower: &str,
) -> String {
    if is_router {
        let port_str = port.map(|p| format!(" :{p}")).unwrap_or_default();
        return format!("llama-server router{port_str} (manages on-demand model workers)");
    }

    if let Some(g) = primary_gguf {
        let name = model_name.unwrap_or(&g.name);
        let mut parts = vec![format!("{name} · {} {}", g.params_label, g.quant)];
        if let Some(mm) = mmproj_gguf {
            parts.push(format!("+ mmproj {}", mm.quant));
        }
        if let Some(ctx) = ctx_tokens {
            if ctx >= 1024 {
                parts.push(format!("{}k ctx", ctx / 1024));
            } else {
                parts.push(format!("{ctx} ctx"));
            }
        }
        return parts.join(" · ");
    }

    if let Some(name) = model_name {
        return format!("{name} ({kind_label})");
    }

    match category {
        "Compositor" => "Desktop compositor surfaces + scanout framebuffers".to_string(),
        "Browser" => "Browser compositor tiles + WebGL/WebGPU & video decode buffers".to_string(),
        "Video" => {
            if comm_lower.contains("gnome-remote-de") {
                "Remote desktop capture + hardware encode framebuffers".to_string()
            } else {
                "Hardware video decode/encode surfaces".to_string()
            }
        }
        "AI" => {
            if cmd_lower.contains("comfyui") {
                "ComfyUI diffusion pipeline + PyTorch ROCm allocator".to_string()
            } else if cmd_lower.contains("immich_ml") {
                "Immich ML vision/CLIP inference session".to_string()
            } else {
                "AI runtime context + tensor buffers".to_string()
            }
        }
        "3D/Game" => "3D textures, shaders, geometry & framebuffers".to_string(),
        _ => "GTK/EGL window surfaces & glyph atlas".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use crate::ProcessData;

    #[test]
    fn test_real_system_process_ai_introspection() {
        let mut non_gpu = HashSet::new();
        let mut non_npu = HashSet::new();
        let mut symlinks = HashMap::new();
        let nvidia = crate::nvidia::NvidiaSnapshot::new();

        let proc_root = if std::path::Path::new("/run/host/proc/1").exists() {
            std::path::Path::new("/run/host/proc")
        } else {
            std::path::Path::new("/proc")
        };

        let mut procs = Vec::new();
        for entry in std::fs::read_dir(proc_root).unwrap().flatten() {
            if entry.file_name().to_string_lossy().parse::<u32>().is_ok() {
                if let Ok(data) = ProcessData::try_from_path(
                    entry.path(),
                    &mut non_gpu,
                    &mut non_npu,
                    &mut symlinks,
                    false,
                    &nvidia,
                ) {
                    procs.push(data);
                }
            }
        }

        let mut gpu_or_ai_count = 0;
        for p in &procs {
            if !p.gpu_usage_stats.is_empty() || p.ai_info.is_some() {
                gpu_or_ai_count += 1;
                if let Some(ref ai) = p.ai_info {
                    let devices: Vec<String> = p
                        .gpu_usage_stats
                        .iter()
                        .map(|(id, st)| {
                            format!(
                                "{id}(vram={}MiB,gtt={}MiB)",
                                st.vram_bytes() / (1024 * 1024),
                                st.gtt_bytes() / (1024 * 1024)
                            )
                        })
                        .collect();
                    eprintln!(
                        "PID {} ({}): cat={}, kind={}, rt={}, devices=[{}], weights={}MiB, mmproj={}MiB, kv={}MiB, inside={}",
                        p.pid,
                        p.comm,
                        ai.category,
                        ai.kind_label,
                        ai.runtime_label,
                        devices.join(", "),
                        ai.weights_vram_bytes / (1024 * 1024),
                        ai.mmproj_vram_bytes / (1024 * 1024),
                        ai.kv_cache_vram_bytes / (1024 * 1024),
                        ai.whats_inside
                    );
                }
            }
        }
        assert!(gpu_or_ai_count > 0, "Expected at least one GPU or AI process on host");
    }
}
