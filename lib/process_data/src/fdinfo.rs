use std::collections::{HashMap, HashSet};
use std::iter::Sum;
use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Result, bail};
use lazy_regex::{Lazy, Regex, lazy_regex};
use log::trace;

use crate::gpu_usage::{GpuIdentifier, GpuUsageStats};
use crate::npu_usage::NpuUsageStats;
use crate::pci_slot::PciSlot;
use crate::util::read_parsed;

const DRM_DRIVER: &str = "drm-driver";
const DRM_PDEV: &str = "drm-pdev";
const DRM_CLIENT_ID: &str = "drm-client-id";

static RE_DRM_SIZE: Lazy<Regex> = lazy_regex!(r"(?i)(\d+)\s*(kib|kb|mib|mb|gib|gb|b)?");
static RE_DRM_TIME: Lazy<Regex> = lazy_regex!(r"(\d+)\s*ns");
static RE_DRM_UNITS: Lazy<Regex> = lazy_regex!(r"(\d+)");

/// Maps AMD KFD `gpu_id` (e.g. `52244`) from `/sys/class/kfd/kfd/topology/nodes/*`
/// to `(PciSlot, is_apu)`.
static KFD_GPU_NODES: Lazy<HashMap<u64, (PciSlot, bool)>> = Lazy::new(|| {
    let mut map = HashMap::new();
    let (nodes_dir, drm_prefix) =
        if std::path::Path::new("/sys/class/kfd/kfd/topology/nodes").exists() {
            ("/sys/class/kfd/kfd/topology/nodes", "/sys/class/drm")
        } else {
            (
                "/run/host/sys/class/kfd/kfd/topology/nodes",
                "/run/host/sys/class/drm",
            )
        };
    let Ok(entries) = std::fs::read_dir(nodes_dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(gpu_id) = read_parsed::<u64>(path.join("gpu_id")) else {
            continue;
        };
        if gpu_id == 0 {
            continue;
        }
        let Ok(props) = std::fs::read_to_string(path.join("properties")) else {
            continue;
        };
        let mut render_minor: Option<u64> = None;
        for line in props.lines() {
            if let Some(rest) = line.strip_prefix("drm_render_minor ") {
                render_minor = rest.trim().parse::<u64>().ok();
                break;
            }
        }
        let Some(minor) = render_minor.filter(|&m| m > 0) else {
            continue;
        };
        let render_dev_dir = PathBuf::from(format!("{drm_prefix}/renderD{minor}/device"));
        let Ok(uevent) = std::fs::read_to_string(render_dev_dir.join("uevent")) else {
            continue;
        };
        let mut pci_slot = None;
        for line in uevent.lines() {
            if let Some(slot_str) = line.strip_prefix("PCI_SLOT_NAME=") {
                pci_slot = PciSlot::from_str(slot_str.trim()).ok();
                break;
            }
        }
        if let Some(slot) = pci_slot {
            let is_apu = !render_dev_dir.join("mem_info_vram_vendor").exists();
            map.insert(gpu_id, (slot, is_apu));
        }
    }
    map
});

static GFX_NS_DRM_FIELDS: Lazy<HashMap<&str, Vec<&str>>> = Lazy::new(|| {
    HashMap::from_iter([
        ("amdgpu", vec!["drm-engine-compute", "drm-engine-gfx"]),
        ("i915", vec!["drm-engine-render", "drm-engine-compute"]),
        ("v3d", vec!["drm-engine-render"]),
    ])
});

static GFX_CYCLES_DRM_FIELDS: Lazy<HashMap<&str, Vec<&str>>> =
    Lazy::new(|| HashMap::from_iter([("xe", vec!["drm-cycles-rcs"])]));

static GFX_TOTAL_CYCLES_DRM_FIELDS: Lazy<HashMap<&str, Vec<&str>>> =
    Lazy::new(|| HashMap::from_iter([("xe", vec!["drm-total-cycles-rcs"])]));

static COMPUTE_CYCLES_DRM_FIELDS: Lazy<HashMap<&str, Vec<&str>>> =
    Lazy::new(|| HashMap::from_iter([("xe", vec!["drm-cycles-ccs"])]));

static COMPUTE_TOTAL_CYCLES_DRM_FIELDS: Lazy<HashMap<&str, Vec<&str>>> =
    Lazy::new(|| HashMap::from_iter([("xe", vec!["drm-total-cycles-ccs"])]));

static ENC_NS_DRM_FIELDS: Lazy<HashMap<&str, Vec<&str>>> = Lazy::new(|| {
    HashMap::from_iter([
        ("amdgpu", vec!["drm-engine-enc"]),
        ("i915", vec!["drm-engine-video"]),
    ])
});

static ENC_CYCLES_DRM_FIELDS: Lazy<HashMap<&str, Vec<&str>>> =
    Lazy::new(|| HashMap::from_iter([("xe", vec!["drm-cycles-vcs"])]));

static ENC_TOTAL_CYCLES_DRM_FIELDS: Lazy<HashMap<&str, Vec<&str>>> =
    Lazy::new(|| HashMap::from_iter([("xe", vec!["drm-total-cycles-vcs"])]));

static DEC_NS_DRM_FIELDS: Lazy<HashMap<&str, Vec<&str>>> =
    Lazy::new(|| HashMap::from_iter([("amdgpu", vec!["drm-engine-dec"])]));

static NPU_NS_FIELDS: Lazy<HashMap<&str, Vec<&str>>> = Lazy::new(|| {
    HashMap::from_iter([
        ("amdxdna", vec!["drm-engine-npu-amdxdna", "drm-engine-npu", "drm-engine-accel"]),
        ("amdxdna_accel_driver", vec!["drm-engine-npu-amdxdna", "drm-engine-npu", "drm-engine-accel"]),
    ])
});

static MEM_DRM_FIELDS: Lazy<HashMap<&str, Vec<&str>>> = Lazy::new(|| {
    HashMap::from_iter([
        ("amdgpu", vec!["drm-memory-gtt", "drm-memory-vram"]),
        ("amdxdna", vec!["drm-total-memory", "drm-memory-vram"]),
        ("amdxdna_accel_driver", vec!["drm-total-memory", "drm-memory-vram"]),
        ("i915", vec!["drm-total-local0", "drm-total-system0"]),
        ("v3d", vec!["drm-total-memory"]),
        ("xe", vec!["drm-total-gtt", "drm-total-vram0"]),
    ])
});

pub type FdKey = (libc::pid_t, usize);

#[derive(Debug, Clone)]
pub struct Fdinfo {
    pub pid: libc::pid_t,
    pub fdinfo_num: usize,
    pub content: HashMap<String, String>,
}

fn parse_fdinfo<S: Into<String>>(file_contents: S) -> HashMap<String, String> {
    file_contents
        .into()
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect::<HashMap<_, _>>()
}

pub fn collect_fdinfos(
    pid: libc::pid_t,
    non_gpu_fdinfos: &mut HashSet<FdKey>,
    non_npu_fdinfos: &mut HashSet<FdKey>,
    symlink_cache: &mut HashMap<FdKey, PathBuf>,
) -> Result<Vec<Fdinfo>> {
    let fdinfo_dir = PathBuf::from(format!("/proc/{pid}/fdinfo"));
    let fd_dir = PathBuf::from(format!("/proc/{pid}/fd"));

    let mut seen_targets: HashMap<PathBuf, usize> = HashMap::new();
    let mut return_vec = Vec::new();

    for entry in std::fs::read_dir(fdinfo_dir)? {
        let entry = entry?;
        let fdinfo_path = entry.path();

        let fd_num = fdinfo_path
            .file_name()
            .and_then(|osstr| osstr.to_str())
            .unwrap_or("0")
            .parse::<usize>()
            .unwrap_or(0);

        let is_cached_non_gpu = non_gpu_fdinfos.contains(&(pid, fd_num));
        let is_cached_non_npu = non_npu_fdinfos.contains(&(pid, fd_num));

        let fd_symlink = fd_dir.join(fd_num.to_string());
        let symlink_target = {
            if let Some(cached_target) = symlink_cache.get(&(pid, fd_num)) {
                Some(cached_target.clone())
            } else {
                std::fs::read_link(&fd_symlink).ok()
            }
        };

        if is_cached_non_gpu && is_cached_non_npu {
            if let Some(ref target) = symlink_target {
                // skip if target doesn't look like a GPU/NPU device
                let target_str = target.to_string_lossy();
                if !target_str.contains("/dev/dri/") && !target_str.contains("/dev/accel/") {
                    trace!(
                        "fdinfo is known to be not related with NPUs and GPUs (target: {:?}), skipping",
                        target
                    );
                    continue;
                }
                // target changed to a GPU/NPU device, remove from cache
                trace!("fdinfo target changed to GPU/NPU device, removing from cache");
                non_gpu_fdinfos.remove(&(pid, fd_num));
                non_npu_fdinfos.remove(&(pid, fd_num));
            }
        }

        if let Some(ref target) = symlink_target {
            if let Some(&first_fd) = seen_targets.get(target) {
                trace!(
                    "fdinfo {} points to same target as fd {} (target: {:?}), skipping",
                    fd_num, first_fd, target
                );
                continue;
            }
            seen_targets.insert(target.clone(), fd_num);
            symlink_cache.insert((pid, fd_num), target.clone());
        }

        trace!("fdinfo passed all checks, reading and parsing…");

        let content = match read_parsed::<String>(fdinfo_path) {
            Ok(content) => content,
            Err(_) => {
                trace!("couldn't read fdinfo, skipping…");
                non_gpu_fdinfos.insert((pid, fd_num));
                non_npu_fdinfos.insert((pid, fd_num));
                continue;
            }
        };

        return_vec.push(Fdinfo {
            pid,
            fdinfo_num: fd_num,
            content: parse_fdinfo(content),
        });
    }

    Ok(return_vec)
}

fn parse_drm_fields<T: FromStr + Sum, S: AsRef<str>>(
    fdinfo: &Fdinfo,
    field_names: &[S],
    regex: &Regex,
) -> T {
    field_names
        .iter()
        .filter_map(|name| {
            fdinfo.content.get(name.as_ref()).and_then(|value| {
                regex
                    .captures(value)
                    .and_then(|captures| captures.get(1))
                    .and_then(|capture| capture.as_str().parse::<T>().ok())
            })
        })
        .sum()
}

fn drm_field<T: FromStr + Sum + Default>(
    driver: &str,
    fields: &Lazy<HashMap<&str, Vec<&str>>>,
    fdinfo: &Fdinfo,
    regex: &Regex,
) -> T {
    fields
        .get(driver)
        .map(|names| parse_drm_fields(fdinfo, names, regex))
        .unwrap_or_default()
}

fn parse_drm_size_bytes(raw: &str) -> Option<u64> {
    let caps = RE_DRM_SIZE.captures(raw.trim())?;
    let val = caps.get(1)?.as_str().parse::<u64>().ok()?;
    let mult = match caps.get(2).map(|m| m.as_str().to_ascii_lowercase()).as_deref() {
        None | Some("b") => 1,
        Some("kib") | Some("kb") => 1024,
        Some("mib") | Some("mb") => 1024 * 1024,
        Some("gib") | Some("gb") => 1024 * 1024 * 1024,
        _ => 1,
    };
    Some(val.saturating_mul(mult))
}

fn parse_drm_size_fields<S: AsRef<str>>(fdinfo: &Fdinfo, field_names: &[S]) -> u64 {
    field_names
        .iter()
        .filter_map(|name| fdinfo.content.get(name.as_ref()).and_then(|v| parse_drm_size_bytes(v)))
        .sum()
}

fn parse_first_drm_size_field<S: AsRef<str>>(fdinfo: &Fdinfo, field_names: &[S]) -> u64 {
    for name in field_names {
        if let Some(val) = fdinfo.content.get(name.as_ref()).and_then(|v| parse_drm_size_bytes(v))
            && val > 0
        {
            return val;
        }
    }
    0
}

fn drm_mem_bytes(driver: &str, fdinfo: &Fdinfo) -> u64 {
    MEM_DRM_FIELDS
        .get(driver)
        .map(|names| parse_drm_size_fields(fdinfo, names))
        .unwrap_or_default()
}

fn drm_vram_gtt_bytes(driver: &str, fdinfo: &Fdinfo) -> (u64, u64) {
    match driver {
        "amdgpu" => {
            let vram = parse_first_drm_size_field(
                fdinfo,
                &["drm-resident-vram", "drm-memory-vram", "drm-total-vram"],
            );
            let gtt = parse_first_drm_size_field(
                fdinfo,
                &["drm-resident-gtt", "drm-memory-gtt", "drm-total-gtt"],
            );
            (vram, gtt)
        }
        "xe" => {
            let vram = parse_first_drm_size_field(
                fdinfo,
                &["drm-resident-vram0", "drm-total-vram0"],
            );
            let gtt = parse_first_drm_size_field(
                fdinfo,
                &["drm-resident-gtt", "drm-total-gtt"],
            );
            (vram, gtt)
        }
        _ => (drm_mem_bytes(driver, fdinfo), 0),
    }
}

fn extract_gpu_usage_from_fdinfo(fdinfo: &Fdinfo) -> Result<(GpuIdentifier, GpuUsageStats)> {
    let Some(driver) = fdinfo.content.get(DRM_DRIVER) else {
        bail!("unable to find gpu information in this fdinfo");
    };

    let gpu_identifier = fdinfo
        .content
        .get(DRM_PDEV)
        .and_then(|field| PciSlot::from_str(field).ok())
        .map(GpuIdentifier::PciSlot)
        .unwrap_or_default();

    let stats = match driver.as_str() {
        "amdgpu" => {
            let (vram_bytes, gtt_bytes) = drm_vram_gtt_bytes(driver, fdinfo);
            let gfx_ns: u64 = drm_field(driver, &GFX_NS_DRM_FIELDS, fdinfo, &RE_DRM_TIME);
            let enc_ns: u64 = drm_field(driver, &ENC_NS_DRM_FIELDS, fdinfo, &RE_DRM_TIME);
            let dec_ns: u64 = drm_field(driver, &DEC_NS_DRM_FIELDS, fdinfo, &RE_DRM_TIME);
            // Ignore idle render-node fds that only hold the default 2 MiB GTT context with zero VRAM and zero engine usage
            if vram_bytes == 0
                && gtt_bytes <= 2 * 1024 * 1024
                && gfx_ns == 0
                && enc_ns == 0
                && dec_ns == 0
            {
                bail!("idle amdgpu render context");
            }
            GpuUsageStats::AmdgpuStats {
                gfx_ns,
                enc_ns,
                dec_ns,
                mem_bytes: vram_bytes.saturating_add(gtt_bytes),
                vram_bytes,
                gtt_bytes,
                kfd_process: false,
            }
        }
        "i915" => GpuUsageStats::I915Stats {
            gfx_ns: drm_field(driver, &GFX_NS_DRM_FIELDS, fdinfo, &RE_DRM_TIME),
            video_ns: drm_field(driver, &ENC_NS_DRM_FIELDS, fdinfo, &RE_DRM_TIME),
            mem_bytes: drm_mem_bytes(driver, fdinfo),
        },
        "v3d" => GpuUsageStats::V3dStats {
            gfx_ns: drm_field(driver, &GFX_NS_DRM_FIELDS, fdinfo, &RE_DRM_TIME),
            mem_bytes: drm_mem_bytes(driver, fdinfo),
        },
        "xe" => {
            let (vram_bytes, gtt_bytes) = drm_vram_gtt_bytes(driver, fdinfo);
            GpuUsageStats::XeStats {
                gfx_cycles: drm_field(driver, &GFX_CYCLES_DRM_FIELDS, fdinfo, &RE_DRM_UNITS),
                gfx_total_cycles: drm_field(
                    driver,
                    &GFX_TOTAL_CYCLES_DRM_FIELDS,
                    fdinfo,
                    &RE_DRM_UNITS,
                ),
                compute_cycles: drm_field(driver, &COMPUTE_CYCLES_DRM_FIELDS, fdinfo, &RE_DRM_UNITS),
                compute_total_cycles: drm_field(
                    driver,
                    &COMPUTE_TOTAL_CYCLES_DRM_FIELDS,
                    fdinfo,
                    &RE_DRM_UNITS,
                ),
                video_cycles: drm_field(driver, &ENC_CYCLES_DRM_FIELDS, fdinfo, &RE_DRM_UNITS),
                video_total_cycles: drm_field(
                    driver,
                    &ENC_TOTAL_CYCLES_DRM_FIELDS,
                    fdinfo,
                    &RE_DRM_UNITS,
                ),
                mem_bytes: vram_bytes.saturating_add(gtt_bytes),
                vram_bytes,
                gtt_bytes,
            }
        }
        _ => bail!("unable to read stats from driver"),
    };

    Ok((gpu_identifier, stats))
}

fn extract_npu_usage_from_fdinfo(fdinfo: &Fdinfo) -> Result<(PciSlot, NpuUsageStats)> {
    let Some(driver) = fdinfo.content.get(DRM_DRIVER) else {
        bail!("unable to find gpu information in this fdinfo");
    };

    let gpu_identifier = fdinfo
        .content
        .get(DRM_PDEV)
        .and_then(|field| PciSlot::from_str(field).ok())
        .unwrap_or_default();

    let stats = match driver.as_str() {
        "amdxdna" | "amdxdna_accel_driver" => NpuUsageStats::AmdxdnaStats {
            usage_ns: drm_field(driver, &NPU_NS_FIELDS, fdinfo, &RE_DRM_TIME),
            mem_bytes: drm_mem_bytes(driver, fdinfo),
        },
        _ => bail!("unable to read stats from driver"),
    };

    Ok((gpu_identifier, stats))
}

#[must_use]
pub fn other_gpu_usage_stats(
    pid: libc::pid_t,
    fdinfos: &[Fdinfo],
    non_gpu_fdinfos: &mut HashSet<FdKey>,
) -> std::collections::BTreeMap<GpuIdentifier, GpuUsageStats> {
    let mut return_map = std::collections::BTreeMap::new();
    let mut per_client: HashMap<(GpuIdentifier, String), GpuUsageStats> = HashMap::new();

    for fdinfo in fdinfos {
        if let Ok((identifier, stats)) = extract_gpu_usage_from_fdinfo(fdinfo) {
            trace!(
                "Successfully got GPU statistics from fdinfo {}/{}",
                fdinfo.pid, fdinfo.fdinfo_num
            );
            if let Some(client_id) = fdinfo.content.get(DRM_CLIENT_ID) {
                per_client
                    .entry((identifier, client_id.clone()))
                    .and_modify(|existing| *existing = existing.greater(&stats))
                    .or_insert(stats);
            } else {
                return_map
                    .entry(identifier)
                    .and_modify(|existing_value: &mut GpuUsageStats| {
                        *existing_value = existing_value.greater(&stats);
                    })
                    .or_insert(stats);
            }
        } else {
            trace!(
                "fdinfo {}/{} is not GPU-related, will be skipped in the future",
                fdinfo.pid, fdinfo.fdinfo_num
            );
            non_gpu_fdinfos.insert((fdinfo.pid, fdinfo.fdinfo_num));
        }
    }

    // Combine distinct drm-client-ids for the same GPU (summing memory across distinct DRM clients,
    // while taking max engine counters if needed or summing per-client engine ns).
    for ((identifier, _client_id), stats) in per_client {
        return_map
            .entry(identifier)
            .and_modify(|existing: &mut GpuUsageStats| match (existing, &stats) {
                (
                    GpuUsageStats::AmdgpuStats {
                        gfx_ns: a_gfx,
                        enc_ns: a_enc,
                        dec_ns: a_dec,
                        mem_bytes: a_mem,
                        vram_bytes: a_vram,
                        gtt_bytes: a_gtt,
                        kfd_process: a_kfd,
                    },
                    GpuUsageStats::AmdgpuStats {
                        gfx_ns: b_gfx,
                        enc_ns: b_enc,
                        dec_ns: b_dec,
                        mem_bytes: b_mem,
                        vram_bytes: b_vram,
                        gtt_bytes: b_gtt,
                        kfd_process: b_kfd,
                    },
                ) => {
                    *a_gfx = a_gfx.saturating_add(*b_gfx);
                    *a_enc = a_enc.saturating_add(*b_enc);
                    *a_dec = a_dec.saturating_add(*b_dec);
                    *a_vram = a_vram.saturating_add(*b_vram);
                    *a_gtt = a_gtt.saturating_add(*b_gtt);
                    *a_mem = a_mem.saturating_add(*b_mem);
                    *a_kfd = *a_kfd || *b_kfd;
                }
                (existing_val, _) => {
                    *existing_val = existing_val.greater(&stats);
                }
            })
            .or_insert(stats);
    }

    // Merge world-readable AMD KFD (/sys/class/kfd/kfd/proc/<pid>/vram_<gpuid>) telemetry
    // so ROCm/HIP workloads (including root Docker containers) report accurate memory.
    let kfd_proc_dir = {
        let primary = PathBuf::from(format!("/sys/class/kfd/kfd/proc/{pid}"));
        if primary.exists() {
            primary
        } else {
            PathBuf::from(format!("/run/host/sys/class/kfd/kfd/proc/{pid}"))
        }
    };
    if kfd_proc_dir.exists() {
        for (&gpu_id, &(pci_slot, is_apu)) in KFD_GPU_NODES.iter() {
            let vram_file = kfd_proc_dir.join(format!("vram_{gpu_id}"));
            let Ok(kfd_bytes) = read_parsed::<u64>(vram_file) else {
                continue;
            };
            // Ignore the default 2 MiB (2097152 B) KFD doorbell/aperture placeholder
            // created whenever any process or child inherits an open /dev/kfd handle.
            if kfd_bytes <= 2 * 1024 * 1024 {
                continue;
            }
            let identifier = GpuIdentifier::PciSlot(pci_slot);
            return_map
                .entry(identifier)
                .and_modify(|existing: &mut GpuUsageStats| {
                    if let GpuUsageStats::AmdgpuStats {
                        mem_bytes,
                        vram_bytes,
                        gtt_bytes,
                        kfd_process,
                        ..
                    } = existing
                    {
                        *kfd_process = true;
                        if kfd_bytes > *mem_bytes {
                            let diff = kfd_bytes - *mem_bytes;
                            if is_apu {
                                *gtt_bytes = gtt_bytes.saturating_add(diff);
                            } else {
                                *vram_bytes = vram_bytes.saturating_add(diff);
                            }
                            *mem_bytes = kfd_bytes;
                        }
                    }
                })
                .or_insert_with(|| {
                    let (vram_bytes, gtt_bytes) = if is_apu {
                        (0, kfd_bytes)
                    } else {
                        (kfd_bytes, 0)
                    };
                    GpuUsageStats::AmdgpuStats {
                        gfx_ns: 0,
                        enc_ns: 0,
                        dec_ns: 0,
                        mem_bytes: kfd_bytes,
                        vram_bytes,
                        gtt_bytes,
                        kfd_process: true,
                    }
                });
        }
    }

    return_map
}

#[must_use]
pub fn npu_usage_stats(
    fdinfos: &[Fdinfo],
    non_npu_fdinfos: &mut HashSet<FdKey>,
) -> std::collections::BTreeMap<PciSlot, NpuUsageStats> {
    let mut return_map = std::collections::BTreeMap::new();

    for fdinfo in fdinfos {
        if let Ok((identifier, stats)) = extract_npu_usage_from_fdinfo(fdinfo) {
            trace!(
                "Successfully got NPU statistics from fdinfo {}/{}",
                fdinfo.pid, fdinfo.fdinfo_num
            );
            return_map
                .entry(identifier)
                .and_modify(|existing_value: &mut NpuUsageStats| {
                    *existing_value = existing_value.greater(&stats);
                })
                .or_insert(stats);
        } else {
            non_npu_fdinfos.insert((fdinfo.pid, fdinfo.fdinfo_num));
        }
    }

    return_map
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_npu_fdinfo_parsing() {
        let sample_fdinfo = concat!(
            "pos:\t0\n",
            "flags:\t02000002\n",
            "mnt_id:\t29\n",
            "ino:\t512\n",
            "drm-driver:\tamdxdna\n",
            "drm-pdev:\t0000:c6:00.1\n",
            "drm-engine-npu-amdxdna:\t123456789 ns\n",
            "drm-total-memory:\t1048576 KiB\n"
        );

        let parsed = parse_fdinfo(sample_fdinfo);
        let fdinfo = Fdinfo {
            pid: 1234,
            fdinfo_num: 3,
            content: parsed,
        };

        let (slot, stats) = extract_npu_usage_from_fdinfo(&fdinfo).unwrap();
        assert_eq!(slot.to_string(), "0000:c6:00.1");

        match stats {
            NpuUsageStats::AmdxdnaStats { usage_ns, mem_bytes } => {
                assert_eq!(usage_ns, 123456789);
                assert_eq!(mem_bytes, 1048576 * 1024);
            }
        }
    }

    #[test]
    fn test_amdgpu_vram_and_gtt_fdinfo_parsing() {
        let sample_fdinfo = concat!(
            "pos:\t0\n",
            "drm-driver:\tamdgpu\n",
            "drm-client-id:\t83\n",
            "drm-pdev:\t0000:c7:00.0\n",
            "drm-resident-vram:\t770236 KiB\n",
            "drm-resident-gtt:\t2 MiB\n",
            "drm-engine-gfx:\t1000000 ns\n",
            "drm-engine-compute:\t500000 ns\n"
        );

        let parsed = parse_fdinfo(sample_fdinfo);
        let fdinfo = Fdinfo {
            pid: 5678,
            fdinfo_num: 12,
            content: parsed,
        };

        let (id, stats) = extract_gpu_usage_from_fdinfo(&fdinfo).unwrap();
        assert_eq!(id.to_string(), "0000:c7:00.0");
        assert_eq!(stats.vram_bytes(), 770236 * 1024);
        assert_eq!(stats.gtt_bytes(), 2 * 1024 * 1024);
        assert_eq!(stats.mem_bytes(), Some(770236 * 1024 + 2 * 1024 * 1024));
    }

    #[test]
    fn test_real_system_kfd_and_drm_telemetry() {
        if std::path::Path::new("/sys/class/kfd/kfd/topology/nodes").exists() {
            assert!(
                !KFD_GPU_NODES.is_empty(),
                "Expected at least one KFD GPU node on this system"
            );
            for (gpu_id, (slot, is_apu)) in KFD_GPU_NODES.iter() {
                eprintln!("Detected KFD GPU node {gpu_id} -> PCI slot {slot} (is_apu={is_apu})");
            }
        }
    }
}

