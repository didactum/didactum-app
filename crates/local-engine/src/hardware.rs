//! macOS hardware probe.
//!
//! RAM figures are GiB (a "16 GB" Mac reports exactly 16.0). Disk figures are
//! decimal GB, matching Finder and the published model sizes.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use protocol::HardwareProfile;

pub const TIER_COMPACT: &str = "compact";
pub const TIER_BALANCED: &str = "balanced";
pub const TIER_HIGH: &str = "high";
/// Not Apple Silicon, or a macOS older than the engine supports.
pub const TIER_UNSUPPORTED: &str = "unsupported";

/// Oldest macOS major release the engine runs on.
pub const MIN_MACOS_MAJOR: u32 = 15;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
pub(crate) const BALANCED_RAM_SHARE: f64 = 0.65;

/// Probe the current Mac. `data_dir` selects the volume whose free space is reported;
/// it does not need to exist yet.
pub fn probe_hardware(data_dir: &Path) -> HardwareProfile {
    let ram_bytes = sysctl_u64("hw.memsize").unwrap_or(0);
    let wired_limit_mb = sysctl_u64("iogpu.wired_limit_mb");
    let macos_version = probe_macos_version();
    classify_hardware(
        &probe_arch(),
        &macos_version,
        ram_bytes,
        wired_limit_mb,
        free_disk_bytes(data_dir),
    )
}

/// Pure classification, split from the probe so every tier is testable.
pub fn classify_hardware(
    arch: &str,
    macos_ver: &str,
    ram_bytes: u64,
    wired_limit_mb: Option<u64>,
    free_disk_bytes: u64,
) -> HardwareProfile {
    let is_apple_silicon = matches!(arch, "arm64" | "aarch64");
    let total_ram_gb = ram_bytes as f64 / GIB;

    // `iogpu.wired_limit_mb` is 0 when the user has not raised or lowered it.
    let mut budget = total_ram_gb * BALANCED_RAM_SHARE;
    if let Some(limit_mb) = wired_limit_mb.filter(|mb| *mb > 0) {
        budget = budget.min(limit_mb as f64 / 1024.0);
    }

    let too_old = macos_major(macos_ver).is_some_and(|major| major < MIN_MACOS_MAJOR);
    let tier = if !is_apple_silicon || too_old {
        TIER_UNSUPPORTED
    } else if total_ram_gb >= 36.0 {
        TIER_HIGH
    } else if total_ram_gb >= 24.0 {
        TIER_BALANCED
    } else {
        TIER_COMPACT
    };

    HardwareProfile {
        arch: arch.to_string(),
        is_apple_silicon,
        macos_version: macos_ver.to_string(),
        total_ram_gb: round1(total_ram_gb),
        recommended_ram_budget_gb: round1(budget),
        free_disk_gb: round1(free_disk_bytes as f64 / 1e9),
        tier: tier.to_string(),
    }
}

pub(crate) fn macos_major(version: &str) -> Option<u32> {
    version.trim().split('.').next()?.parse().ok()
}

pub(crate) fn probe_macos_version() -> String {
    command_line("/usr/bin/sw_vers", &["-productVersion"]).unwrap_or_default()
}

fn probe_arch() -> String {
    let arch = command_line("/usr/bin/uname", &["-m"])
        .unwrap_or_else(|| std::env::consts::ARCH.to_string());
    // Under Rosetta `uname -m` says x86_64 on an Apple Silicon Mac.
    if arch == "x86_64" && sysctl_u64("hw.optional.arm64") == Some(1) {
        return "arm64".to_string();
    }
    arch
}

/// `Apple M3 Pro`: the marketing chip name, never a serial.
pub fn chip_model() -> Option<String> {
    command_line("/usr/sbin/sysctl", &["-n", "machdep.cpu.brand_string"])
}

/// GPU cores, from the AGX accelerator's registry entry.
pub fn gpu_core_count() -> Option<u64> {
    parse_gpu_core_count(&command_line(
        "/usr/sbin/ioreg",
        &["-r", "-c", "AGXAccelerator", "-d", "1"],
    )?)
}

fn parse_gpu_core_count(ioreg: &str) -> Option<u64> {
    ioreg.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "\"gpu-core-count\"").then(|| value.trim().parse().ok())?
    })
}

/// `(chip, [(rated memory bandwidth in GB/s, GPU cores)])`, from Apple's specifications. A chip
/// sold with two GPUs lists the smaller first.
const CHIPS: [(&str, [(f64, u64); 2]); 18] = [
    ("m1", [(68.0, 7), (68.0, 8)]),
    ("m1-pro", [(200.0, 14), (200.0, 16)]),
    ("m1-max", [(400.0, 24), (400.0, 32)]),
    ("m1-ultra", [(800.0, 48), (800.0, 64)]),
    ("m2", [(100.0, 8), (100.0, 10)]),
    ("m2-pro", [(200.0, 16), (200.0, 19)]),
    ("m2-max", [(400.0, 30), (400.0, 38)]),
    ("m2-ultra", [(800.0, 60), (800.0, 76)]),
    ("m3", [(100.0, 8), (100.0, 10)]),
    ("m3-pro", [(150.0, 14), (150.0, 18)]),
    ("m3-max", [(300.0, 30), (400.0, 40)]),
    ("m3-ultra", [(819.0, 60), (819.0, 80)]),
    ("m4", [(120.0, 8), (120.0, 10)]),
    ("m4-pro", [(273.0, 16), (273.0, 20)]),
    ("m4-max", [(410.0, 32), (546.0, 40)]),
    ("m5", [(153.0, 8), (153.0, 10)]),
    ("m5-pro", [(307.0, 16), (307.0, 20)]),
    ("m5-max", [(460.0, 32), (614.0, 40)]),
];
/// The share of the rated bandwidth a model gets while it writes: 245 of 307 GB/s on an M5 Pro.
const BANDWIDTH_REACHED: f64 = 0.8;
/// What a model gets for each GB/s the engine's probe reads. The probe times one kernel, not the
/// memory: it reads 180 on an M5 Pro and 65 on an M4, where models get 246 and 96.
const REACHED_PER_PROBED: f64 = 1.42;

/// What decides how fast a model writes on this Mac.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuProfile {
    /// `Apple M4 Pro`.
    pub chip: String,
    pub gpu_cores: Option<u64>,
    /// GB/s the engine's own probe read.
    pub probed_gb_s: Option<f64>,
}

/// `Apple M5 Pro` and `m5-pro` are the same chip.
pub fn chip_slug(chip: &str) -> String {
    let lower = chip.trim().to_ascii_lowercase();
    let name = lower.strip_prefix("apple ").unwrap_or(&lower);
    name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
}

impl GpuProfile {
    /// The rated bandwidth (GB/s) of the closest configuration sold.
    fn rated_gb_s(&self) -> Option<f64> {
        let slug = chip_slug(&self.chip);
        let (_, sold) = CHIPS.iter().find(|(chip, _)| *chip == slug)?;
        let fits = |&&(_, cores): &&(f64, u64)| self.gpu_cores.is_some_and(|own| cores <= own);
        Some(sold.iter().rev().find(fits).unwrap_or(&sold[0]).0)
    }

    /// GB/s a model gets while it writes: from the probe, else from the chip table. A busy Mac
    /// probes low, so a chip in the table is held near its rating.
    pub fn dram_bw_gbs(&self) -> Option<f64> {
        let probed = self.probed_gb_s.map(|gb_s| gb_s * REACHED_PER_PROBED);
        let gb_s = match (self.rated_gb_s(), probed) {
            (Some(rated), Some(probed)) => probed.clamp(rated * BANDWIDTH_REACHED * 0.9, rated),
            (Some(rated), None) => rated * BANDWIDTH_REACHED,
            (None, probed) => probed?,
        };
        Some(round1(gb_s))
    }
}

/// The longest the engine's probe may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// What the engine's probe found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Probed {
    pub gb_s: f64,
    /// What it wrote to disk meanwhile, by the system's own count.
    pub ssd_writes_bytes: Option<u64>,
}

/// `dade-server --probe-hw`: two seconds of GPU work on made-up weights that reads no model and
/// writes nothing. `None` for an engine without the probe, or a Mac short of memory.
pub async fn probe_bandwidth(binary: &Path) -> Option<Probed> {
    const STRIP_METAL_VARS: [&str; 3] = [
        "MTL_CAPTURE_ENABLED",
        "MTL_DEBUG_LAYER",
        "MTL_SHADER_VALIDATION",
    ];
    let mut ssd_writes_bytes = None;
    let printed = crate::bundle::run_watched_without_env(
        binary,
        &["--probe-hw".as_ref()],
        &STRIP_METAL_VARS,
        PROBE_TIMEOUT,
        |pid| {
            ssd_writes_bytes = disk_bytes_written(pid).or(ssd_writes_bytes);
        },
    )
    .await;
    let gb_s = parse_probe(&printed.inspect_err(|error| tracing::info!(%error, "no hardware probe")).ok()?)?;
    Some(Probed { gb_s, ssd_writes_bytes })
}

fn parse_probe(printed: &str) -> Option<f64> {
    let line = printed.lines().rev().find(|line| line.trim_start().starts_with('{'))?;
    let report: serde_json::Value = serde_json::from_str(line).ok()?;
    let best = report["cells"]
        .as_array()?
        .iter()
        .filter_map(|cell| cell["exact_gb_s"].as_f64())
        .filter(|gb_s| gb_s.is_finite() && *gb_s > 0.0)
        .fold(0.0, f64::max);
    (best > 0.0).then_some(best)
}

/// `iogpu.wired_limit_mb`; 0 means the macOS default.
pub fn wired_limit_mb() -> Option<u64> {
    sysctl_u64("iogpu.wired_limit_mb")
}

/// The kernel's memory pressure: `normal`, `warn` or `critical`.
pub fn memory_pressure() -> Option<&'static str> {
    memory_pressure_label(sysctl_u64("kern.memorystatus_vm_pressure_level")?)
}

fn memory_pressure_label(level: u64) -> Option<&'static str> {
    match level {
        1 => Some("normal"),
        2 => Some("warn"),
        4 => Some("critical"),
        _ => None,
    }
}

/// Swap in use, in MB, from `vm.swapusage` (`total = 2048.00M  used = 1093.25M  free = ...`).
pub fn swap_used_mb() -> Option<u64> {
    parse_swap_used_mb(&command_line("/usr/sbin/sysctl", &["-n", "vm.swapusage"])?)
}

fn parse_swap_used_mb(swapusage: &str) -> Option<u64> {
    let rest = swapusage.split("used = ").nth(1)?;
    let token = rest.split_whitespace().next()?;
    let (number, scale) = match token.chars().last()? {
        'M' => (&token[..token.len() - 1], 1.0),
        'G' => (&token[..token.len() - 1], 1024.0),
        'K' => (&token[..token.len() - 1], 1.0 / 1024.0),
        _ => (token, 1.0),
    };
    let mb = number.parse::<f64>().ok()? * scale;
    (mb.is_finite() && mb >= 0.0).then(|| mb.round() as u64)
}

/// `NSProcessInfo.thermalState`: `nominal`, `fair`, `serious` or `critical`.
pub fn thermal_state() -> Option<&'static str> {
    thermal_state_label(process_info::thermal_state()?)
}

fn thermal_state_label(state: i64) -> Option<&'static str> {
    match state {
        0 => Some("nominal"),
        1 => Some("fair"),
        2 => Some("serious"),
        3 => Some("critical"),
        _ => None,
    }
}

/// `NSProcessInfo.isLowPowerModeEnabled`.
pub fn low_power_mode() -> Option<bool> {
    process_info::low_power_mode()
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod process_info {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject, Bool};

    // NSProcessInfo lives in Foundation; link it so the class resolves in any binary.
    #[link(name = "Foundation", kind = "framework")]
    extern "C" {}

    fn shared() -> Option<&'static AnyObject> {
        let class = AnyClass::get(c"NSProcessInfo")?;
        // SAFETY: `+[NSProcessInfo processInfo]` takes no arguments and returns the
        // process-wide singleton, which lives for the whole process.
        let info: *mut AnyObject = unsafe { msg_send![class, processInfo] };
        // SAFETY: non-null, and the singleton is never deallocated.
        unsafe { info.as_ref() }
    }

    pub(super) fn thermal_state() -> Option<i64> {
        let info = shared()?;
        // SAFETY: `thermalState` is a readonly NSInteger property (macOS 10.10.3+).
        let state: isize = unsafe { msg_send![info, thermalState] };
        i64::try_from(state).ok()
    }

    pub(super) fn low_power_mode() -> Option<bool> {
        let info = shared()?;
        let selector = objc2::sel!(isLowPowerModeEnabled);
        if !info.class().responds_to(selector) {
            return None;
        }
        // SAFETY: the instance responds to `isLowPowerModeEnabled`, a readonly BOOL property.
        let enabled: Bool = unsafe { msg_send![info, isLowPowerModeEnabled] };
        Some(enabled.as_bool())
    }
}

#[cfg(not(target_os = "macos"))]
mod process_info {
    pub(super) fn thermal_state() -> Option<i64> {
        None
    }
    pub(super) fn low_power_mode() -> Option<bool> {
        None
    }
}

/// Major version of the running macOS (`15`).
pub fn macos_major_version() -> Option<u32> {
    macos_major(&probe_macos_version())
}

fn sysctl_u64(name: &str) -> Option<u64> {
    command_line("/usr/sbin/sysctl", &["-n", name])?
        .parse()
        .ok()
}

fn command_line(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Bytes available to this user on the volume holding `path` (or its nearest
/// existing ancestor). Returns 0 when the volume cannot be queried.
#[allow(unsafe_code, clippy::unnecessary_cast)]
pub fn free_disk_bytes(path: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;

    let existing = path.ancestors().find(|p| p.exists());
    let existing = existing.unwrap_or_else(|| Path::new("/"));
    let Ok(c_path) = std::ffi::CString::new(existing.as_os_str().as_bytes()) else {
        return 0;
    };
    // SAFETY: `statvfs` is plain old data, so the zeroed value is valid; `c_path`
    // is NUL-terminated and both pointers outlive the call.
    unsafe {
        let mut stats: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c_path.as_ptr(), &mut stats) != 0 {
            return 0;
        }
        (stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64)
    }
}

/// Bytes the process `pid` has written to disk since it started.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn disk_bytes_written(pid: u32) -> Option<u64> {
    let pid = libc::c_int::try_from(pid).ok()?;
    // SAFETY: `rusage_info_v2` is plain old data and is the struct `RUSAGE_INFO_V2` fills;
    // the pointer outlives the call.
    unsafe {
        let mut usage: libc::rusage_info_v2 = std::mem::zeroed();
        let read = libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, std::ptr::from_mut(&mut usage).cast());
        (read == 0).then_some(usage.ri_diskio_byteswritten)
    }
}

#[cfg(not(target_os = "macos"))]
pub fn disk_bytes_written(_pid: u32) -> Option<u64> {
    None
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

#[cfg(test)]
mod telemetry_fact_tests {
    use super::*;

    #[test]
    fn gpu_cores_and_pressure_levels_parse() {
        let ioreg = "+-o AGXAcceleratorG15X  <class AGXAcceleratorG15X>\n    {\n      \"gpu-core-count\" = 18\n      \"model\" = \"Apple M3 Pro\"\n    }";
        assert_eq!(parse_gpu_core_count(ioreg), Some(18));
        assert_eq!(parse_gpu_core_count("nothing here"), None);
        assert_eq!(
            [1, 2, 4, 0].map(memory_pressure_label),
            [Some("normal"), Some("warn"), Some("critical"), None]
        );
    }

    /// "0 B written" is a promise on screen: it must be this process's own count, taken while it ran.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn the_probe_counts_what_the_engine_writes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let engine = dir.path().join("engine");
        std::fs::write(
            &engine,
            "#!/bin/sh\n\
             if [ -n \"${MTL_CAPTURE_ENABLED:-}\" ] || [ -n \"${MTL_DEBUG_LAYER:-}\" ] || [ -n \"${MTL_SHADER_VALIDATION:-}\" ]; then exit 9; fi\n\
             sleep 0.5\n\
             echo '{\"cells\":[{\"exact_gb_s\":64.7}]}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(probe_bandwidth(&engine).await, Some(Probed { gb_s: 64.7, ssd_writes_bytes: Some(0) }));
    }

    #[test]
    fn bandwidth_comes_from_the_probe_or_the_chip_table() {
        let printed = r#"{"schema_version":1,"cells":[{"exact_gb_s":64.7,"int8_ms":null},{"exact_gb_s":54.6}]}"#;
        assert_eq!(parse_probe(printed), Some(64.7));
        for bad in ["", "unknown option --probe-hw", r#"{"cells":[]}"#, r#"{"cells":[{"exact_gb_s":0}]}"#] {
            assert_eq!(parse_probe(bad), None, "{bad}");
        }

        let of = |chip: &str, gpu_cores, probed_gb_s| {
            GpuProfile { chip: chip.into(), gpu_cores, probed_gb_s }.dram_bw_gbs()
        };
        // The same chip name is sold with two memory speeds.
        assert_eq!(of("Apple M4 Max", Some(32), None), Some(328.0));
        assert_eq!(of("Apple M4 Max", Some(40), None), Some(436.8));
        assert_eq!(of("Apple M4", Some(10), Some(64.7)), Some(91.9));
        assert_eq!(of("Apple M4", Some(10), Some(9.0)), Some(86.4), "probed on a busy Mac");
        assert_eq!(of("Apple M9", Some(10), Some(100.0)), Some(142.0), "newer than the table");
        assert_eq!(of("Apple M9", Some(10), None), None);
    }

    #[test]
    fn swap_and_thermal_state_parse() {
        let swap = "total = 6144.00M  used = 4890.25M  free = 1253.75M  (encrypted)";
        assert_eq!(parse_swap_used_mb(swap), Some(4890));
        assert_eq!(parse_swap_used_mb("total = 0.00M  used = 0.00M  free = 0.00M"), Some(0));
        assert_eq!(parse_swap_used_mb("total = 4.00G  used = 1.50G  free = 2.50G"), Some(1536));
        assert_eq!(parse_swap_used_mb("garbage"), None);
        assert_eq!(
            [0, 1, 2, 3, 9].map(thermal_state_label),
            [Some("nominal"), Some("fair"), Some("serious"), Some("critical"), None]
        );
        // On a Mac the live probes answer; elsewhere they degrade to None, never panic.
        if cfg!(target_os = "macos") {
            assert!(thermal_state().is_some());
            assert!(low_power_mode().is_some());
        }
    }
}
