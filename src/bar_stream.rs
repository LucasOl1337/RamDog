//! Ultra-lightweight streaming telemetry for the Omarchy bar plugin (`ramdog --bar-stream`).
//!
//! Designed for zero-fork, sub-millisecond per-tick overhead:
//! - Direct `dlopen("libnvidia-ml.so.1")` NVML calls (~0.15 ms/tick, zero `nvidia-smi` fork),
//!   with automatic DRM/sysfs fallback for AMD/Intel GPUs.
//! - Direct `/proc/stat`, `/proc/meminfo`, `/proc/diskstats`, `/proc/net/dev`, `/proc/loadavg`
//!   reads without heavy full-system refresh allocations.
//! - One-time `/sys/class/hwmon` path discovery cached across ticks.
//! - Fast `/proc/<pid>/stat` scan every 2nd tick. RAM is PSS: `smaps_rollup` reads are cached per
//!   process and refreshed within a small time budget. A process not measured yet counts only its
//!   private memory, so shared pages are never added once per process.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::fs;
use std::io::{self, BufWriter, Write};
use std::os::raw::{c_char, c_uint, c_ulonglong, c_void};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const MIB: f64 = 1024.0 * 1024.0;

#[derive(Serialize)]
struct BarFrame {
    ts: u64,
    cpu: CpuFrame,
    ram: RamFrame,
    #[serde(skip_serializing_if = "Option::is_none")]
    gpu: Option<GpuFrame>,
    disk: DiskFrame,
    net: NetFrame,
    fans: FansFrame,
    top_ram: Vec<TopApp>,
    top_cpu: Vec<TopApp>,
}

#[derive(Serialize)]
struct CpuFrame {
    pct: Option<f32>,
    cores: u32,
    temp_c: Option<f32>,
    load1: Option<f32>,
    load5: Option<f32>,
    load15: Option<f32>,
}

#[derive(Serialize)]
struct RamFrame {
    pct: f32,
    used_gb: f32,
    total_gb: f32,
    avail_gb: f32,
    cached_gb: f32,
    swap_used_gb: f32,
    swap_total_gb: f32,
    zram_used_gb: f32,
    temp_c: Option<f32>,
}

#[derive(Serialize)]
struct GpuFrame {
    name: String,
    pct: Option<f32>,
    vram_used_gb: f32,
    vram_total_gb: f32,
    temp_c: Option<f32>,
    power_w: Option<f32>,
    fan_pct: Option<u32>,
}

#[derive(Serialize)]
struct DiskFrame {
    pct: Option<f32>,
    read_mb_s: Option<f32>,
    write_mb_s: Option<f32>,
    temp_c: Option<f32>,
}

#[derive(Serialize)]
struct NetFrame {
    rx_mb_s: Option<f32>,
    tx_mb_s: Option<f32>,
}

#[derive(Serialize)]
struct FansFrame {
    cpu_rpm: Option<u32>,
    pump_rpm: Option<u32>,
    case_rpm: Option<u32>,
}

#[derive(Serialize, Clone)]
struct TopApp {
    name: String,
    cpu: f32,
    ram_gb: f32,
    procs: u32,
}

// ---------------------------------------------------------------------------
// Direct NVML via dlopen (zero fork, zero external crate)
// ---------------------------------------------------------------------------

#[repr(C)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
struct NvmlMemory {
    total: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}

type FnInit = unsafe extern "C" fn() -> c_uint;
type FnShutdown = unsafe extern "C" fn() -> c_uint;
type FnGetCount = unsafe extern "C" fn(*mut c_uint) -> c_uint;
type FnGetHandle = unsafe extern "C" fn(c_uint, *mut *mut c_void) -> c_uint;
type FnGetName = unsafe extern "C" fn(*mut c_void, *mut c_char, c_uint) -> c_uint;
type FnGetUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> c_uint;
type FnGetMem = unsafe extern "C" fn(*mut c_void, *mut NvmlMemory) -> c_uint;
type FnGetTemp = unsafe extern "C" fn(*mut c_void, c_uint, *mut c_uint) -> c_uint;
type FnGetPower = unsafe extern "C" fn(*mut c_void, *mut c_uint) -> c_uint;
type FnGetFan = unsafe extern "C" fn(*mut c_void, *mut c_uint) -> c_uint;

struct NvmlHandle {
    lib: *mut c_void,
    device: *mut c_void,
    name: String,
    shutdown: FnShutdown,
    get_util: FnGetUtil,
    get_mem: FnGetMem,
    get_temp: FnGetTemp,
    get_power: Option<FnGetPower>,
    get_fan: Option<FnGetFan>,
}

impl NvmlHandle {
    fn open() -> Option<Self> {
        if !Path::new("/proc/driver/nvidia/gpus").exists() {
            return None;
        }
        unsafe {
            let lib_name = CString::new("libnvidia-ml.so.1").ok()?;
            let lib = libc::dlopen(lib_name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            macro_rules! load_sym {
                ($name:literal, $ty:ty) => {{
                    let sym = CString::new($name).ok()?;
                    let ptr = libc::dlsym(lib, sym.as_ptr());
                    if ptr.is_null() {
                        None
                    } else {
                        Some(std::mem::transmute::<*mut c_void, $ty>(ptr))
                    }
                }};
            }
            let init: FnInit = match load_sym!("nvmlInit_v2", FnInit) {
                Some(f) => f,
                None => {
                    libc::dlclose(lib);
                    return None;
                }
            };
            let shutdown: FnShutdown = match load_sym!("nvmlShutdown", FnShutdown) {
                Some(f) => f,
                None => {
                    libc::dlclose(lib);
                    return None;
                }
            };
            let get_count: FnGetCount = match load_sym!("nvmlDeviceGetCount_v2", FnGetCount) {
                Some(f) => f,
                None => {
                    libc::dlclose(lib);
                    return None;
                }
            };
            let get_handle: FnGetHandle =
                match load_sym!("nvmlDeviceGetHandleByIndex_v2", FnGetHandle) {
                    Some(f) => f,
                    None => {
                        libc::dlclose(lib);
                        return None;
                    }
                };
            let get_name: FnGetName = match load_sym!("nvmlDeviceGetName", FnGetName) {
                Some(f) => f,
                None => {
                    libc::dlclose(lib);
                    return None;
                }
            };
            let get_util: FnGetUtil = match load_sym!("nvmlDeviceGetUtilizationRates", FnGetUtil) {
                Some(f) => f,
                None => {
                    libc::dlclose(lib);
                    return None;
                }
            };
            let get_mem: FnGetMem = match load_sym!("nvmlDeviceGetMemoryInfo", FnGetMem) {
                Some(f) => f,
                None => {
                    libc::dlclose(lib);
                    return None;
                }
            };
            let get_temp: FnGetTemp = match load_sym!("nvmlDeviceGetTemperature", FnGetTemp) {
                Some(f) => f,
                None => {
                    libc::dlclose(lib);
                    return None;
                }
            };
            let get_power = load_sym!("nvmlDeviceGetPowerUsage", FnGetPower);
            let get_fan = load_sym!("nvmlDeviceGetFanSpeed", FnGetFan);

            if init() != 0 {
                libc::dlclose(lib);
                return None;
            }
            let mut count: c_uint = 0;
            if get_count(&mut count) != 0 || count == 0 {
                let _ = shutdown();
                libc::dlclose(lib);
                return None;
            }
            let mut device: *mut c_void = std::ptr::null_mut();
            if get_handle(0, &mut device) != 0 || device.is_null() {
                let _ = shutdown();
                libc::dlclose(lib);
                return None;
            }
            let mut buf = [0u8; 96];
            let raw_name =
                if get_name(device, buf.as_mut_ptr() as *mut c_char, buf.len() as c_uint) == 0 {
                    CStr::from_ptr(buf.as_ptr() as *const c_char)
                        .to_string_lossy()
                        .into_owned()
                } else {
                    "NVIDIA GPU".into()
                };
            let name = shorten_gpu_name(&raw_name);
            Some(Self {
                lib,
                device,
                name,
                shutdown,
                get_util,
                get_mem,
                get_temp,
                get_power,
                get_fan,
            })
        }
    }

    fn read(&self) -> GpuFrame {
        unsafe {
            let mut util = NvmlUtilization { gpu: 0, memory: 0 };
            let pct = if (self.get_util)(self.device, &mut util) == 0 {
                Some((util.gpu as f32).clamp(0.0, 100.0))
            } else {
                None
            };
            let mut mem = NvmlMemory {
                total: 0,
                free: 0,
                used: 0,
            };
            let (vram_used_gb, vram_total_gb) = if (self.get_mem)(self.device, &mut mem) == 0 {
                (
                    round2(mem.used as f64 / GIB),
                    round2(mem.total as f64 / GIB),
                )
            } else {
                (0.0, 0.0)
            };
            let mut temp: c_uint = 0;
            let temp_c = if (self.get_temp)(self.device, 0, &mut temp) == 0 {
                Some(temp as f32)
            } else {
                None
            };
            let power_w = self.get_power.and_then(|f| {
                let mut mw: c_uint = 0;
                if f(self.device, &mut mw) == 0 {
                    Some(round1(mw as f64 / 1000.0))
                } else {
                    None
                }
            });
            let fan_pct = self.get_fan.and_then(|f| {
                let mut pct: c_uint = 0;
                if f(self.device, &mut pct) == 0 {
                    Some(pct as u32)
                } else {
                    None
                }
            });
            GpuFrame {
                name: self.name.clone(),
                pct,
                vram_used_gb,
                vram_total_gb,
                temp_c,
                power_w,
                fan_pct,
            }
        }
    }
}

impl Drop for NvmlHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.shutdown)();
            libc::dlclose(self.lib);
        }
    }
}

struct DrmGpuPaths {
    name: String,
    busy: PathBuf,
    vram_used: PathBuf,
    vram_total: PathBuf,
    temp: Option<PathBuf>,
    power: Option<PathBuf>,
}

enum GpuReader {
    Nvml(NvmlHandle),
    Drm(DrmGpuPaths),
    None,
}

impl GpuReader {
    fn open() -> Self {
        if let Some(nvml) = NvmlHandle::open() {
            return Self::Nvml(nvml);
        }
        if let Some(drm) = discover_drm_gpu() {
            return Self::Drm(drm);
        }
        Self::None
    }

    fn read(&self) -> Option<GpuFrame> {
        match self {
            Self::Nvml(n) => Some(n.read()),
            Self::Drm(d) => {
                let pct = read_f32(&d.busy).map(|v| v.clamp(0.0, 100.0));
                let used = read_u64(&d.vram_used).unwrap_or(0);
                let total = read_u64(&d.vram_total).unwrap_or(0);
                let temp_c = d
                    .temp
                    .as_ref()
                    .and_then(|p| read_f32(p))
                    .map(|m| round1(m as f64 / 1000.0));
                let power_w = d
                    .power
                    .as_ref()
                    .and_then(|p| read_f32(p))
                    .map(|uw| round1(uw as f64 / 1_000_000.0));
                Some(GpuFrame {
                    name: d.name.clone(),
                    pct,
                    vram_used_gb: round2(used as f64 / GIB),
                    vram_total_gb: round2(total as f64 / GIB),
                    temp_c,
                    power_w,
                    fan_pct: None,
                })
            }
            Self::None => None,
        }
    }
}

fn discover_drm_gpu() -> Option<DrmGpuPaths> {
    let entries = fs::read_dir("/sys/class/drm").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name
            .strip_prefix("card")
            .is_some_and(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
        {
            continue;
        }
        let device = entry.path().join("device");
        let busy = device.join("gpu_busy_percent");
        if !busy.exists() {
            continue;
        }
        let driver = fs::read_link(device.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "GPU".into());
        let mut temp = None;
        let mut power = None;
        if let Ok(hwmons) = fs::read_dir(device.join("hwmon")) {
            for hw in hwmons.flatten() {
                let t = hw.path().join("temp1_input");
                if t.exists() && temp.is_none() {
                    temp = Some(t);
                }
                let p_avg = hw.path().join("power1_average");
                let p_in = hw.path().join("power1_input");
                if p_avg.exists() && power.is_none() {
                    power = Some(p_avg);
                } else if p_in.exists() && power.is_none() {
                    power = Some(p_in);
                }
            }
        }
        return Some(DrmGpuPaths {
            name: format!("{} ({})", driver.to_uppercase(), name),
            busy,
            vram_used: device.join("mem_info_vram_used"),
            vram_total: device.join("mem_info_vram_total"),
            temp,
            power,
        });
    }
    None
}

fn shorten_gpu_name(raw: &str) -> String {
    let s = raw.trim();
    for prefix in ["NVIDIA GeForce ", "NVIDIA ", "AMD Radeon ", "Intel "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return rest.trim().to_string();
        }
    }
    s.to_string()
}

// ---------------------------------------------------------------------------
// Cached hwmon paths (discovered once at startup -> zero read_dir per tick)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct HwmonCache {
    cpu_temps: Vec<PathBuf>,
    dimm_temps: Vec<PathBuf>,
    nvme_temps: Vec<PathBuf>,
    cpu_fans: Vec<PathBuf>,
    pump_fans: Vec<PathBuf>,
    case_fans: Vec<PathBuf>,
}

impl HwmonCache {
    fn discover() -> Self {
        let mut cache = Self::default();
        let Ok(entries) = fs::read_dir("/sys/class/hwmon") else {
            return cache;
        };
        for ent in entries.flatten() {
            let dir = ent.path();
            let chip = fs::read_to_string(dir.join("name"))
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            if chip.is_empty() {
                continue;
            }
            for i in 1..24u32 {
                let p = dir.join(format!("temp{i}_input"));
                if !p.exists() {
                    continue;
                }
                let label = fs::read_to_string(dir.join(format!("temp{i}_label")))
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                match chip.as_str() {
                    "k10temp" | "coretemp" | "zenpower" | "zenpower3" | "cpu_thermal" => {
                        if label.is_empty()
                            || label.contains("tctl")
                            || label.contains("tdie")
                            || label.contains("package")
                            || label.contains("tccd")
                        {
                            cache.cpu_temps.push(p);
                        }
                    }
                    "spd5118" | "jc42" | "ee1004" | "dimm" => {
                        cache.dimm_temps.push(p);
                    }
                    "nvme" | "drivetemp" => {
                        if label.is_empty() || label.contains("composite") {
                            cache.nvme_temps.push(p);
                        }
                    }
                    _ => {}
                }
            }
            for i in 1..12u32 {
                let p = dir.join(format!("fan{i}_input"));
                if !p.exists() {
                    continue;
                }
                let label = fs::read_to_string(dir.join(format!("fan{i}_label")))
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                if label.contains("pump") || label.contains("aio") {
                    cache.pump_fans.push(p);
                } else if label.contains("cpu") {
                    cache.cpu_fans.push(p);
                } else if label.contains("sys") || label.contains("case") || label.contains("cha") {
                    cache.case_fans.push(p);
                }
            }
        }
        cache
    }

    fn max_temp(paths: &[PathBuf]) -> Option<f32> {
        let mut best: Option<f32> = None;
        for p in paths {
            if let Some(milli) = read_i64(p) {
                let c = milli as f32 / 1000.0;
                if (1.0..=150.0).contains(&c) {
                    best = Some(best.map_or(c, |b| b.max(c)));
                }
            }
        }
        best.map(|v| round1(v as f64))
    }

    fn max_rpm(paths: &[PathBuf]) -> Option<u32> {
        let mut best: Option<u32> = None;
        for p in paths {
            if let Some(rpm) = read_u64(p) {
                if rpm > 0 && rpm < 20_000 {
                    let v = rpm as u32;
                    best = Some(best.map_or(v, |b| b.max(v)));
                }
            }
        }
        best
    }

    fn cpu_temp(&self) -> Option<f32> {
        Self::max_temp(&self.cpu_temps)
    }

    fn dimm_temp(&self) -> Option<f32> {
        Self::max_temp(&self.dimm_temps)
    }

    fn nvme_temp(&self) -> Option<f32> {
        Self::max_temp(&self.nvme_temps)
    }

    fn fans(&self) -> FansFrame {
        FansFrame {
            cpu_rpm: Self::max_rpm(&self.cpu_fans),
            pump_rpm: Self::max_rpm(&self.pump_fans),
            case_rpm: Self::max_rpm(&self.case_fans),
        }
    }
}

// ---------------------------------------------------------------------------
// Direct /proc readers (CPU, RAM + zram, Disk, Net, Loadavg)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct CpuTimes {
    idle: u64,
    total: u64,
}

fn read_cpu_times() -> Option<CpuTimes> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().next()?;
    let mut it = line.split_whitespace();
    if it.next()? != "cpu" {
        return None;
    }
    let vals: Vec<u64> = it.filter_map(|s| s.parse::<u64>().ok()).collect();
    if vals.len() < 4 {
        return None;
    }
    let idle = vals[3].saturating_add(vals.get(4).copied().unwrap_or(0));
    let total: u64 = vals.iter().copied().sum();
    Some(CpuTimes { idle, total })
}

fn cpu_pct_delta(prev: CpuTimes, cur: CpuTimes) -> Option<f32> {
    let dt = cur.total.saturating_sub(prev.total);
    if dt == 0 {
        return None;
    }
    let di = cur.idle.saturating_sub(prev.idle);
    let busy = dt.saturating_sub(di) as f64 / dt as f64 * 100.0;
    Some(round1(busy.clamp(0.0, 100.0)))
}

fn read_ram(dimm_temp: Option<f32>, zram_paths: &[PathBuf]) -> RamFrame {
    let text = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let kb = |key: &str| -> u64 {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix(key) {
                if let Some(tok) = rest.split_whitespace().next() {
                    if let Ok(v) = tok.parse::<u64>() {
                        return v.saturating_mul(1024);
                    }
                }
            }
        }
        0
    };
    let total = kb("MemTotal:");
    let avail = kb("MemAvailable:");
    let used = total.saturating_sub(avail);
    let cached = kb("Cached:")
        .saturating_add(kb("Buffers:"))
        .saturating_add(kb("SReclaimable:"))
        .saturating_sub(kb("Shmem:"));
    let swap_total = kb("SwapTotal:");
    let swap_free = kb("SwapFree:");
    let swap_used = swap_total.saturating_sub(swap_free);
    let mut zram_used: u64 = 0;
    for p in zram_paths {
        if let Ok(t) = fs::read_to_string(p) {
            if let Some(v) = t
                .split_whitespace()
                .nth(2)
                .and_then(|s| s.parse::<u64>().ok())
            {
                zram_used = zram_used.saturating_add(v);
            }
        }
    }
    let pct = if total > 0 {
        round1((used as f64 / total as f64 * 100.0).clamp(0.0, 100.0))
    } else {
        0.0
    };
    RamFrame {
        pct,
        used_gb: round1(used as f64 / GIB),
        total_gb: round1(total as f64 / GIB),
        avail_gb: round1(avail as f64 / GIB),
        cached_gb: round1(cached as f64 / GIB),
        swap_used_gb: round1(swap_used as f64 / GIB),
        swap_total_gb: round1(swap_total as f64 / GIB),
        zram_used_gb: round1(zram_used as f64 / GIB),
        temp_c: dimm_temp,
    }
}

fn discover_zram_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir("/sys/block") {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with("zram") {
                let p = e.path().join("mm_stat");
                if p.exists() {
                    out.push(p);
                }
            }
        }
    }
    out
}

fn read_loadavg() -> (Option<f32>, Option<f32>, Option<f32>) {
    let Ok(text) = fs::read_to_string("/proc/loadavg") else {
        return (None, None, None);
    };
    let mut it = text.split_whitespace();
    let l1 = it.next().and_then(|s| s.parse::<f32>().ok());
    let l5 = it.next().and_then(|s| s.parse::<f32>().ok());
    let l15 = it.next().and_then(|s| s.parse::<f32>().ok());
    (l1, l5, l15)
}

fn is_whole_disk(name: &str) -> bool {
    if name.starts_with("loop")
        || name.starts_with("ram")
        || name.starts_with("zram")
        || name.starts_with("sr")
        || name.starts_with("dm-")
        || name.starts_with("md")
    {
        return false;
    }
    if name.starts_with("nvme") {
        return name.contains('n') && !name.contains('p');
    }
    if name.starts_with("mmcblk") {
        return !name.contains('p');
    }
    (name.starts_with("sd")
        || name.starts_with("vd")
        || name.starts_with("hd")
        || name.starts_with("xvd"))
        && name.chars().all(|c| c.is_ascii_lowercase())
}

struct DiskState {
    prev: Option<HashMap<String, [u64; 3]>>,
    at: Instant,
}

impl DiskState {
    fn new() -> Self {
        Self {
            prev: Self::read_raw(),
            at: Instant::now(),
        }
    }

    fn read_raw() -> Option<HashMap<String, [u64; 3]>> {
        let text = fs::read_to_string("/proc/diskstats").ok()?;
        let mut map = HashMap::new();
        for line in text.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 13 || !is_whole_disk(f[2]) {
                continue;
            }
            let (Ok(r), Ok(w), Ok(t)) = (
                f[5].parse::<u64>(),
                f[9].parse::<u64>(),
                f[12].parse::<u64>(),
            ) else {
                continue;
            };
            map.insert(
                f[2].to_owned(),
                [r.saturating_mul(512), w.saturating_mul(512), t],
            );
        }
        Some(map)
    }

    fn sample(&mut self, temp_c: Option<f32>) -> DiskFrame {
        let cur = Self::read_raw();
        let now = Instant::now();
        let dt = now.duration_since(self.at).as_secs_f64();
        let mut res = DiskFrame {
            pct: None,
            read_mb_s: None,
            write_mb_s: None,
            temp_c,
        };
        if dt > 0.01 {
            if let (Some(prev), Some(cur_m)) = (&self.prev, &cur) {
                let mut r_bytes = 0.0f64;
                let mut w_bytes = 0.0f64;
                let mut busy = 0.0f64;
                let mut ok = false;
                for (name, c) in cur_m {
                    let Some(p) = prev.get(name) else {
                        continue;
                    };
                    if c[0] < p[0] || c[1] < p[1] || c[2] < p[2] {
                        continue;
                    }
                    ok = true;
                    r_bytes += (c[0] - p[0]) as f64;
                    w_bytes += (c[1] - p[1]) as f64;
                    busy = busy.max((c[2] - p[2]) as f64 / (dt * 1000.0) * 100.0);
                }
                if ok {
                    res.pct = Some(round1(busy.clamp(0.0, 100.0)));
                    res.read_mb_s = Some(round2(r_bytes / dt / MIB));
                    res.write_mb_s = Some(round2(w_bytes / dt / MIB));
                }
            }
        }
        self.prev = cur;
        self.at = now;
        res
    }
}

struct NetState {
    prev: Option<(u64, u64)>,
    at: Instant,
}

impl NetState {
    fn new() -> Self {
        Self {
            prev: Self::read_raw(),
            at: Instant::now(),
        }
    }

    fn is_physical_iface(name: &str) -> bool {
        !(name == "lo"
            || name.starts_with("tailscale")
            || name.starts_with("docker")
            || name.starts_with("veth")
            || name.starts_with("br-")
            || name.starts_with("virbr")
            || name.starts_with("tun")
            || name.starts_with("wg"))
    }

    fn read_raw() -> Option<(u64, u64)> {
        let text = fs::read_to_string("/proc/net/dev").ok()?;
        let mut rx = 0u64;
        let mut tx = 0u64;
        for line in text.lines().skip(2) {
            let Some((iface, rest)) = line.split_once(':') else {
                continue;
            };
            if !Self::is_physical_iface(iface.trim()) {
                continue;
            }
            let f: Vec<&str> = rest.split_whitespace().collect();
            if f.len() >= 9 {
                rx = rx.saturating_add(f[0].parse::<u64>().unwrap_or(0));
                tx = tx.saturating_add(f[8].parse::<u64>().unwrap_or(0));
            }
        }
        Some((rx, tx))
    }

    fn sample(&mut self) -> NetFrame {
        let cur = Self::read_raw();
        let now = Instant::now();
        let dt = now.duration_since(self.at).as_secs_f64();
        let mut frame = NetFrame {
            rx_mb_s: None,
            tx_mb_s: None,
        };
        if dt > 0.01 {
            if let (Some((pr, pt)), Some((cr, ct))) = (self.prev, cur) {
                if cr >= pr && ct >= pt {
                    frame.rx_mb_s = Some(round2((cr - pr) as f64 / dt / MIB));
                    frame.tx_mb_s = Some(round2((ct - pt) as f64 / dt / MIB));
                }
            }
        }
        self.prev = cur;
        self.at = now;
        frame
    }
}

// ---------------------------------------------------------------------------
// Fast Top Apps scanner (/proc/<pid>/stat + selective smaps_rollup PSS)
// ---------------------------------------------------------------------------

struct TopScanner {
    prev_ticks: HashMap<u32, u64>,
    prev_total_cpu: u64,
    page_size: u64,
    ncpu: u32,
    cached_ram: Vec<TopApp>,
    cached_cpu: Vec<TopApp>,
    pss: HashMap<ProcKey, PssRead>,
}

/// Time spent on `smaps_rollup` per refresh. Reading every process takes over a second on a
/// machine with hundreds of browser processes.
const PSS_BUDGET: Duration = Duration::from_millis(60);
/// A measurement younger than this is not repeated.
const PSS_MAX_AGE: Duration = Duration::from_secs(3);
/// Processes of other users stay unreadable, so they are retried rarely.
const PSS_RETRY: Duration = Duration::from_secs(30);

/// PID and start time: a reused PID never inherits the old measurement.
type ProcKey = (u32, u64);

#[derive(Clone, Copy)]
struct PssRead {
    at: Instant,
    /// RSS when PSS was read, used to follow growth between measurements.
    rss: u64,
    pss: Option<u64>,
}

struct ProcStat {
    comm: String,
    ticks: u64,
    start: u64,
    rss_bytes: u64,
}

struct RawProc {
    key: ProcKey,
    group: String,
    cpu_pct: f32,
    rss_bytes: u64,
}

/// Processes to measure now: never measured first (largest RSS first), then the measurements
/// that are oldest in proportion to their size.
fn pss_queue(
    procs: impl Iterator<Item = (ProcKey, u64)>,
    reads: &HashMap<ProcKey, PssRead>,
    now: Instant,
) -> Vec<(ProcKey, u64)> {
    let mut due: Vec<(bool, u128, ProcKey, u64)> = procs
        .filter_map(|(key, rss)| match reads.get(&key) {
            None => Some((true, rss as u128, key, rss)),
            Some(read) => {
                let age = now.saturating_duration_since(read.at);
                let wait = if read.pss.is_some() {
                    PSS_MAX_AGE
                } else {
                    PSS_RETRY
                };
                (age >= wait).then(|| (false, age.as_millis() * rss as u128, key, rss))
            }
        })
        .collect();
    due.sort_unstable_by(|a, b| b.cmp(a));
    due.into_iter().map(|(_, _, key, rss)| (key, rss)).collect()
}

/// PSS scaled by how much RSS changed since the measurement. `None` when never measured.
fn pss_estimate(read: Option<&PssRead>, rss_now: u64) -> Option<u64> {
    let read = read?;
    let pss = read.pss?;
    if read.rss == 0 {
        return Some(pss.min(rss_now));
    }
    let scaled = pss as u128 * rss_now as u128 / read.rss as u128;
    Some(scaled.min(rss_now as u128) as u64)
}

impl TopScanner {
    fn new(ncpu: u32, initial_cpu_total: u64) -> Self {
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
        let mut s = Self {
            prev_ticks: HashMap::new(),
            prev_total_cpu: initial_cpu_total,
            page_size,
            ncpu: ncpu.max(1),
            cached_ram: Vec::new(),
            cached_cpu: Vec::new(),
            pss: HashMap::new(),
        };
        s.prime();
        s
    }

    fn prime(&mut self) {
        let Ok(rd) = fs::read_dir("/proc") else {
            return;
        };
        for e in rd.flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if let Some(stat) = read_proc_stat(pid, self.page_size) {
                self.prev_ticks.insert(pid, stat.ticks);
            }
        }
    }

    fn refresh(&mut self, cur_total_cpu: u64) {
        let Ok(rd) = fs::read_dir("/proc") else {
            return;
        };
        let dt_cpu = cur_total_cpu.saturating_sub(self.prev_total_cpu);
        let mut next_ticks = HashMap::with_capacity(self.prev_ticks.len());
        let mut raw_procs: Vec<RawProc> = Vec::with_capacity(512);

        for e in rd.flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Some(ProcStat {
                comm,
                ticks,
                start,
                rss_bytes,
            }) = read_proc_stat(pid, self.page_size)
            else {
                continue;
            };
            if rss_bytes == 0 {
                continue; // skip kernel threads
            }
            let cpu_pct = if dt_cpu > 0 {
                if let Some(&old) = self.prev_ticks.get(&pid) {
                    let dp = ticks.saturating_sub(old);
                    ((dp as f64 / dt_cpu as f64) * 100.0).clamp(0.0, 100.0) as f32
                } else {
                    0.0
                }
            } else {
                0.0
            };
            next_ticks.insert(pid, ticks);
            raw_procs.push(RawProc {
                key: (pid, start),
                group: normalize_group(&comm),
                cpu_pct,
                rss_bytes,
            });
        }
        self.prev_ticks = next_ticks;
        self.prev_total_cpu = cur_total_cpu;

        let live: HashSet<ProcKey> = raw_procs.iter().map(|p| p.key).collect();
        self.pss.retain(|key, _| live.contains(key));
        let started = Instant::now();
        let queue = pss_queue(
            raw_procs.iter().map(|p| (p.key, p.rss_bytes)),
            &self.pss,
            started,
        );
        for (key, rss) in queue {
            let pss = read_pss_bytes(key.0);
            let at = Instant::now();
            self.pss.insert(key, PssRead { at, rss, pss });
            if at.duration_since(started) >= PSS_BUDGET {
                break;
            }
        }

        let mut groups: HashMap<String, (f32, u64, u32)> = HashMap::new();
        for p in raw_procs {
            let e = groups.entry(p.group).or_insert((0.0, 0, 0));
            e.0 += p.cpu_pct;
            let ram = pss_estimate(self.pss.get(&p.key), p.rss_bytes)
                .unwrap_or_else(|| read_private_bytes(p.key.0, self.page_size));
            e.1 = e.1.saturating_add(ram);
            e.2 += 1;
        }

        let mut all: Vec<TopApp> = groups
            .into_iter()
            .map(|(name, (cpu, bytes, procs))| TopApp {
                name,
                cpu: round1(cpu.min(100.0) as f64),
                ram_gb: round2(bytes as f64 / GIB),
                procs,
            })
            .collect();

        all.sort_by(|a, b| {
            b.ram_gb
                .partial_cmp(&a.ram_gb)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        self.cached_ram = all.iter().take(4).cloned().collect();

        all.sort_by(|a, b| {
            b.cpu
                .partial_cmp(&a.cpu)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    b.ram_gb
                        .partial_cmp(&a.ram_gb)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        self.cached_cpu = all.into_iter().take(4).collect();
        let _ = self.ncpu;
    }
}

fn read_proc_stat(pid: u32, page_size: u64) -> Option<ProcStat> {
    parse_proc_stat(
        &fs::read_to_string(format!("/proc/{pid}/stat")).ok()?,
        page_size,
    )
}

fn parse_proc_stat(text: &str, page_size: u64) -> Option<ProcStat> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close <= open + 1 {
        return None;
    }
    let comm = text[open + 1..close].to_string();
    let rest = text.get(close + 2..)?;
    let mut it = rest.split_whitespace();
    // Fields after ')': index 0 is state (field 3).
    // utime = field 14 -> idx 11; stime = field 15 -> idx 12;
    // starttime = field 22 -> idx 19; rss = field 24 -> idx 21.
    let utime = it.nth(11)?.parse::<u64>().ok()?;
    let stime = it.next()?.parse::<u64>().ok()?;
    let start = it.nth(6)?.parse::<u64>().ok()?;
    let rss_pages = it.nth(1)?.parse::<u64>().ok()?;
    Some(ProcStat {
        comm,
        ticks: utime.saturating_add(stime),
        start,
        rss_bytes: rss_pages.saturating_mul(page_size),
    })
}

/// Private resident memory from `statm`, for processes without a PSS reading.
fn read_private_bytes(pid: u32, page_size: u64) -> u64 {
    fs::read_to_string(format!("/proc/{pid}/statm"))
        .ok()
        .and_then(|text| parse_private_bytes(&text, page_size))
        .unwrap_or(0)
}

fn parse_private_bytes(text: &str, page_size: u64) -> Option<u64> {
    let mut it = text.split_whitespace();
    let resident = it.nth(1)?.parse::<u64>().ok()?;
    let shared = it.next()?.parse::<u64>().ok()?;
    Some(resident.saturating_sub(shared).saturating_mul(page_size))
}

fn read_pss_bytes(pid: u32) -> Option<u64> {
    let text = fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Pss:") {
            let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

fn normalize_group(comm: &str) -> String {
    let lower = comm.to_ascii_lowercase();
    if lower.starts_with("chrome") || lower.starts_with("chromium") || lower == "nacl_helper" {
        return "Chrome".into();
    }
    if lower.starts_with("brave") {
        return "Brave".into();
    }
    if lower.starts_with("firefox") || lower == "web content" || lower == "isolated web co" {
        return "Firefox".into();
    }
    if lower.starts_with("antigravity") || lower.contains("language_server") {
        return "Antigravity".into();
    }
    if lower == "code" || lower == "code-oss" || lower == "electron" {
        return "Code".into();
    }
    if lower.starts_with("claude") {
        return "Claude".into();
    }
    if lower.starts_with("codex") {
        return "Codex".into();
    }
    if lower.starts_with("python") {
        return "Python".into();
    }
    if lower == "node" || lower.starts_with("nodejs") {
        return "Node".into();
    }
    if lower == "quickshell" || lower == "omarchy-shell" {
        return "Omarchy Shell".into();
    }
    if lower == "hyprland" {
        return "Hyprland".into();
    }
    if lower == "dockerd" || lower.starts_with("containerd") {
        return "Docker".into();
    }
    if lower == "rust-analyzer" {
        return "rust-analyzer".into();
    }
    comm.to_string()
}

// ---------------------------------------------------------------------------
// Entrypoint: `ramdog --bar-stream [--interval-ms N]` and `ramdog --bar-once`
// ---------------------------------------------------------------------------

pub fn run(args: &[String], once: bool) {
    let interval_ms = parse_interval_ms(args).clamp(250, 5000);
    // Quem só mostra os medidores dispensa a varredura de `/proc/<pid>`, a parte cara.
    let want_top = !args.iter().any(|a| a == "--no-top");

    // Ensure the Linux kernel sends SIGTERM if the parent shell ever dies/restarts (zero orphans).
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
    }

    let ncpu = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);
    let hwmon = HwmonCache::discover();
    let zram_paths = discover_zram_paths();
    let gpu_reader = GpuReader::open();
    let mut disk_state = DiskState::new();
    let mut net_state = NetState::new();
    let mut prev_cpu = read_cpu_times();
    let mut top_scanner = TopScanner::new(ncpu, prev_cpu.map(|c| c.total).unwrap_or(0));

    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());

    let mut emit = |cpu_pct: Option<f32>,
                    disk: DiskFrame,
                    net: NetFrame,
                    top_ram: &[TopApp],
                    top_cpu: &[TopApp]|
     -> bool {
        let (load1, load5, load15) = read_loadavg();
        let frame = BarFrame {
            ts: now_ms(),
            cpu: CpuFrame {
                pct: cpu_pct,
                cores: ncpu,
                temp_c: hwmon.cpu_temp(),
                load1,
                load5,
                load15,
            },
            ram: read_ram(hwmon.dimm_temp(), &zram_paths),
            gpu: gpu_reader.read(),
            disk,
            net,
            fans: hwmon.fans(),
            top_ram: top_ram.to_vec(),
            top_cpu: top_cpu.to_vec(),
        };
        if serde_json::to_writer(&mut out, &frame).is_err() {
            return false;
        }
        if out.write_all(b"\n").is_err() || out.flush().is_err() {
            return false;
        }
        true
    };

    if once {
        std::thread::sleep(Duration::from_millis(120));
        let cur_cpu = read_cpu_times();
        let cpu_pct = match (prev_cpu, cur_cpu) {
            (Some(p), Some(c)) => cpu_pct_delta(p, c),
            _ => None,
        };
        if let Some(c) = cur_cpu.filter(|_| want_top) {
            top_scanner.refresh(c.total);
        }
        let disk = disk_state.sample(hwmon.nvme_temp());
        let net = net_state.sample();
        let _ = emit(
            cpu_pct,
            disk,
            net,
            &top_scanner.cached_ram,
            &top_scanner.cached_cpu,
        );
        return;
    }

    // Frame 0: emit immediately (<25 ms from spawn!) with RAM, GPU, Temps, Fans, Loadavg.
    let instant_disk = DiskFrame {
        pct: None,
        read_mb_s: None,
        write_mb_s: None,
        temp_c: hwmon.nvme_temp(),
    };
    let instant_net = NetFrame {
        rx_mb_s: None,
        tx_mb_s: None,
    };
    if !emit(None, instant_disk, instant_net, &[], &[]) {
        return;
    }

    // Frame 1: after just 140 ms, emit accurate CPU %, Disk MB/s, Net MB/s, and Top Apps.
    std::thread::sleep(Duration::from_millis(140));
    let mut tick: u64 = 0;
    loop {
        let cur_cpu = read_cpu_times();
        let cpu_pct = match (prev_cpu, cur_cpu) {
            (Some(p), Some(c)) => cpu_pct_delta(p, c),
            _ => None,
        };
        if let Some(c) = cur_cpu {
            if want_top && tick % 2 == 0 {
                top_scanner.refresh(c.total);
            }
        }
        prev_cpu = cur_cpu;
        let disk = disk_state.sample(hwmon.nvme_temp());
        let net = net_state.sample();
        if !emit(
            cpu_pct,
            disk,
            net,
            &top_scanner.cached_ram,
            &top_scanner.cached_cpu,
        ) {
            break;
        }
        tick = tick.wrapping_add(1);
        std::thread::sleep(Duration::from_millis(interval_ms));
    }
}

fn parse_interval_ms(args: &[String]) -> u64 {
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--interval-ms" {
            if let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) {
                return v;
            }
        } else if let Some(rest) = args[i].strip_prefix("--interval-ms=") {
            if let Ok(v) = rest.parse::<u64>() {
                return v;
            }
        }
        i += 1;
    }
    750
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_f32(path: &Path) -> Option<f32> {
    fs::read_to_string(path).ok()?.trim().parse::<f32>().ok()
}

fn read_i64(path: &Path) -> Option<i64> {
    fs::read_to_string(path).ok()?.trim().parse::<i64>().ok()
}

fn read_u64(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
}

fn round1(v: f64) -> f32 {
    ((v * 10.0).round() / 10.0) as f32
}

fn round2(v: f64) -> f32 {
    ((v * 100.0).round() / 100.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shorten_gpu_name_trims_vendor_prefixes() {
        assert_eq!(
            shorten_gpu_name("NVIDIA GeForce RTX 4070 Ti SUPER"),
            "RTX 4070 Ti SUPER"
        );
        assert_eq!(shorten_gpu_name("AMD Radeon RX 7900 XTX"), "RX 7900 XTX");
        assert_eq!(shorten_gpu_name("Custom GPU"), "Custom GPU");
    }

    #[test]
    fn cpu_pct_delta_clamps_and_handles_zero() {
        let a = CpuTimes {
            idle: 100,
            total: 200,
        };
        let b = CpuTimes {
            idle: 150,
            total: 300,
        };
        assert_eq!(cpu_pct_delta(a, b), Some(50.0));
        assert_eq!(cpu_pct_delta(a, a), None);
    }

    #[test]
    fn physical_iface_skips_loopback_and_tunnels() {
        assert!(NetState::is_physical_iface("enp12s0"));
        assert!(NetState::is_physical_iface("wlp13s0"));
        assert!(!NetState::is_physical_iface("lo"));
        assert!(!NetState::is_physical_iface("tailscale0"));
        assert!(!NetState::is_physical_iface("docker0"));
        assert!(!NetState::is_physical_iface("veth1234"));
    }

    #[test]
    fn proc_stat_reads_start_time_and_rss_after_a_name_with_parens() {
        let text = "42 (a) b) S 1 2 3 4 5 6 7 8 9 10 70 30 0 0 20 0 1 0 5555 999 25 0";
        let stat = parse_proc_stat(text, 4096).unwrap();
        assert_eq!(stat.comm, "a) b");
        assert_eq!(stat.ticks, 100);
        assert_eq!(stat.start, 5555);
        assert_eq!(stat.rss_bytes, 25 * 4096);
    }

    #[test]
    fn unmeasured_process_counts_private_memory_only() {
        assert_eq!(
            parse_private_bytes("9000 100 80 1 0 50 0\n", 4096),
            Some(20 * 4096)
        );
        assert_eq!(parse_private_bytes("9000 100", 4096), None);
    }

    #[test]
    fn pss_follows_rss_and_never_exceeds_it() {
        let read = |pss| PssRead {
            at: Instant::now(),
            rss: 100,
            pss,
        };
        assert_eq!(pss_estimate(Some(&read(Some(40))), 200), Some(80));
        assert_eq!(pss_estimate(Some(&read(Some(40))), 50), Some(20));
        assert_eq!(pss_estimate(Some(&read(Some(120))), 100), Some(100));
        assert_eq!(pss_estimate(Some(&read(None)), 100), None);
        assert_eq!(pss_estimate(None, 100), None);
    }

    #[test]
    fn pss_queue_reaches_every_process() {
        let start = Instant::now();
        let procs: Vec<(ProcKey, u64)> = (0..200u32).map(|i| ((i, 1), 1000 - i as u64)).collect();
        let mut reads = HashMap::new();
        // Four measurements per refresh, one refresh every 1.5 s.
        for step in 0..50u64 {
            let now = start + Duration::from_millis(step * 1500);
            for (key, rss) in pss_queue(procs.iter().copied(), &reads, now)
                .into_iter()
                .take(4)
            {
                reads.insert(
                    key,
                    PssRead {
                        at: now,
                        rss,
                        pss: Some(1),
                    },
                );
            }
        }
        assert_eq!(reads.len(), procs.len());
    }

    #[test]
    fn pss_queue_skips_fresh_and_unreadable_and_ignores_reused_pids() {
        let start = Instant::now();
        let now = start + Duration::from_secs(5);
        let read = |at, pss| PssRead { at, rss: 10, pss };
        let reads = HashMap::from([
            ((1, 1), read(now, Some(5))),
            ((2, 1), read(start, Some(5))),
            ((3, 1), read(start, None)),
        ]);
        let procs = [((1, 1), 10), ((2, 1), 10), ((3, 1), 10), ((2, 9), 10)];
        assert_eq!(
            pss_queue(procs.into_iter(), &reads, now),
            vec![((2, 9), 10), ((2, 1), 10)]
        );
    }
}
