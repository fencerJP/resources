use anyhow::{Context, Result, bail};
use config::LIBEXECDIR;
use log::{debug, error, info, trace, warn};
use process_data::{
    Niceness, ProcessData,
    gpu_usage::{GpuIdentifier, GpuUsageStats},
    npu_usage::NpuUsageStats,
    pci_slot::PciSlot,
};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::{Read, Write},
    process::{ChildStdin, ChildStdout, Command, Stdio},
    sync::{LazyLock, Mutex},
    time::Instant,
};
use strum_macros::Display;

use gtk::{
    gio::{DBusCallFlags, DBusProxy, DBusProxyFlags, Icon, ThemedIcon, prelude::DBusProxyExt},
    glib::{GString, Variant},
};

use crate::{
    config,
    gui::ARGS,
    utils::{
        FLATPAK_APP_PATH, FLATPAK_RUNTIME_PATH, FLATPAK_SPAWN, FiniteOr, IS_FLATPAK,
        LD_LINUX_RELATIVE, MULTIARCH_DIR, NUM_CPUS, TICK_RATE, boot_time,
        settings::{MemoryMetric, SETTINGS},
    },
};

static COMPANION_PROCESS: LazyLock<Mutex<Option<(ChildStdin, ChildStdout)>>> = LazyLock::new(|| {
    let proxy_path = if *IS_FLATPAK {
        format!(
            "{}/libexec/resources/resources-processes",
            FLATPAK_APP_PATH.as_str()
        )
    } else if std::path::Path::new(&format!("{LIBEXECDIR}/resources/resources-processes")).exists() {
        format!("{LIBEXECDIR}/resources/resources-processes")
    } else if std::path::Path::new(&format!("{LIBEXECDIR}/resources-processes")).exists() {
        format!("{LIBEXECDIR}/resources-processes")
    } else if std::path::Path::new("/usr/libexec/resources/resources-processes").exists() {
        "/usr/libexec/resources/resources-processes".to_string()
    } else {
        "/usr/libexec/resources-processes".to_string()
    };

    let mut additional_args: Vec<&str> = Vec::new();

    match SETTINGS.memory_metric() {
        MemoryMetric::ApproximatePss => additional_args.extend(&["--pss", "approximate"]),
        MemoryMetric::Pss => additional_args.extend(&["--pss", "exact"]),
        _ => {}
    }

    if ARGS.disable_fdinfo_caching {
        warn!("fdinfo caching is disabled, resources-processes may consume more CPU time");
        additional_args.push("-f");
    }

    let child = if *IS_FLATPAK {
        let runtime_path = FLATPAK_RUNTIME_PATH
            .as_ref()
            .expect("could not determine Flatpak runtime path");
        let ld_linux = format!("{runtime_path}/{LD_LINUX_RELATIVE}");
        let ld_library_path = format!("LD_LIBRARY_PATH={runtime_path}/{MULTIARCH_DIR}");

        debug!(
            "Spawning resources-processes in Flatpak mode via {ld_linux} ({proxy_path} {})",
            additional_args.join(" ")
        );

        Command::new(FLATPAK_SPAWN)
            .args([
                "--host",
                "env",
                ld_library_path.as_str(),
                ld_linux.as_str(),
                proxy_path.as_str(),
            ])
            .args(additional_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    } else {
        debug!(
            "Spawning resources-processes in native mode ({proxy_path} {})",
            additional_args.join(" ")
        );
        Command::new(&proxy_path)
            .args(additional_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };

    match child {
        Ok(mut c) => {
            let stdin = c.stdin.take().expect("failed to get stdin");
            let stdout = c.stdout.take().expect("failed to get stdout");
            Mutex::new(Some((stdin, stdout)))
        }
        Err(err) => {
            error!("Failed to spawn companion process ({proxy_path}): {err}");
            Mutex::new(None)
        }
    }
});

/// Represents a process that can be found within procfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub data: ProcessData,
    pub executable_path: String,
    pub executable_name: String,
    pub icon: Icon,
    pub cpu_time_last: u64,
    pub timestamp_last: u64,
    pub read_bytes_last: Option<u64>,
    pub write_bytes_last: Option<u64>,
    pub gpu_usage_stats_last: BTreeMap<GpuIdentifier, GpuUsageStats>,
    pub npu_usage_stats_last: BTreeMap<PciSlot, NpuUsageStats>,
    pub display_name: String,
}

// TODO: Better name?
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display)]
pub enum ProcessAction {
    TERM,
    STOP,
    KILL,
    CONT,
    KILLWINDOW,
    LOGOUT,
    REBOOT,
    SHUTDOWN,
}

impl Process {
    /// Returns a `Vec` containing all currently running processes.
    ///
    /// # Errors
    ///
    /// Will return `Err` if there are problems traversing and
    /// parsing procfs
    pub fn all_data() -> Result<Vec<ProcessData>> {
        trace!("all_data() called");

        let start = Instant::now();
        let output = {
            trace!("Acquiring companion process lock");
            let mut guard = COMPANION_PROCESS.lock().unwrap();
            let Some((ref mut stdin, ref mut stdout)) = *guard else {
                return Ok(Vec::new());
            };

            trace!("Writing b\"\\n\" into companion process stdin");
            let _ = stdin.write_all(b"\n");
            trace!("Flushing");
            let _ = stdin.flush();

            let mut len_bytes = [0_u8; (usize::BITS / 8) as usize];

            trace!("Reading companion process output length as little-endian");
            stdout.read_exact(&mut len_bytes)?;

            let len = usize::from_le_bytes(len_bytes);
            trace!("Companion process output is {len} bytes long");

            let mut output_bytes = vec![0; len];
            trace!("Reading companion process output");
            stdout.read_exact(&mut output_bytes)?;

            output_bytes
        };

        let elapsed = start.elapsed();
        trace!("Companion process was done in {elapsed:.2?}");

        trace!("Parsing companion process output");
        let parsed =
            rmp_serde::from_slice(&output).context("unable to decode companion process output");

        let elapsed = start.elapsed();
        trace!("all_data() done in {elapsed:.2?}");

        parsed
    }

    pub fn from_process_data(process_data: ProcessData) -> Self {
        let executable_path = process_data
            .commandline
            .split('\0')
            .nth(0)
            .and_then(|nul_split| nul_split.split(" --").nth(0)) // chromium (and thus everything based on it) doesn't use \0 as delimiter
            .unwrap_or(&process_data.commandline)
            .to_string();

        let executable_name = executable_path
            .split('/')
            .nth_back(0)
            .unwrap_or(&process_data.commandline)
            .to_string();

        let read_bytes_last = if process_data.read_bytes.is_some() {
            Some(0)
        } else {
            None
        };

        let write_bytes_last = if process_data.write_bytes.is_some() {
            Some(0)
        } else {
            None
        };

        let display_name = if executable_name.starts_with(&process_data.comm) {
            executable_name.clone()
        } else {
            process_data.comm.clone()
        };

        Self {
            executable_path,
            executable_name,
            data: process_data,
            icon: ThemedIcon::new("generic-process-symbolic").into(),
            cpu_time_last: 0,
            timestamp_last: 0,
            read_bytes_last,
            write_bytes_last,
            gpu_usage_stats_last: Default::default(),
            npu_usage_stats_last: Default::default(),
            display_name,
        }
    }

    /// Tries to run a command unprivileged and then privileged if permissions were missing
    fn maybe_pkexec_command<S: AsRef<OsStr>, I: IntoIterator<Item = S>>(
        command: S,
        args: I,
    ) -> Result<i32> {
        let args = args
            .into_iter()
            .map(|s| s.as_ref().to_os_string())
            .collect::<Vec<_>>();

        let status_code = if *IS_FLATPAK {
            let runtime_path = FLATPAK_RUNTIME_PATH
                .as_ref()
                .expect("could not determine Flatpak runtime path");
            let ld_linux = format!("{runtime_path}/{LD_LINUX_RELATIVE}");
            let ld_library_path = format!("LD_LIBRARY_PATH={runtime_path}/{MULTIARCH_DIR}");

            debug!(
                "Executing command: {} --host env {} {} {} {}",
                FLATPAK_SPAWN,
                ld_library_path,
                ld_linux,
                command.as_ref().to_string_lossy(),
                args.join(&OsString::from(" ")).to_string_lossy()
            );

            Command::new(FLATPAK_SPAWN)
                .args(["--host", "env", ld_library_path.as_str(), ld_linux.as_str()])
                .arg(command.as_ref())
                .args(args.clone())
                .output()?
                .status
                .code()
                .context("no status code?")?
        } else {
            debug!(
                "Executing command: {} {}",
                command.as_ref().to_string_lossy(),
                args.join(&OsString::from(" ")).to_string_lossy()
            );

            Command::new(command.as_ref())
                .args(args.clone())
                .output()?
                .status
                .code()
                .context("no status code?")?
        };

        if status_code == libc::EPERM || status_code == libc::EACCES {
            let pkexec_status_code = if *IS_FLATPAK {
                let runtime_path = FLATPAK_RUNTIME_PATH
                    .as_ref()
                    .expect("could not determine Flatpak runtime path");
                let ld_linux = format!("{runtime_path}/{LD_LINUX_RELATIVE}");
                let ld_library_path = format!("LD_LIBRARY_PATH={runtime_path}/{MULTIARCH_DIR}");

                debug!(
                    "Received EPERM, executing command: {} --host pkexec --disable-internal-agent env {} {} {} {}",
                    FLATPAK_SPAWN,
                    ld_library_path,
                    ld_linux,
                    command.as_ref().to_string_lossy(),
                    args.join(&OsString::from(" ")).to_string_lossy()
                );
                Command::new(FLATPAK_SPAWN)
                    .args(["--host", "pkexec", "--disable-internal-agent", "env"])
                    .args([ld_library_path.as_str(), ld_linux.as_str()])
                    .arg(command)
                    .args(args)
                    .output()?
                    .status
                    .code()
                    .context("no status code?")?
            } else {
                debug!(
                    "Received EPERM or EACCES, executing command: pkexec --disable-internal-agent {} {}",
                    command.as_ref().to_string_lossy(),
                    args.join(&OsString::from(" ")).to_string_lossy()
                );
                Command::new("pkexec")
                    .arg("--disable-internal-agent")
                    .arg(command)
                    .args(args)
                    .output()?
                    .status
                    .code()
                    .context("no status code?")?
            };

            Ok(pkexec_status_code)
        } else {
            Ok(status_code)
        }
    }

    pub fn adjust<I: IntoIterator<Item = bool>>(
        &self,
        niceness: Niceness,
        affinity: I,
    ) -> Result<()> {
        let adjust_path = if *IS_FLATPAK {
            format!(
                "{}/libexec/resources/resources-adjust",
                FLATPAK_APP_PATH.as_str()
            )
        } else if std::path::Path::new(&format!("{LIBEXECDIR}/resources/resources-adjust")).exists() {
            format!("{LIBEXECDIR}/resources/resources-adjust")
        } else if std::path::Path::new(&format!("{LIBEXECDIR}/resources-adjust")).exists() {
            format!("{LIBEXECDIR}/resources-adjust")
        } else if std::path::Path::new("/usr/libexec/resources/resources-adjust").exists() {
            "/usr/libexec/resources/resources-adjust".to_string()
        } else {
            "/usr/libexec/resources-adjust".to_string()
        };

        let affinity_string = affinity
            .into_iter()
            .map(|b| if b { '1' } else { '0' })
            .collect::<String>();

        debug!("Trying to adjust with niceness = {niceness} and affinity = {affinity_string}");

        let result = Self::maybe_pkexec_command(
            adjust_path,
            [
                self.data.pid.to_string(),
                niceness.to_string(),
                affinity_string,
            ],
        );

        if let Ok(return_code) = result {
            if return_code == 0 {
                info!("Successfully adjusted {}", self.data.pid);
                Ok(())
            } else {
                bail!("non-zero return code: {return_code}")
            }
        } else if let Err(err) = result {
            Err(err)
        } else {
            bail!("unknown error")
        }
    }

    pub fn execute_process_action(&self, action: ProcessAction) -> Result<()> {
        let action_string = action.to_string();

        let kill_path = if *IS_FLATPAK {
            format!(
                "{}/libexec/resources/resources-kill",
                FLATPAK_APP_PATH.as_str()
            )
        } else if std::path::Path::new(&format!("{LIBEXECDIR}/resources/resources-kill")).exists() {
            format!("{LIBEXECDIR}/resources/resources-kill")
        } else if std::path::Path::new(&format!("{LIBEXECDIR}/resources-kill")).exists() {
            format!("{LIBEXECDIR}/resources-kill")
        } else if std::path::Path::new("/usr/libexec/resources/resources-kill").exists() {
            "/usr/libexec/resources/resources-kill".to_string()
        } else {
            "/usr/libexec/resources-kill".to_string()
        };

        let result = Self::maybe_pkexec_command(
            kill_path,
            [self.data.pid.to_string(), action_string.clone()],
        );

        if let Ok(return_code) = result {
            if return_code == 0 || return_code == 3 {
                info!("Successfully {action_string}ed {}", self.data.pid);
                Ok(())
            } else {
                error!(
                    "Couldn't {action_string} {}, return code: {return_code}",
                    self.data.pid
                );
                bail!("non-zero return code: {return_code}")
            }
        } else if let Err(err) = result {
            error!(
                "Unknown error while trying to {action_string} {}\n{err}\n{}",
                self.data.pid,
                err.backtrace()
            );
            Err(err)
        } else {
            bail!("unknown error")
        }
    }

    pub fn execute_kill_window() -> Result<()> {
        debug!("Executing Kill Window command via D-Bus");

        // Create a D-Bus proxy for the KDE global accelerator service
        let proxy = DBusProxy::for_bus_sync(
            gtk::gio::BusType::Session,
            DBusProxyFlags::NONE,
            None, // info
            "org.kde.kglobalaccel",
            "/component/kwin",
            "org.kde.kglobalaccel.Component",
            None::<&gtk::gio::Cancellable>,
        )
        .context("Failed to create D-Bus proxy")?;

        // Create the method call parameters
        let shortcut_name = Variant::from("Kill Window");
        let parameters = Variant::tuple_from_iter([shortcut_name]);

        // Call the D-Bus method
        let result = proxy.call_sync(
            "invokeShortcut",
            Some(&parameters),
            DBusCallFlags::NONE,
            -1,
            None::<&gtk::gio::Cancellable>,
        );

        match result {
            Ok(_) => {
                info!("Successfully invoked Kill Window");
                Ok(())
            }
            Err(err) => {
                error!("Kill Window D-Bus call failed: {}", err);
                bail!("Kill Window D-Bus call failed: {}", err)
            }
        }
    }

    pub fn execute_logout() -> Result<()> {
        debug!("Executing logout command");
        let result = Command::new("pkill")
            .args([
                "-u",
                &std::env::var("USER").unwrap_or_else(|_| "user".to_string()),
            ])
            .status();

        match result {
            Ok(status) if status.success() => {
                info!("Successfully initiated logout");
                Ok(())
            }
            Ok(status) => {
                error!("Logout command failed with exit code: {:?}", status.code());
                bail!("Logout command failed")
            }
            Err(err) => {
                error!("Failed to execute logout command: {}", err);
                bail!("Failed to execute logout command: {}", err)
            }
        }
    }

    pub fn execute_reboot() -> Result<()> {
        debug!("Executing reboot command");
        let result = Command::new("reboot").status();

        match result {
            Ok(status) if status.success() => {
                info!("Successfully initiated reboot");
                Ok(())
            }
            Ok(status) => {
                error!("Reboot command failed with exit code: {:?}", status.code());
                bail!("Reboot command failed")
            }
            Err(err) => {
                error!("Failed to execute reboot command: {}", err);
                bail!("Failed to execute reboot command: {}", err)
            }
        }
    }

    pub fn execute_shutdown() -> Result<()> {
        debug!("Executing shutdown command");
        let result = Command::new("poweroff").status();

        match result {
            Ok(status) if status.success() => {
                info!("Successfully initiated shutdown");
                Ok(())
            }
            Ok(status) => {
                error!(
                    "Shutdown command failed with exit code: {:?}",
                    status.code()
                );
                bail!("Shutdown command failed")
            }
            Err(err) => {
                error!("Failed to execute shutdown command: {}", err);
                bail!("Failed to execute shutdown command: {}", err)
            }
        }
    }

    #[must_use]
    pub fn cpu_time_ratio(&self) -> f32 {
        if self.cpu_time_last == 0 {
            0.0
        } else {
            let delta_cpu_time = (self
                .data
                .user_cpu_time
                .saturating_add(self.data.system_cpu_time))
            .saturating_sub(self.cpu_time_last) as f32
                * 1000.0;
            let delta_time = self.data.timestamp.saturating_sub(self.timestamp_last);

            (delta_cpu_time
                / (delta_time
                    .saturating_mul(*TICK_RATE as u64)
                    .saturating_mul(*NUM_CPUS as u64)) as f32)
                .finite_or_default()
        }
    }

    #[must_use]
    pub fn mem_usage(&self) -> usize {
        match SETTINGS.memory_metric() {
            MemoryMetric::Rss => self.data.rss,
            MemoryMetric::RssNoSharedMemory => self.data.rss.saturating_sub(self.data.rss_shmem),
            MemoryMetric::RssAnon => self.data.rss_anon,
            MemoryMetric::VmSize => self.data.vm_size,
            MemoryMetric::Pss | MemoryMetric::ApproximatePss => self
                .data
                .pss
                .unwrap_or_else(|| self.data.rss.saturating_sub(self.data.rss_shmem)),
        }
    }

    fn time_delta_ms(&self) -> Option<u64> {
        if self.timestamp_last == 0 {
            return None;
        }

        self.data
            .timestamp
            .checked_sub(self.timestamp_last)
            .filter(|delta| *delta > 0)
    }

    fn io_speed(&self, bytes: Option<u64>, bytes_last: Option<u64>) -> Option<f64> {
        let (bytes, bytes_last) = bytes.zip(bytes_last)?;

        Some(bytes_per_second(bytes, bytes_last, self.time_delta_ms()))
    }

    #[must_use]
    pub fn read_speed(&self) -> Option<f64> {
        self.io_speed(self.data.read_bytes, self.read_bytes_last)
    }

    #[must_use]
    pub fn write_speed(&self) -> Option<f64> {
        self.io_speed(self.data.write_bytes, self.write_bytes_last)
    }

    #[must_use]
    pub fn gpu_usage(&self) -> f32 {
        let mut returned_gpu_usage = 0.0;
        for (gpu, usage) in &self.data.gpu_usage_stats {
            if let Some(old_usage) = self.gpu_usage_stats_last.get(gpu) {
                let time_delta = self.data.timestamp.saturating_sub(self.timestamp_last);
                returned_gpu_usage += usage
                    .gfx_fraction(old_usage, time_delta)
                    .unwrap_or_default();
            }
        }

        returned_gpu_usage.clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn enc_usage(&self) -> f32 {
        let mut returned_gpu_usage = 0.0;
        for (gpu, usage) in &self.data.gpu_usage_stats {
            if let Some(old_usage) = self.gpu_usage_stats_last.get(gpu) {
                let time_delta = self.data.timestamp.saturating_sub(self.timestamp_last);
                returned_gpu_usage += usage
                    .enc_fraction(old_usage, time_delta)
                    .unwrap_or_default();
            }
        }

        returned_gpu_usage.clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn dec_usage(&self) -> f32 {
        let mut returned_gpu_usage = 0.0;
        for (gpu, usage) in &self.data.gpu_usage_stats {
            if let Some(old_usage) = self.gpu_usage_stats_last.get(gpu) {
                let time_delta = self.data.timestamp.saturating_sub(self.timestamp_last);
                returned_gpu_usage += usage
                    .dec_fraction(old_usage, time_delta)
                    .unwrap_or_default();
            }
        }

        returned_gpu_usage.clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn gpu_mem_usage(&self) -> u64 {
        self.data
            .gpu_usage_stats
            .values()
            .map(|stats| stats.mem_bytes().unwrap_or_default())
            .sum()
    }

    #[must_use]
    pub fn npu_usage(&self) -> f32 {
        let mut returned_npu_usage = 0.0;
        for (npu, usage) in &self.data.npu_usage_stats {
            if let Some(old_usage) = self.npu_usage_stats_last.get(npu) {
                let time_delta = self.data.timestamp.saturating_sub(self.timestamp_last);
                returned_npu_usage += usage
                    .usage_fraction(old_usage, time_delta)
                    .unwrap_or_default();
            }
        }

        returned_npu_usage
    }

    #[must_use]
    pub fn npu_mem_usage(&self) -> u64 {
        self.data
            .npu_usage_stats
            .values()
            .map(|stats| stats.mem_bytes().unwrap_or_default())
            .sum()
    }

    #[must_use]
    pub fn starttime(&self) -> f64 {
        self.data.starttime as f64 / *TICK_RATE as f64
    }

    pub fn running_since(&self) -> Result<GString> {
        boot_time()
            .and_then(|boot_time| {
                boot_time
                    .add_seconds(self.starttime())
                    .context("unable to add seconds to boot time")
            })
            .and_then(|time| time.format("%c").context("unable to format running_since"))
    }

    pub fn sanitize_cmdline<S: AsRef<str>>(cmdline: S) -> Option<String> {
        let cmdline = cmdline.as_ref();
        if cmdline.is_empty() {
            None
        } else {
            Some(cmdline.replace('\0', " "))
        }
    }
}

fn bytes_per_second(bytes: u64, bytes_last: u64, time_delta_ms: Option<u64>) -> f64 {
    let Some(time_delta_ms) = time_delta_ms.filter(|delta| *delta > 0) else {
        return 0.0;
    };

    (bytes.saturating_sub(bytes_last) as f64 / time_delta_ms as f64 * 1000.0).finite_or_default()
}
