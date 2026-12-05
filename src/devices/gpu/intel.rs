use anyhow::{Result, bail};
use process_data::{gpu_usage::GpuIdentifier, unix_as_secs_f64};
use strum_macros::{Display, EnumString};

use std::{
    cell::{Cell, OnceCell},
    fs::OpenOptions,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    str::FromStr,
};

use crate::{devices::pci::Device, utils::read_parsed};

use super::{GpuImpl, PowerState};

pub const DRIVER_NAMES: &[&str] = &["i915", "xe"];

#[derive(Debug, Clone, Display, EnumString, PartialEq, PartialOrd, Eq, Ord)]
#[strum(ascii_case_insensitive)]
#[strum(serialize_all = "lowercase")]
pub enum IntelGpuDriver {
    I915,
    Xe,
    #[strum(transparent)]
    #[strum(default)]
    Other(String),
}

impl Default for IntelGpuDriver {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

#[derive(Debug, Clone)]

pub struct IntelGpu {
    pub device: Option<&'static Device>,
    pub gpu_identifier: GpuIdentifier,
    pub driver: IntelGpuDriver,
    driver_string: String,
    sysfs_path: PathBuf,
    first_hwmon_path: Option<PathBuf>,
    // for some reason intel states used energy in joules instead of power in watts…
    last_energy_usage: Cell<u64>,
    last_energy_usage_timestamp: Cell<f64>,
    // device-local memory from the i915 memory-region query (does not change at runtime)
    i915_local_memory: OnceCell<Option<u64>>,
}

impl IntelGpu {
    pub fn new(
        device: Option<&'static Device>,
        gpu_identifier: GpuIdentifier,
        driver: String,
        sysfs_path: PathBuf,
        first_hwmon_path: Option<PathBuf>,
    ) -> Self {
        Self {
            device,
            gpu_identifier,
            driver: IntelGpuDriver::from_str(&driver).unwrap_or_default(),
            driver_string: driver,
            sysfs_path,
            first_hwmon_path,
            last_energy_usage: Cell::new(0),
            last_energy_usage_timestamp: Cell::new(0.0),
            i915_local_memory: OnceCell::new(),
        }
    }

    /// Render node of this card (`/dev/dri/renderD*`), found through sysfs.
    fn render_node(&self) -> Result<PathBuf> {
        for entry in std::fs::read_dir(self.sysfs_path.join("device/drm"))? {
            let name = entry?.file_name();
            if name.to_string_lossy().starts_with("renderD") {
                return Ok(Path::new("/dev/dri").join(name));
            }
        }
        bail!("no render node found")
    }

    /// Size of the device-local memory (VRAM) of a discrete i915 GPU, from the
    /// DRM_I915_QUERY_MEMORY_REGIONS query. i915 has no sysfs file for it. The
    /// unallocated size of that query is only filled in for privileged callers, so the
    /// used VRAM still comes from the per-process fdinfo statistics.
    fn i915_query_local_memory(&self) -> Result<u64> {
        #[repr(C)]
        struct QueryItem {
            query_id: u64,
            length: i32,
            flags: u32,
            data_ptr: u64,
        }
        #[repr(C)]
        struct Query {
            num_items: u32,
            flags: u32,
            items_ptr: u64,
        }
        // DRM_IOWR(DRM_COMMAND_BASE + DRM_I915_QUERY, struct drm_i915_query)
        const DRM_IOCTL_I915_QUERY: u64 = 0xC010_6479;
        const DRM_I915_QUERY_MEMORY_REGIONS: u64 = 4;
        const I915_MEMORY_CLASS_DEVICE: u16 = 1;
        // struct drm_i915_query_memory_regions: header 16 bytes, then 88 bytes per region
        const HEADER: usize = 16;
        const REGION: usize = 88;

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.render_node()?)?;
        let run = |buf: &mut [u8]| -> Result<usize> {
            let mut item = QueryItem {
                query_id: DRM_I915_QUERY_MEMORY_REGIONS,
                length: i32::try_from(buf.len())?,
                flags: 0,
                data_ptr: if buf.is_empty() {
                    0
                } else {
                    buf.as_mut_ptr() as u64
                },
            };
            let mut query = Query {
                num_items: 1,
                flags: 0,
                items_ptr: std::ptr::addr_of_mut!(item) as u64,
            };
            // SAFETY: both structs match the kernel ABI, and `buf` outlives the call
            let ret = unsafe {
                libc::ioctl(
                    file.as_raw_fd(),
                    DRM_IOCTL_I915_QUERY as _,
                    std::ptr::addr_of_mut!(query),
                )
            };
            if ret != 0 {
                bail!(
                    "DRM_IOCTL_I915_QUERY failed: {}",
                    std::io::Error::last_os_error()
                );
            }
            if item.length <= 0 {
                bail!("memory region query rejected ({})", item.length);
            }
            Ok(item.length as usize)
        };

        let mut buf = vec![0u8; run(&mut [])?];
        run(&mut buf)?;
        let num_regions = u32::from_ne_bytes(buf[0..4].try_into()?) as usize;
        let mut total = 0;
        for i in 0..num_regions {
            let off = HEADER + i * REGION;
            let Some(region) = buf.get(off..off + REGION) else {
                break;
            };
            let class = u16::from_ne_bytes(region[0..2].try_into()?);
            if class == I915_MEMORY_CLASS_DEVICE {
                total += u64::from_ne_bytes(region[8..16].try_into()?);
            }
        }
        if total == 0 {
            bail!("no device-local memory (integrated GPU)");
        }
        Ok(total)
    }
}

impl GpuImpl for IntelGpu {
    fn device(&self) -> Option<&'static Device> {
        self.device
    }

    fn gpu_identifier(&self) -> GpuIdentifier {
        self.gpu_identifier
    }

    fn driver(&self) -> &str {
        &self.driver_string
    }

    fn sysfs_path(&self) -> &Path {
        &self.sysfs_path
    }

    fn first_hwmon(&self) -> Option<&Path> {
        self.first_hwmon_path.as_deref()
    }

    fn name(&self) -> Result<String> {
        self.drm_name()
    }

    fn usage(&self) -> Result<f64> {
        self.drm_usage().map(|usage| usage as f64 / 100.0)
    }

    fn encode_usage(&self) -> Result<f64> {
        bail!("encode usage not implemented for Intel")
    }

    fn decode_usage(&self) -> Result<f64> {
        bail!("decode usage not implemented for Intel")
    }

    fn combined_media_engine(&self) -> Result<bool> {
        Ok(true)
    }

    fn used_vram(&self) -> Result<u64> {
        self.drm_used_vram().map(|usage| usage as u64)
    }

    fn total_vram(&self) -> Result<u64> {
        self.drm_total_vram()
            .map(|usage| usage as u64)
            .or_else(|err| match self.driver {
                IntelGpuDriver::I915 => (*self
                    .i915_local_memory
                    .get_or_init(|| self.i915_query_local_memory().ok()))
                .ok_or(err),
                _ => Err(err),
            })
    }

    fn used_gtt_mem(&self) -> Result<u64> {
        self.drm_gtt_used_mem().map(|usage| usage as u64)
    }

    fn total_gtt_mem(&self) -> Result<u64> {
        self.drm_gtt_total_mem().map(|usage| usage as u64)
    }

    fn temperature(&self) -> Result<f64> {
        match self.driver {
            IntelGpuDriver::Xe => read_parsed::<f64>(self.hwmon_path()?.join("temp2_input"))
                .map(|millicelsius| millicelsius / 1000.0),
            _ => self.hwmon_temperature(),
        }
    }

    /// For Intel GPUs, this returns the average power usage since last time this function was called.
    /// First call will always return Err
    fn power_usage(&self) -> Result<f64> {
        match self.driver {
            // i915 (discrete cards) and xe report a cumulative energy counter in microjoules
            // instead of a power reading
            IntelGpuDriver::Xe | IntelGpuDriver::I915 => {
                let hwmon = match self.hwmon_path() {
                    Ok(hwmon) => hwmon,
                    Err(_) => return self.hwmon_power_usage(),
                };
                let Ok(new_energy) = read_parsed::<u64>(hwmon.join("energy1_input"))
                    .or_else(|_| read_parsed::<u64>(hwmon.join("energy2_input")))
                else {
                    return self.hwmon_power_usage();
                };
                let new_timestamp = unix_as_secs_f64();
                let old_energy = self.last_energy_usage.get();
                let old_timestamp = self.last_energy_usage_timestamp.get();

                self.last_energy_usage.set(new_energy);
                self.last_energy_usage_timestamp.set(new_timestamp);

                // the old code checked the timestamp after overwriting it, so the first
                // call returned the whole energy counter divided by the Unix time
                if old_timestamp == 0.0 || new_timestamp <= old_timestamp {
                    bail!("first check")
                }

                let energy_delta_joules =
                    new_energy.saturating_sub(old_energy) as f64 / 1_000_000.0;
                Ok(energy_delta_joules / (new_timestamp - old_timestamp))
            }
            _ => self.hwmon_power_usage(),
        }
    }

    fn core_frequency(&self) -> Result<f64> {
        match self.driver {
            IntelGpuDriver::Xe => Ok(read_parsed::<f64>(
                self.sysfs_path().join("device/tile0/gt0/freq0/cur_freq"),
            )? * 1_000_000.0),
            _ => Ok(read_parsed::<f64>(self.sysfs_path().join("gt_cur_freq_mhz"))? * 1_000_000.0),
        }
    }

    fn vram_frequency(&self) -> Result<f64> {
        self.hwmon_vram_frequency()
    }

    fn power_cap(&self) -> Result<f64> {
        /*
        TODO: Get this working properly (or wait until xe gets its act together)
        match self.driver {
            IntelGpuDriver::I915 => read_parsed::<f64>(self.hwmon_path()?.join("power1_max"))
                .or_else(|_| read_parsed::<f64>(self.hwmon_path()?.join("power1_crit")))
                .or_else(|_| read_parsed::<f64>(self.hwmon_path()?.join("power1_rated_max")))
                .map(|microwatts| microwatts / 1_000_000.0),
            IntelGpuDriver::Xe => read_parsed::<f64>(self.hwmon_path()?.join("power2_max"))
                .or_else(|_| read_parsed::<f64>(self.hwmon_path()?.join("power2_crit")))
                .or_else(|_| read_parsed::<f64>(self.hwmon_path()?.join("power2_rated_max")))
                .map(|microwatts| microwatts / 1_000_000.0),
            _ => self.hwmon_temperature(),
        }*/
        match self.driver {
            // i915 has no power1_cap; power1_max is the sustained power limit (PL1)
            IntelGpuDriver::I915 => self.hwmon_power_cap().or_else(|_| {
                read_parsed::<f64>(self.hwmon_path()?.join("power1_max")).and_then(|microwatts| {
                    // i915 reports 0 when PL1 is disabled
                    if microwatts <= 0.0 {
                        bail!("PL1 disabled")
                    }
                    Ok(microwatts / 1_000_000.0)
                })
            }),
            _ => self.hwmon_power_cap(),
        }
    }

    fn power_cap_max(&self) -> Result<f64> {
        match self.driver {
            // power1_rated_max is 0 when the card does not report it
            IntelGpuDriver::I915 => self.hwmon_power_cap_max().or_else(|_| {
                let rated = read_parsed::<f64>(self.hwmon_path()?.join("power1_rated_max"))?;
                if rated <= 0.0 {
                    bail!("no rated maximum power")
                }
                Ok(rated / 1_000_000.0)
            }),
            _ => self.hwmon_power_cap_max(),
        }
    }

    fn power_state(&self) -> Result<PowerState> {
        self.drm_runtime_status()
    }
}

#[cfg(test)]
mod test {
    use std::str::FromStr;

    use super::IntelGpuDriver;
    use pretty_assertions::assert_eq;

    const I915_NAME: &str = "i915";
    const XE_NAME: &str = "xe";
    const OTHER_NAME: &str = "other_driver";

    #[test]
    fn i915_driver_from_str() {
        let driver = IntelGpuDriver::from_str(I915_NAME).unwrap();

        assert_eq!(driver, IntelGpuDriver::I915);
    }

    #[test]
    fn xe_driver_from_str() {
        let driver = IntelGpuDriver::from_str(XE_NAME).unwrap();

        assert_eq!(driver, IntelGpuDriver::Xe);
    }

    #[test]
    fn other_driver_from_str() {
        let driver = IntelGpuDriver::from_str(OTHER_NAME).unwrap();

        assert_eq!(driver, IntelGpuDriver::Other(OTHER_NAME.to_string()));
    }

    #[test]
    fn i915_driver_to_str() {
        assert_eq!(IntelGpuDriver::I915.to_string(), I915_NAME);
    }

    #[test]
    fn xe_driver_to_str() {
        assert_eq!(IntelGpuDriver::Xe.to_string(), XE_NAME);
    }

    #[test]
    fn other_driver_to_str() {
        assert_eq!(
            IntelGpuDriver::Other(OTHER_NAME.to_string()).to_string(),
            OTHER_NAME
        );
    }
}
