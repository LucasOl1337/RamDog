//! Amostragem de processos no macOS/Linux.
//!
//! Linux: `/proc` direto. sysinfo 0.33 indexa cada thread como processo e mantém o
//! `/proc/*/stat` aberto até metade do rlimit — na prática milhares de FDs e CPU
//! queimada no refresh. Aqui não se abre `/proc/*/task`, não se segura FD, e o que
//! não muda (exe, cmdline, environ) é lido uma vez por (pid, starttime).

use std::collections::{HashMap, HashSet};
#[cfg(target_os = "linux")]
use std::io::Read;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
#[cfg(target_os = "linux")]
use std::os::unix::fs::MetadataExt;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{launcher_from_env_lines, KillOutcome, MemStatus, ProcInfo};

#[cfg(not(target_os = "linux"))]
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// Internal local-substitutable seam for `/proc` and `/sys` roots so `Sampler`,
/// `mem_status`, and `linux_mem` can be tested end-to-end against temp directories.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
struct ProcFs {
    proc_root: PathBuf,
    sys_root: PathBuf,
}

#[cfg(target_os = "linux")]
impl ProcFs {
    fn system() -> Self {
        Self {
            proc_root: PathBuf::from("/proc"),
            sys_root: PathBuf::from("/sys"),
        }
    }

    #[cfg(test)]
    fn new(proc_root: PathBuf, sys_root: PathBuf) -> Self {
        Self {
            proc_root,
            sys_root,
        }
    }

    fn pid_path(&self, pid: u32, leaf: &str) -> PathBuf {
        self.proc_root.join(pid.to_string()).join(leaf)
    }
}

#[cfg(target_os = "linux")]
const CPU_EMA_TAU: f64 = 1.0;
#[cfg(target_os = "linux")]
const SMAPS_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(target_os = "linux")]
// 96 × ~0,2 ms na thread de amostragem: varre os ~700 processos de um desktop
// carregado em poucos ticks. Com 24, a coluna PSS/Privado só tinha leitura
// fresca pra 24 linhas e o resto mostrava zero.
const SMAPS_PER_SAMPLE: usize = 96;
#[cfg(target_os = "linux")]
const FD_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(target_os = "linux")]
const FD_PER_SAMPLE: usize = 80;

#[cfg(target_os = "linux")]
struct StaticInfo {
    exe_path: String,
    cmdline: String,
    uid: Option<u32>,
    cwd: Option<String>,
    launcher: super::Launcher,
}

#[cfg(target_os = "linux")]
struct Live {
    cpu_ticks: u64,
    /// `cutime + cstime`: CPU dos filhos que já encerraram e o pai recolheu com `wait`.
    child_ticks: u64,
    io_bytes: u64,
    ema: f32,
    at: Instant,
}

#[cfg(target_os = "linux")]
struct CachedRead<T> {
    value: Option<T>,
    at: Instant,
}

#[cfg(target_os = "linux")]
type ProcessKey = (u32, u64);

#[cfg(target_os = "linux")]
fn read_file_into(path: &Path, buf: &mut String) -> bool {
    buf.clear();
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    file.read_to_string(buf).is_ok()
}

#[cfg(target_os = "linux")]
fn parse_ascii_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut val = 0u32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(val)
}

#[cfg(target_os = "linux")]
fn refresh_cached_reads<T>(
    cache: &mut HashMap<ProcessKey, CachedRead<T>>,
    candidates: &[(ProcessKey, u64)],
    now: Instant,
    interval: Duration,
    limit: usize,
    own: u32,
    mut read: impl FnMut(u32) -> Option<T>,
) {
    if limit == 0 {
        return;
    }
    let mut due: Vec<(Option<Instant>, ProcessKey, u64)> = Vec::new();
    for &(key, rss) in candidates {
        let prev_at = match cache.get(&key) {
            Some(c) if now.duration_since(c.at) < interval => continue,
            Some(c) => Some(c.at),
            None => None,
        };
        due.push((prev_at, key, rss));
    }
    // Unattempted entries first, then the oldest attempt. RSS and our own PID
    // only break ties: a fast-expiring large process must not starve the rest.
    let cmp = |a: &(Option<Instant>, ProcessKey, u64), b: &(Option<Instant>, ProcessKey, u64)| {
        a.0.cmp(&b.0)
            .then((b.1 .0 == own).cmp(&(a.1 .0 == own)))
            .then(b.2.cmp(&a.2))
            .then(a.1.cmp(&b.1))
    };
    if due.len() > limit {
        due.select_nth_unstable_by(limit, cmp);
        due.truncate(limit);
    }
    due.sort_unstable_by(cmp);
    for (_, key, _) in due {
        // Denied/disappeared processes get the same cooldown as successful reads.
        // A failed refresh clears the old value instead of reporting stale data.
        cache.insert(
            key,
            CachedRead {
                value: read(key.0),
                at: now,
            },
        );
    }
}

#[cfg(target_os = "linux")]
fn cached_value<T: Copy>(
    cache: &HashMap<ProcessKey, CachedRead<T>>,
    key: &ProcessKey,
) -> Option<T> {
    // Sem prazo de validade: a última leitura boa vale até a próxima tentativa.
    // Expirar em `interval` fazia PSS/Privado piscar pra zero em todo processo
    // fora da janela de releitura — dado atrasado uns segundos é melhor que dado
    // zerado. Leitura que falhou limpa o valor, e processo morto sai no retain.
    cache.get(key).and_then(|c| c.value)
}

pub struct Sampler {
    #[cfg(not(target_os = "linux"))]
    sys: System,
    ncpu: f32,
    #[cfg(not(target_os = "linux"))]
    prev_io: HashMap<u32, (u64, Instant, u64)>,
    #[cfg(target_os = "linux")]
    procfs: ProcFs,
    #[cfg(target_os = "linux")]
    fixed_ncpu: bool,
    #[cfg(target_os = "linux")]
    clk_tck: u64,
    #[cfg(target_os = "linux")]
    page_size: u64,
    #[cfg(target_os = "linux")]
    boot_time: u64,
    #[cfg(target_os = "linux")]
    statics: HashMap<(u32, u64), StaticInfo>,
    #[cfg(target_os = "linux")]
    live: HashMap<(u32, u64), Live>,
    #[cfg(target_os = "linux")]
    smaps: HashMap<ProcessKey, CachedRead<(u64, u64, u64)>>,
    #[cfg(target_os = "linux")]
    fds: HashMap<ProcessKey, CachedRead<u32>>,
    /// Instante da amostra anterior: a janela que o medidor do topo também mede.
    #[cfg(target_os = "linux")]
    last_at: Option<Instant>,
}

impl Sampler {
    pub fn new() -> Self {
        #[cfg(target_os = "linux")]
        {
            let procfs = ProcFs::system();
            let ncpu = sysconf_positive(libc::_SC_NPROCESSORS_ONLN) as f32;
            Self {
                ncpu: ncpu.max(1.0),
                fixed_ncpu: false,
                clk_tck: sysconf_positive(libc::_SC_CLK_TCK),
                page_size: sysconf_positive(libc::_SC_PAGESIZE),
                boot_time: boot_time_secs_in(&procfs),
                procfs,
                statics: HashMap::new(),
                live: HashMap::new(),
                smaps: HashMap::new(),
                fds: HashMap::new(),
                last_at: None,
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut sys = System::new();
            sys.refresh_cpu_usage();
            sys.refresh_processes_specifics(ProcessesToUpdate::All, true, process_refresh());
            let ncpu = sys.cpus().len().max(1) as f32;
            Self {
                sys,
                ncpu,
                prev_io: HashMap::new(),
            }
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    fn with_procfs(procfs: ProcFs, ncpu: f32, clk_tck: u64, page_size: u64) -> Self {
        let boot_time = boot_time_secs_in(&procfs);
        Self {
            ncpu: ncpu.max(1.0),
            fixed_ncpu: true,
            clk_tck: clk_tck.max(1),
            page_size: page_size.max(1),
            boot_time,
            procfs,
            statics: HashMap::new(),
            live: HashMap::new(),
            smaps: HashMap::new(),
            fds: HashMap::new(),
            last_at: None,
        }
    }

    pub fn sample(&mut self) -> Vec<ProcInfo> {
        #[cfg(target_os = "linux")]
        {
            self.sample_linux()
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.sample_sysinfo()
        }
    }

    #[cfg(target_os = "linux")]
    fn sample_linux(&mut self) -> Vec<ProcInfo> {
        // /proc covers the machine, independent of this process's affinity/cgroup.
        // Refresh for CPU hotplug as well as the initial sample.
        if !self.fixed_ncpu {
            self.ncpu = sysconf_positive(libc::_SC_NPROCESSORS_ONLN) as f32;
        }
        let now = Instant::now();
        // Janela desta amostra, a mesma que o medidor do topo cobre. `None` só na primeira.
        let window = self.last_at.map(|t| now.duration_since(t).as_secs_f64());
        self.last_at = Some(now);
        let uptime = read_uptime_secs_in(&self.procfs);
        let own = std::process::id();
        let own_uid = unsafe { libc::geteuid() };
        let Ok(dir) = std::fs::read_dir(&self.procfs.proc_root) else {
            return Vec::new();
        };
        let mut parsed = Vec::with_capacity(self.statics.len().max(64));
        let mut path_buf = self.procfs.proc_root.clone();
        let mut read_buf = String::with_capacity(1024);
        for entry in dir.flatten() {
            let fname = entry.file_name();
            let Some(pid) = parse_ascii_u32(fname.as_bytes()) else {
                continue;
            };
            path_buf.push(&fname);
            path_buf.push("stat");
            if !read_file_into(&path_buf, &mut read_buf) {
                path_buf.pop();
                path_buf.pop();
                continue;
            }
            let Some(stat) = parse_stat(&read_buf) else {
                path_buf.pop();
                path_buf.pop();
                continue;
            };
            if stat.pid != pid {
                path_buf.pop();
                path_buf.pop();
                continue;
            }
            // Real UID comes from lstat("/proc/<pid>") (`entry.metadata()`), not
            // fstat("/proc/<pid>/stat"): for PR_SET_DUMPABLE=0 / sandboxed processes
            // the kernel can expose root/nobody on inner files while /proc/<pid> keeps
            // the real UID. Cached in `self.statics` per `(pid, starttime)` so steady-state
            // ticks incur zero `lstat` calls.
            let key = (pid, stat.starttime);
            let uid = self
                .statics
                .get(&key)
                .and_then(|st| st.uid)
                .or_else(|| entry.metadata().ok().map(|m| m.uid()));
            let kthread = stat.vsize == 0 && stat.rss_pages == 0 && stat.state != Some('Z');
            let (virt, rss, shared) = if kthread {
                (0, 0, 0)
            } else {
                path_buf.set_file_name("statm");
                let parsed_m = if read_file_into(&path_buf, &mut read_buf) {
                    parse_statm(&read_buf, self.page_size)
                } else {
                    None
                };
                match parsed_m {
                    Some(m) => m,
                    None => (stat.vsize, stat.rss_pages.saturating_mul(self.page_size), 0),
                }
            };
            let io_bytes = if !kthread && (own_uid == 0 || uid == Some(own_uid)) {
                path_buf.set_file_name("io");
                if read_file_into(&path_buf, &mut read_buf) {
                    parse_io_bytes(&read_buf)
                } else {
                    0
                }
            } else {
                0
            };
            path_buf.pop();
            path_buf.pop();
            parsed.push(RawProc {
                pid,
                stat,
                uid,
                kthread,
                virt,
                rss,
                shared,
                io_bytes,
            });
        }

        let candidates: Vec<_> = parsed
            .iter()
            .map(|p| ((p.pid, p.stat.starttime), p.rss))
            .collect();
        let procfs = &self.procfs;
        refresh_cached_reads(
            &mut self.smaps,
            &candidates,
            now,
            SMAPS_INTERVAL,
            SMAPS_PER_SAMPLE,
            own,
            |pid| {
                if read_file_into(&procfs.pid_path(pid, "smaps_rollup"), &mut read_buf) {
                    parse_smaps_rollup(&read_buf)
                } else {
                    None
                }
            },
        );
        refresh_cached_reads(
            &mut self.fds,
            &candidates,
            now,
            FD_INTERVAL,
            FD_PER_SAMPLE,
            own,
            |pid| count_fds_in(procfs, pid),
        );

        let mut seen: HashSet<ProcessKey> = HashSet::with_capacity(parsed.len());
        let mut out = Vec::with_capacity(parsed.len());
        for p in parsed {
            let key = (p.pid, p.stat.starttime);
            seen.insert(key);
            let st = self.statics.entry(key).or_insert_with(|| {
                if p.kthread {
                    return StaticInfo {
                        exe_path: String::new(),
                        cmdline: String::new(),
                        uid: p.uid,
                        cwd: None,
                        launcher: super::Launcher::default(),
                    };
                }
                let uid = p.uid;
                let cmdline = read_cmdline_in(&self.procfs, p.pid);
                let exe = read_exe_in(&self.procfs, p.pid);
                let can_read_private = own_uid == 0 || uid == Some(own_uid);
                let cwd = if !exe.is_empty() && can_read_private {
                    read_cwd_in(&self.procfs, p.pid)
                } else {
                    None
                };
                let lines = if can_read_private {
                    read_environ_in(&self.procfs, p.pid)
                } else {
                    Vec::new()
                };
                let mut launcher = launcher_from_env_lines(&lines);
                let (unit, user_unit) = read_cgroup_unit_in(&self.procfs, p.pid);
                launcher.unit = unit;
                launcher.user_unit = user_unit;
                if launcher.steam_app_id.is_none() {
                    for hay in [cmdline.as_str(), exe.as_str()] {
                        if let Some(id) = crate::identity::parse_steam_id(hay) {
                            launcher.steam_app_id = Some(id);
                            break;
                        }
                    }
                }
                StaticInfo {
                    exe_path: exe,
                    cmdline,
                    uid,
                    cwd,
                    launcher,
                }
            });
            if st.uid.is_none() && p.uid.is_some() {
                st.uid = p.uid;
            }
            let ticks = p.stat.utime.saturating_add(p.stat.stime);
            let child_ticks = p.stat.cutime.saturating_add(p.stat.cstime);
            let (cpu_raw, cpu_pct, cpu_children, disk_bps) = match self.live.get(&key) {
                Some(prev) => {
                    let dt = now.duration_since(prev.at).as_secs_f64();
                    let raw = cpu_machine_pct(
                        ticks.saturating_sub(prev.cpu_ticks),
                        dt,
                        self.clk_tck,
                        self.ncpu,
                    );
                    let children = cpu_machine_pct(
                        child_ticks.saturating_sub(prev.child_ticks),
                        dt,
                        self.clk_tck,
                        self.ncpu,
                    );
                    let ema = smooth(prev.ema, raw, dt);
                    let disk = if dt > 0.0 {
                        p.io_bytes.saturating_sub(prev.io_bytes) as f64 / dt
                    } else {
                        0.0
                    };
                    (raw, ema, children, disk)
                }
                // Processo que nasceu depois da amostra anterior. Antes entrava com 0% e só
                // ganhava número na amostra seguinte, se ainda estivesse vivo — um `cargo`
                // ou `rg` de 4 s a 100% de um núcleo nunca aparecia, e o medidor do topo
                // ficava sem explicação. O kernel dá o instante de criação, então o total
                // acumulado já é uma taxa: dividido pela janela se nasceu dentro dela, pela
                // idade se é mais velho (só acontece se a leitura anterior falhou).
                None => match window {
                    Some(window) => {
                        let age = uptime - p.stat.starttime as f64 / self.clk_tck.max(1) as f64;
                        let dt = first_sample_window(window, age);
                        let raw = cpu_machine_pct(ticks, dt, self.clk_tck, self.ncpu);
                        let children = cpu_machine_pct(child_ticks, dt, self.clk_tck, self.ncpu);
                        (raw, raw, children, 0.0)
                    }
                    None => (0.0, 0.0, 0.0, 0.0),
                },
            };
            self.live.insert(
                key,
                Live {
                    cpu_ticks: ticks,
                    child_ticks,
                    io_bytes: p.io_bytes,
                    ema: cpu_pct,
                    at: now,
                },
            );
            let smaps = cached_value(&self.smaps, &key);
            let linux_memory = smaps.map(|m| (m.0, m.1));
            let swap = smaps.map(|m| m.2).unwrap_or(0);
            let private_ws = linux_memory
                .map(|m| m.0)
                .unwrap_or_else(|| p.rss.saturating_sub(p.shared));
            let name = if p.stat.name.is_empty() {
                format!("[pid {}]", p.pid)
            } else {
                p.stat.name
            };
            let name_lower = if name.is_ascii() {
                name.to_ascii_lowercase()
            } else {
                name.to_lowercase()
            };
            let unix = self
                .boot_time
                .saturating_add(p.stat.starttime / self.clk_tck.max(1));
            let create_time = unix_to_filetime(unix);
            out.push(ProcInfo {
                pid: p.pid,
                ppid: 0,
                raw_ppid: p.stat.ppid,
                name_lower,
                name,
                exe_path: st.exe_path.clone(),
                cmdline: st.cmdline.clone(),
                linux_memory,
                swap,
                cpu_secs: ticks as f64 / self.clk_tck.max(1) as f64,
                private_ws,
                working_set: p.rss,
                commit: p.virt,
                threads: p.stat.num_threads,
                handles: cached_value(&self.fds, &key),
                session: p.stat.session,
                create_time,
                cpu_pct,
                cpu_raw_pct: cpu_raw,
                cpu_children_pct: cpu_children,
                disk_bps,
                gpu_pct: 0.0,
                gpu_load: None,
                gpu_vram: None,
                kernel_state: p.stat.state,
                has_window: false,
                focused: false,
                window_title: None,
                window_class: None,
                uid: st.uid,
                cwd: st.cwd.clone(),
                launcher: st.launcher.clone(),
            });
        }
        self.statics.retain(|k, _| seen.contains(k));
        self.live.retain(|k, _| seen.contains(k));
        self.smaps.retain(|k, _| seen.contains(k));
        self.fds.retain(|k, _| seen.contains(k));

        let mut by_pid: HashMap<u32, i64> = HashMap::with_capacity(out.len());
        for p in &out {
            by_pid.insert(p.pid, p.create_time);
        }
        for p in out.iter_mut() {
            if p.raw_ppid != 0 && p.raw_ppid != p.pid {
                if let Some(&pct) = by_pid.get(&p.raw_ppid) {
                    if pct <= p.create_time {
                        p.ppid = p.raw_ppid;
                    }
                }
            }
        }
        out
    }

    #[cfg(not(target_os = "linux"))]
    fn sample_sysinfo(&mut self) -> Vec<ProcInfo> {
        self.sys
            .refresh_processes_specifics(ProcessesToUpdate::All, true, process_refresh());
        let now = Instant::now();
        let mut out = Vec::with_capacity(self.sys.processes().len());
        let mut seen = HashMap::new();

        for (pid, p) in self.sys.processes() {
            if matches!(p.thread_kind(), Some(sysinfo::ThreadKind::Userland)) {
                continue;
            }
            let pid_u = pid.as_u32();
            seen.insert(pid_u, ());
            let name = os(p.name());
            let exe = p
                .exe()
                .map(|x| x.to_string_lossy().into_owned())
                .unwrap_or_default();
            let cmdline = p.cmd().iter().map(os).collect::<Vec<_>>().join(" ");
            let lines: Vec<String> = p.environ().iter().map(os).collect();
            let launcher = launcher_from_env_lines(&lines);
            let io = p.disk_usage();
            let io_total = io.total_read_bytes.saturating_add(io.total_written_bytes);
            let disk_bps = match self.prev_io.get(&pid_u) {
                Some((prev, t0, start)) if *start == p.start_time() => {
                    let dt = now.duration_since(*t0).as_secs_f64();
                    if dt > 0.0 {
                        io_total.saturating_sub(*prev) as f64 / dt
                    } else {
                        0.0
                    }
                }
                _ => 0.0,
            };
            self.prev_io.insert(pid_u, (io_total, now, p.start_time()));

            let start = p.start_time();
            let create_time = unix_to_filetime(start);
            let rss = p.memory();
            let virt = p.virtual_memory();
            let cpu_pct = (p.cpu_usage() / self.ncpu).clamp(0.0, 100.0);
            let ppid = p.parent().map(|x| x.as_u32()).unwrap_or(0);
            let session = p.session_id().map(|s| s.as_u32()).unwrap_or(0);
            let threads = p.tasks().map(|t| t.len() as u32 + 1).unwrap_or(0);
            let name_lower = name.to_lowercase();
            out.push(ProcInfo {
                pid: pid_u,
                ppid: 0,
                raw_ppid: ppid,
                name,
                name_lower,
                exe_path: exe,
                cmdline,
                cpu_secs: 0.0,
                private_ws: rss,
                working_set: rss,
                commit: virt,
                threads,
                handles: None,
                session,
                create_time,
                cpu_pct,
                cpu_raw_pct: cpu_pct,
                cpu_children_pct: 0.0,
                disk_bps,
                gpu_pct: 0.0,
                gpu_load: None,
                gpu_vram: None,
                kernel_state: None,
                has_window: false,
                focused: false,
                window_title: None,
                window_class: None,
                uid: None,
                cwd: None,
                launcher,
            });
        }
        self.prev_io.retain(|k, _| seen.contains_key(k));

        let by_pid: HashMap<u32, i64> = out.iter().map(|p| (p.pid, p.create_time)).collect();
        for p in out.iter_mut() {
            if p.raw_ppid != 0 && p.raw_ppid != p.pid {
                if let Some(&pct) = by_pid.get(&p.raw_ppid) {
                    if pct <= p.create_time {
                        p.ppid = p.raw_ppid;
                    }
                }
            }
        }
        out
    }
}

#[cfg(not(target_os = "linux"))]
fn process_refresh() -> ProcessRefreshKind {
    ProcessRefreshKind::nothing()
        .with_memory()
        .with_cpu()
        .with_disk_usage()
        .with_exe(UpdateKind::OnlyIfNotSet)
        .with_cmd(UpdateKind::OnlyIfNotSet)
        .with_environ(UpdateKind::OnlyIfNotSet)
}

#[cfg(not(target_os = "linux"))]
fn os(s: impl AsRef<std::ffi::OsStr>) -> String {
    s.as_ref().to_string_lossy().into_owned()
}

fn unix_to_filetime(unix_secs: u64) -> i64 {
    (unix_secs as i64).saturating_mul(10_000_000) + 116_444_736_000_000_000
}

pub fn mem_status() -> MemStatus {
    #[cfg(target_os = "linux")]
    {
        mem_status_in(&ProcFs::system())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut sys = System::new();
        sys.refresh_memory();
        MemStatus {
            total_phys: sys.total_memory(),
            avail_phys: sys.available_memory(),
            total_commit: sys.total_memory().saturating_add(sys.total_swap()),
            avail_commit: sys.available_memory().saturating_add(sys.free_swap()),
            swap_used: sys.total_swap().saturating_sub(sys.free_swap()),
            swap_total: sys.total_swap(),
        }
    }
}

#[cfg(target_os = "linux")]
fn mem_status_in(procfs: &ProcFs) -> MemStatus {
    let text = std::fs::read_to_string(procfs.proc_root.join("meminfo")).unwrap_or_default();
    let mut total = 0u64;
    let mut avail = 0u64;
    let mut free = 0u64;
    let mut cached = 0u64;
    let mut buffers = 0u64;
    let mut reclaimable = 0u64;
    let mut shmem = 0u64;
    let mut swap_total = 0u64;
    let mut swap_free = 0u64;
    let mut committed_as = None;
    let mut commit_limit = None;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        match key {
            "MemTotal" => total = parse_kb_rest(rest).unwrap_or(0),
            "MemAvailable" => avail = parse_kb_rest(rest).unwrap_or(0),
            "MemFree" => free = parse_kb_rest(rest).unwrap_or(0),
            "Cached" => cached = parse_kb_rest(rest).unwrap_or(0),
            "Buffers" => buffers = parse_kb_rest(rest).unwrap_or(0),
            "SReclaimable" => reclaimable = parse_kb_rest(rest).unwrap_or(0),
            "Shmem" => shmem = parse_kb_rest(rest).unwrap_or(0),
            "SwapTotal" => swap_total = parse_kb_rest(rest).unwrap_or(0),
            "SwapFree" => swap_free = parse_kb_rest(rest).unwrap_or(0),
            "Committed_AS" => committed_as = parse_kb_rest(rest),
            "CommitLimit" => commit_limit = parse_kb_rest(rest),
            _ => {}
        }
    }
    let linux_commit = match (committed_as, commit_limit) {
        (Some(a), Some(b)) => Some((a, b)),
        _ => None,
    };
    MemStatus {
        linux_commit,
        free_phys: free,
        cached_phys: cached,
        buffers_phys: buffers,
        reclaimable_phys: reclaimable,
        shmem_phys: shmem,
        total_phys: total,
        avail_phys: avail,
        total_commit: linux_commit.map(|m| m.1).unwrap_or(0),
        avail_commit: linux_commit.map(|m| m.1.saturating_sub(m.0)).unwrap_or(0),
        swap_used: swap_total.saturating_sub(swap_free),
        swap_total,
    }
}

pub fn kill(pid: u32) -> KillOutcome {
    signal_pid(pid, libc::SIGKILL)
}

pub fn terminate(pid: u32) -> KillOutcome {
    signal_pid(pid, libc::SIGTERM)
}

/// Zombie não morre com sinal: já morreu. O que resolve é o pai chamar `wait`, e o
/// SIGCHLD é o toque que a maioria dos pais bem escritos atende.
pub fn nudge_parent(ppid: u32) -> KillOutcome {
    signal_pid(ppid, libc::SIGCHLD)
}

/// Estado e pai agora, direto do kernel: `(estado, ppid)`. `None` = o PID já sumiu.
///
/// O PPID da amostra pode estar velho: quando o pai morre, o kernel reparenta o zumbi
/// para o init ou para o subreaper mais próximo, e é esse novo pai que recolhe (ou não).
pub fn live_state(pid: u32) -> Option<(char, u32)> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let rest = &text[text.rfind(')')? + 1..];
        let mut it = rest.split_whitespace();
        let state = it.next()?.chars().next()?;
        let ppid = it.next()?.parse().ok()?;
        Some((state, ppid))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// Nome curto (`comm`) de um PID agora, mesmo que ele nunca tenha entrado numa amostra.
pub fn comm_of(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        let name = text.trim();
        (!name.is_empty()).then(|| name.to_string())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// True iff `pid` still exists and its start time matches `expected_create_time`,
/// preventing signals from reaching a recycled PID.
pub fn pid_matches(pid: u32, expected_create_time: i64) -> bool {
    #[cfg(target_os = "linux")]
    {
        static TIMING: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
        let &(boot_time, clk_tck) = TIMING.get_or_init(|| {
            (
                boot_time_secs_in(&ProcFs::system()),
                sysconf_positive(libc::_SC_CLK_TCK).max(1),
            )
        });
        pid_matches_in(
            &ProcFs::system(),
            boot_time,
            clk_tck,
            pid,
            expected_create_time,
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut sys = System::new();
        let spid = Pid::from_u32(pid);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[spid]),
            false,
            ProcessRefreshKind::nothing(),
        );
        let Some(p) = sys.process(spid) else {
            return false;
        };
        expected_create_time == 0 || unix_to_filetime(p.start_time()) == expected_create_time
    }
}

#[cfg(target_os = "linux")]
fn pid_matches_in(
    procfs: &ProcFs,
    boot_time: u64,
    clk_tck: u64,
    pid: u32,
    expected_create_time: i64,
) -> bool {
    let Ok(text) = std::fs::read_to_string(procfs.pid_path(pid, "stat")) else {
        return false;
    };
    let Some(stat) = parse_stat(&text) else {
        return false;
    };
    if expected_create_time == 0 {
        return true;
    }
    let unix = boot_time.saturating_add(stat.starttime / clk_tck.max(1));
    unix_to_filetime(unix) == expected_create_time
}

fn signal_pid(pid: u32, sig: i32) -> KillOutcome {
    // POSIX treats 0 and negative PIDs as process groups, not individual tasks.
    if pid == 0 || pid > i32::MAX as u32 {
        return KillOutcome::Invalid;
    }
    let rc = unsafe { libc::kill(pid as i32, sig) };
    if rc == 0 {
        KillOutcome::Signaled
    } else {
        match std::io::Error::last_os_error().raw_os_error() {
            Some(1) => KillOutcome::Denied,
            Some(3) => KillOutcome::AlreadyGone,
            Some(code) => KillOutcome::Failed(format!("errno {code}")),
            None => KillOutcome::Failed("erro desconhecido".into()),
        }
    }
}

pub fn is_admin() -> bool {
    unsafe { libc::geteuid() == 0 }
}

pub fn enable_debug_privilege() {}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
fn _pid_ty(_: Pid) {}

#[cfg(target_os = "linux")]
struct RawProc {
    pid: u32,
    stat: Stat,
    uid: Option<u32>,
    kthread: bool,
    virt: u64,
    rss: u64,
    shared: u64,
    io_bytes: u64,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stat {
    pid: u32,
    name: String,
    state: Option<char>,
    ppid: u32,
    session: u32,
    utime: u64,
    stime: u64,
    cutime: u64,
    cstime: u64,
    num_threads: u32,
    starttime: u64,
    vsize: u64,
    rss_pages: u64,
}

#[cfg(target_os = "linux")]
fn parse_ascii_u64(s: &str) -> Option<u64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut val = 0u64;
    for &b in bytes {
        let d = b.wrapping_sub(b'0');
        if d > 9 {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u64::from(d))?;
    }
    Some(val)
}

#[cfg(target_os = "linux")]
fn parse_stat(text: &str) -> Option<Stat> {
    let start = text.find('(')?;
    let end = text.rfind(')')?;
    if end <= start {
        return None;
    }
    let pid = parse_ascii_u32(text[..start].trim().as_bytes())?;
    let name = text[start + 1..end].to_string();
    // After comm: state(0) ppid(1) pgrp(2) session(3) tty(4) tpgid(5) flags(6) minflt(7)
    // cminflt(8) majflt(9) cmajflt(10) utime(11) stime(12) cutime(13) cstime(14) priority(15)
    // nice(16) num_threads(17) itrealvalue(18) starttime(19) vsize(20) rss(21)
    let mut it = text[end + 1..].split_ascii_whitespace();
    let state = it.next()?.chars().next();
    let ppid = parse_ascii_u32(it.next()?.as_bytes())?;
    let session = parse_ascii_u32(it.nth(1)?.as_bytes())?;
    let utime = parse_ascii_u64(it.nth(7)?)?;
    let stime = parse_ascii_u64(it.next()?)?;
    let cutime = parse_ascii_u64(it.next()?)?;
    let cstime = parse_ascii_u64(it.next()?)?;
    let num_threads = parse_ascii_u32(it.nth(2)?.as_bytes())?;
    let starttime = parse_ascii_u64(it.nth(1)?)?;
    let vsize = parse_ascii_u64(it.next()?)?;
    let rss_pages = parse_ascii_u64(it.next()?)?;
    Some(Stat {
        pid,
        name,
        state,
        ppid,
        session,
        utime,
        stime,
        cutime,
        cstime,
        num_threads,
        starttime,
        vsize,
        rss_pages,
    })
}

#[cfg(target_os = "linux")]
fn parse_statm(text: &str, page_size: u64) -> Option<(u64, u64, u64)> {
    let mut it = text.split_ascii_whitespace();
    let size = parse_ascii_u64(it.next()?)?;
    let resident = parse_ascii_u64(it.next()?)?;
    let shared = parse_ascii_u64(it.next()?)?;
    Some((
        size.saturating_mul(page_size),
        resident.saturating_mul(page_size),
        shared.saturating_mul(page_size),
    ))
}

#[cfg(target_os = "linux")]
fn sysconf_positive(name: libc::c_int) -> u64 {
    let n = unsafe { libc::sysconf(name) };
    if n > 0 {
        n as u64
    } else {
        1
    }
}

#[cfg(target_os = "linux")]
fn boot_time_secs_in(procfs: &ProcFs) -> u64 {
    let Ok(text) = std::fs::read_to_string(procfs.proc_root.join("stat")) else {
        return 0;
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            return rest.trim().parse().unwrap_or(0);
        }
    }
    0
}

#[cfg(target_os = "linux")]
fn read_cmdline_in(procfs: &ProcFs, pid: u32) -> String {
    let Ok(bytes) = std::fs::read(procfs.pid_path(pid, "cmdline")) else {
        return String::new();
    };
    let parts: Vec<&str> = bytes
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| std::str::from_utf8(p).unwrap_or(""))
        .filter(|s| !s.is_empty())
        .collect();
    parts.join(" ")
}

#[cfg(target_os = "linux")]
fn read_exe_in(procfs: &ProcFs, pid: u32) -> String {
    std::fs::read_link(procfs.pid_path(pid, "exe"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn read_cwd_in(procfs: &ProcFs, pid: u32) -> Option<String> {
    std::fs::read_link(procfs.pid_path(pid, "cwd"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

#[cfg(target_os = "linux")]
fn read_environ_in(procfs: &ProcFs, pid: u32) -> Vec<String> {
    let Ok(bytes) = std::fs::read(procfs.pid_path(pid, "environ")) else {
        return Vec::new();
    };
    bytes
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect()
}

/// Folha do cgroup v2 (`0::/user.slice/.../hermes-gateway.service` → `hermes-gateway.service`)
/// e flag indicando se pertence a `user@<uid>.service`. Lida uma vez por (pid, starttime).
#[cfg(target_os = "linux")]
fn read_cgroup_unit_in(procfs: &ProcFs, pid: u32) -> (Option<String>, bool) {
    let Ok(text) = std::fs::read_to_string(procfs.pid_path(pid, "cgroup")) else {
        return (None, false);
    };
    (parse_unit(&text), text.contains("user@"))
}

#[cfg(target_os = "linux")]
pub(crate) fn parse_unit(cgroup: &str) -> Option<String> {
    let path = cgroup
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .or_else(|| cgroup.lines().next()?.rsplit(':').next())?;
    let leaf = path.trim().trim_end_matches('/').rsplit('/').next()?;
    (leaf.ends_with(".service") || leaf.ends_with(".scope")).then(|| leaf.to_string())
}

#[cfg(target_os = "linux")]
fn parse_io_bytes(text: &str) -> u64 {
    let mut read: Option<u64> = None;
    let mut write: Option<u64> = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("read_bytes:") {
            read = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("write_bytes:") {
            write = v.trim().parse().ok();
        }
    }
    read.unwrap_or(0).saturating_add(write.unwrap_or(0))
}

#[cfg(target_os = "linux")]
fn count_fds_in(procfs: &ProcFs, pid: u32) -> Option<u32> {
    let n = std::fs::read_dir(procfs.pid_path(pid, "fd")).ok()?.count();
    Some(n as u32)
}

#[cfg(target_os = "linux")]
fn cpu_machine_pct(delta_ticks: u64, dt: f64, clk_tck: u64, ncpu: f32) -> f32 {
    if dt <= 0.0 || clk_tck == 0 || ncpu <= 0.0 {
        return 0.0;
    }
    let seconds = delta_ticks as f64 / clk_tck as f64;
    ((seconds / dt / ncpu as f64) * 100.0).clamp(0.0, 100.0) as f32
}

/// Janela sobre a qual dividir o CPU acumulado de um processo visto pela primeira vez.
/// Nasceu dentro da janela: tudo que acumulou aconteceu nela, divide pela janela e o
/// número é comparável ao medidor do topo. Mais velho que a janela: só dá pra falar da
/// média de vida. Idade inválida (relógio andou pra trás) cai na janela.
#[cfg(target_os = "linux")]
fn first_sample_window(window: f64, age: f64) -> f64 {
    if age.is_finite() && age > window {
        age
    } else {
        window
    }
}

#[cfg(target_os = "linux")]
fn read_uptime_secs_in(procfs: &ProcFs) -> f64 {
    std::fs::read_to_string(procfs.proc_root.join("uptime"))
        .ok()
        .and_then(|t| t.split_whitespace().next()?.parse().ok())
        .unwrap_or(0.0)
}

#[cfg(target_os = "linux")]
fn smooth(prev: f32, raw: f32, dt: f64) -> f32 {
    if dt <= 0.0 {
        return prev;
    }
    let a = 1.0 - (-dt / CPU_EMA_TAU).exp();
    (a as f32) * raw + (1.0 - a as f32) * prev
}

#[cfg(target_os = "linux")]
fn parse_kb_rest(rest: &str) -> Option<u64> {
    let mut fields = rest.split_ascii_whitespace();
    let value = parse_ascii_u64(fields.next()?)?;
    if fields.next()? != "kB" {
        return None;
    }
    value.checked_mul(1024)
}

#[cfg(all(test, target_os = "linux"))]
fn kb_field(text: &str, key: &str) -> Option<u64> {
    let key = key.trim_end_matches(':');
    for line in text.lines() {
        let Some((k, rest)) = line.split_once(':') else {
            continue;
        };
        if k.trim() == key {
            return parse_kb_rest(rest);
        }
    }
    None
}

/// Memória que não é de processo, lida do `/proc/meminfo`, do zram e dos tmpfs.
/// `None` só quando o `/proc/meminfo` não abre.
#[cfg(target_os = "linux")]
pub fn linux_mem() -> Option<super::LinuxMem> {
    linux_mem_in(&ProcFs::system())
}

#[cfg(target_os = "linux")]
fn linux_mem_in(procfs: &ProcFs) -> Option<super::LinuxMem> {
    let text = std::fs::read_to_string(procfs.proc_root.join("meminfo")).ok()?;
    let mut shmem = 0u64;
    let mut swap_total = 0u64;
    let mut swap_free = 0u64;
    let mut kernel = 0u64;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        match key {
            "Shmem" => shmem = parse_kb_rest(rest).unwrap_or(0),
            "SwapTotal" => swap_total = parse_kb_rest(rest).unwrap_or(0),
            "SwapFree" => swap_free = parse_kb_rest(rest).unwrap_or(0),
            "SUnreclaim" | "KernelStack" | "PageTables" | "SecPageTables" | "Percpu"
            | "VmallocUsed" => {
                kernel = kernel.saturating_add(parse_kb_rest(rest).unwrap_or(0));
            }
            _ => {}
        }
    }
    let (zram_orig, zram_used) = zram_totals_in(procfs);
    let tmpfs = user_tmpfs_in(procfs);
    Some(super::LinuxMem {
        shmem,
        zram_used,
        zram_orig,
        swap_used: swap_total.saturating_sub(swap_free),
        kernel,
        tmp_top: tmp_top(&tmpfs),
        tmpfs,
    })
}

/// (dados originais, RAM ocupada) somando todos os `/sys/block/zram*`.
#[cfg(target_os = "linux")]
fn zram_totals_in(procfs: &ProcFs) -> (u64, u64) {
    let Ok(rd) = std::fs::read_dir(procfs.sys_root.join("block")) else {
        return (0, 0);
    };
    let mut total = (0, 0);
    for e in rd.flatten() {
        if !e.file_name().to_string_lossy().starts_with("zram") {
            continue;
        }
        if let Ok(t) = std::fs::read_to_string(e.path().join("mm_stat")) {
            let (orig, used) = parse_mm_stat(&t);
            total.0 += orig;
            total.1 += used;
        }
    }
    total
}

/// `mm_stat`: orig_data_size compr_data_size mem_used_total ... (bytes).
#[cfg(target_os = "linux")]
fn parse_mm_stat(text: &str) -> (u64, u64) {
    let n: Vec<u64> = text
        .split_whitespace()
        .filter_map(|x| x.parse().ok())
        .collect();
    (
        n.first().copied().unwrap_or(0),
        n.get(2).copied().unwrap_or(0),
    )
}

/// tmpfs onde o usuário escreve arquivos (`/tmp`, `/dev/shm`, `/run/user/N`), com o usado.
/// Ficam de fora os de sistema (`/run`, credenciais), que o usuário não tem como limpar.
#[cfg(target_os = "linux")]
fn user_tmpfs_in(procfs: &ProcFs) -> Vec<(String, u64)> {
    let mounts = std::fs::read_to_string(procfs.proc_root.join("self/mounts")).unwrap_or_default();
    let mut out: Vec<(String, u64)> = Vec::new();
    for line in mounts.lines() {
        let mut it = line.split_whitespace();
        let (Some(_), Some(dir), Some(fs)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        if fs != "tmpfs" {
            continue;
        }
        let dir = dir.replace("\\040", " ");
        let user_dir = dir == "/tmp"
            || dir == "/dev/shm"
            || dir == "/var/tmp"
            || dir.starts_with("/run/user/");
        if !user_dir || out.iter().any(|(d, _)| *d == dir) {
            continue;
        }
        if let Some(used) = statvfs_used(&dir) {
            out.push((dir, used));
        }
    }
    out.sort_by_key(|(_, b)| std::cmp::Reverse(*b));
    out
}

#[cfg(target_os = "linux")]
fn statvfs_used(dir: &str) -> Option<u64> {
    let c = std::ffi::CString::new(dir).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_blocks.saturating_sub(st.f_bfree)) as u64 * st.f_frsize as u64)
}

/// Maiores pastas dos tmpfs. Percorrer 15 GB de `/tmp` a cada 2 s seria desperdício,
/// então a lista é refeita no máximo a cada 2 minutos e só para tmpfs com mais de 512 MB.
#[cfg(target_os = "linux")]
fn tmp_top(tmpfs: &[(String, u64)]) -> Vec<(String, u64)> {
    use std::sync::Mutex;
    type TmpTopCache = Option<(Instant, Vec<(String, u64)>)>;
    static CACHE: Mutex<TmpTopCache> = Mutex::new(None);
    const EVERY: Duration = Duration::from_secs(120);
    if let Ok(c) = CACHE.lock() {
        if let Some((at, top)) = c.as_ref() {
            if at.elapsed() < EVERY {
                return top.clone();
            }
        }
    }
    let mut top = Vec::new();
    for (dir, used) in tmpfs {
        if *used >= 512 * 1024 * 1024 {
            top.extend(largest_dirs(std::path::Path::new(dir), 4));
        }
    }
    top.sort_by_key(|(_, b)| std::cmp::Reverse(*b));
    top.truncate(6);
    if let Ok(mut c) = CACHE.lock() {
        *c = Some((Instant::now(), top.clone()));
    }
    top
}

/// Filhas de `dir` por tamanho. Se uma filha tem mais da metade da mãe, desce nela:
/// `/tmp` → `/tmp/claude-1000` → as pastas de sessão que de fato pesam.
#[cfg(target_os = "linux")]
fn largest_dirs(dir: &std::path::Path, depth: u32) -> Vec<(String, u64)> {
    use std::os::unix::fs::MetadataExt;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut kids: Vec<(std::path::PathBuf, u64)> = rd
        .flatten()
        .filter_map(|e| {
            let md = e.metadata().ok()?;
            let bytes = if md.is_dir() {
                du_bytes(&e.path())
            } else {
                md.blocks() * 512
            };
            Some((e.path(), bytes))
        })
        .collect();
    kids.sort_by_key(|(_, b)| std::cmp::Reverse(*b));
    let total: u64 = kids.iter().map(|(_, b)| b).sum();
    if depth > 0 {
        if let Some((path, bytes)) = kids.first() {
            if *bytes > total / 2 && path.is_dir() {
                let mut out = largest_dirs(path, depth - 1);
                if !out.is_empty() {
                    out.extend(
                        kids.iter()
                            .skip(1)
                            .filter(|(_, b)| *b >= 64 * 1024 * 1024)
                            .map(|(p, b)| (p.display().to_string(), *b)),
                    );
                    return out;
                }
            }
        }
    }
    kids.into_iter()
        .filter(|(_, b)| *b >= 64 * 1024 * 1024)
        .map(|(p, b)| (p.display().to_string(), b))
        .collect()
}

#[cfg(target_os = "linux")]
fn du_bytes(path: &std::path::Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let mut bytes = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            if md.file_type().is_symlink() {
                continue;
            }
            if md.is_dir() {
                stack.push(e.path());
            } else {
                bytes += md.blocks() * 512;
            }
        }
    }
    bytes
}

#[cfg(target_os = "linux")]
/// (privado, PSS, swap). Swap ausente (kernel sem swap) vale zero, não invalida a leitura.
fn parse_smaps_rollup(text: &str) -> Option<(u64, u64, u64)> {
    let mut priv_clean = None;
    let mut priv_dirty = None;
    let mut pss = None;
    let mut swap = 0u64;
    let mut saw_swap = false;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        match key {
            "Pss" => pss = parse_kb_rest(rest),
            "Private_Clean" => priv_clean = parse_kb_rest(rest),
            "Private_Dirty" => priv_dirty = parse_kb_rest(rest),
            "Swap" => {
                swap = parse_kb_rest(rest).unwrap_or(0);
                saw_swap = true;
            }
            _ => continue,
        }
        if priv_clean.is_some() && priv_dirty.is_some() && pss.is_some() && saw_swap {
            break;
        }
    }
    let private = priv_clean?.checked_add(priv_dirty?)?;
    Some((private, pss?, swap))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn cgroup_leaf_is_the_systemd_unit() {
        assert_eq!(
            parse_unit("0::/user.slice/user-1000.slice/user@1000.service/app.slice/hermes-gateway.service\n").as_deref(),
            Some("hermes-gateway.service")
        );
        assert_eq!(
            parse_unit("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-agent\\x2dbench.slice/agent-bench@dailywork-campanhas.service").as_deref(),
            Some("agent-bench@dailywork-campanhas.service")
        );
        assert_eq!(parse_unit("0::/\n"), None);
        assert_eq!(
            parse_unit("0::/user.slice/user-1000.slice/user@1000.service/app.slice\n"),
            None
        );
    }

    #[test]
    fn zram_mm_stat_gives_original_and_ram_used() {
        let text = "28569112576 16113906892 16523882496        0 25410187264   192843 14694228  2706349 15112335\n";
        assert_eq!(parse_mm_stat(text), (28569112576, 16523882496));
        assert_eq!(parse_mm_stat(""), (0, 0));
    }

    #[test]
    fn private_and_proportional_memory_are_not_rss() {
        let text = "Rss: 900 kB\nPss: 450 kB\nPrivate_Clean: 100 kB\nPrivate_Dirty: 200 kB\n";
        assert_eq!(parse_smaps_rollup(text), Some((300 * 1024, 450 * 1024, 0)));
        let swapped = format!("{text}Swap: 2048 kB\n");
        assert_eq!(
            parse_smaps_rollup(&swapped),
            Some((300 * 1024, 450 * 1024, 2048 * 1024))
        );
        assert_eq!(parse_smaps_rollup("Rss: 900 kB"), None);
        assert_eq!(kb_field("Pss: invalid kB", "Pss:"), None);
        assert_eq!(kb_field("Pss: 450 MB", "Pss:"), None);
    }

    #[test]
    fn parse_stat_keeps_comm_with_spaces_and_parens() {
        let line = "1234 (Web Content) S 1200 1200 1200 0 -1 4194304 0 0 0 0 100 50 0 0 20 0 42 0 999 1099511627776 2048 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0\n";
        let s = parse_stat(line).unwrap();
        assert_eq!(s.pid, 1234);
        assert_eq!(s.name, "Web Content");
        assert_eq!(s.state, Some('S'));
        assert_eq!(s.ppid, 1200);
        assert_eq!(s.session, 1200);
        assert_eq!(s.utime, 100);
        assert_eq!(s.stime, 50);
        assert_eq!(s.num_threads, 42);
        assert_eq!(s.starttime, 999);
        assert_eq!(s.vsize, 1099511627776);
        assert_eq!(s.rss_pages, 2048);
    }

    #[test]
    fn parse_statm_scales_pages() {
        assert_eq!(
            parse_statm("100 50 10 1 0 20 0\n", 4096),
            Some((409600, 204800, 40960))
        );
        assert_eq!(parse_statm("bad", 4096), None);
    }

    #[test]
    fn first_sample_uses_the_window_unless_the_process_is_older() {
        assert_eq!(first_sample_window(5.0, 1.2), 5.0);
        assert_eq!(first_sample_window(5.0, 5.0), 5.0);
        assert_eq!(first_sample_window(5.0, 40.0), 40.0);
        assert_eq!(first_sample_window(5.0, -0.5), 5.0);
        assert_eq!(first_sample_window(5.0, f64::NAN), 5.0);
        // Nasceu há 2 s dentro de uma janela de 5 s e queimou 2 s de um núcleo em 4:
        // 2 s / 5 s / 4 núcleos = 10% da máquina, o mesmo que o medidor do topo credita.
        assert_eq!(
            cpu_machine_pct(200, first_sample_window(5.0, 2.0), 100, 4.0),
            10.0
        );
    }

    #[test]
    fn cpu_percent_is_share_of_the_machine() {
        // 100 ticks @ 100 Hz = 1s of CPU in a 1s window on 4 cores → 25%.
        assert_eq!(cpu_machine_pct(100, 1.0, 100, 4.0), 25.0);
        assert_eq!(cpu_machine_pct(400, 1.0, 100, 4.0), 100.0);
        assert_eq!(cpu_machine_pct(0, 1.0, 100, 4.0), 0.0);
        assert_eq!(cpu_machine_pct(100, 0.0, 100, 4.0), 0.0);
    }

    #[test]
    fn sampling_does_not_turn_threads_into_processes() {
        // Comparar com uma segunda leitura do /proc/self/status é corrida: os outros testes
        // do mesmo binário abrem e fecham threads entre as duas leituras. O que precisa valer
        // é que uma thread viva não vira linha própria e entra na contagem do processo.
        let (tid_tx, tid_rx) = std::sync::mpsc::channel::<u32>();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let tid = unsafe { libc::syscall(libc::SYS_gettid) } as u32;
            tid_tx.send(tid).unwrap();
            let _ = rx.recv();
        });
        let tid = tid_rx.recv().unwrap();
        let own = std::process::id();
        assert_ne!(tid, own);
        assert!(std::path::Path::new(&format!("/proc/self/task/{tid}")).exists());
        let mut sampler = Sampler::new();
        let rows = sampler.sample();
        let process = rows.iter().find(|p| p.pid == own).unwrap();
        assert!(rows.iter().all(|p| p.pid != tid));
        assert!(process.threads >= 2);
        assert!(process.private_ws <= process.working_set || process.working_set == 0);
        tx.send(()).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn global_commit_can_exceed_limit() {
        let mem = MemStatus {
            linux_commit: Some((300, 200)),
            total_commit: 200,
            ..Default::default()
        };
        assert_eq!(mem.used_commit(), 300);
        assert!(mem_status().linux_commit.is_some());
    }

    #[test]
    fn kill_rejects_process_group_ids() {
        assert_eq!(kill(0), KillOutcome::Invalid);
        assert_eq!(kill(u32::MAX), KillOutcome::Invalid);
    }

    #[test]
    fn kill_missing_pid_is_already_gone() {
        assert_eq!(kill(i32::MAX as u32 - 7), KillOutcome::AlreadyGone);
    }

    fn open_stat_fds() -> usize {
        let dir = format!("/proc/{}/fd", std::process::id());
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                std::fs::read_link(e.path()).ok().is_some_and(|p| {
                    let s = p.to_string_lossy();
                    s.ends_with("/stat") || s.contains("/task/")
                })
            })
            .count()
    }

    #[test]
    fn sampling_does_not_pin_proc_stat_file_descriptors() {
        let before = open_stat_fds();
        let mut sampler = Sampler::new();
        for _ in 0..5 {
            let _ = sampler.sample();
        }
        let after = open_stat_fds();
        assert!(
            after.saturating_sub(before) < 32,
            "kept /proc stat FDs: before={before} after={after}"
        );
    }

    #[test]
    fn self_reports_open_file_descriptors() {
        let mut sampler = Sampler::new();
        let rows = sampler.sample();
        let own = rows.iter().find(|p| p.pid == std::process::id()).unwrap();
        assert!(
            own.handles.is_some_and(|n| n >= 3),
            "handles={:?}",
            own.handles
        );
    }

    #[test]
    fn thread_tids_are_not_listed_as_processes() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let _ = rx.recv();
        });
        let mut sampler = Sampler::new();
        let rows = sampler.sample();
        let own = std::process::id();
        let task_dir = format!("/proc/{own}/task");
        for e in std::fs::read_dir(task_dir).unwrap().flatten() {
            let tid: u32 = e.file_name().to_string_lossy().parse().unwrap();
            if tid != own {
                assert!(
                    !rows.iter().any(|p| p.pid == tid),
                    "thread {tid} leaked into process list"
                );
            }
        }
        tx.send(()).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn review_denied_reads_do_not_starve_later_processes() {
        for (limit, interval) in [
            (FD_PER_SAMPLE, FD_INTERVAL),
            (SMAPS_PER_SAMPLE, SMAPS_INTERVAL),
        ] {
            let now = Instant::now();
            let candidates: Vec<_> = (1..=limit as u32 + 1)
                .map(|pid| ((pid, 1), 1000 - pid as u64))
                .collect();
            let target = (limit as u32 + 1, 1);
            let mut cache = HashMap::new();
            for _ in 0..2 {
                refresh_cached_reads(&mut cache, &candidates, now, interval, limit, 0, |pid| {
                    (pid == target.0).then_some(3)
                });
            }
            assert_eq!(cached_value(&cache, &target), Some(3));
            assert_eq!(cached_value(&cache, &(1, 1)), None);
        }
    }

    #[test]
    fn review_expiring_cache_rotates_past_busy_processes() {
        let now = Instant::now();
        let candidates = [((1, 1), 300), ((2, 1), 200), ((3, 1), 100)];
        let mut cache = HashMap::new();
        let mut read_pids = Vec::new();
        for i in 0..3 {
            refresh_cached_reads(
                &mut cache,
                &candidates,
                now + Duration::from_secs(i * 6),
                SMAPS_INTERVAL,
                1,
                1,
                |pid| {
                    read_pids.push(pid);
                    Some(1)
                },
            );
        }
        assert_eq!(read_pids, vec![1, 2, 3]);
    }

    #[test]
    fn review_failed_refresh_is_unavailable_and_waits_for_retry() {
        let now = Instant::now();
        let key = (1, 1);
        let candidates = [(key, 1)];
        let mut cache = HashMap::new();
        refresh_cached_reads(&mut cache, &candidates, now, FD_INTERVAL, 1, 1, |_| Some(3));
        assert_eq!(cached_value(&cache, &key), Some(3));
        let expired = now + FD_INTERVAL;
        // Passado o intervalo o valor antigo continua valendo (não pisca pra None)…
        assert_eq!(cached_value(&cache, &key), Some(3));
        let mut retries = 0;
        for _ in 0..2 {
            refresh_cached_reads(&mut cache, &candidates, expired, FD_INTERVAL, 1, 1, |_| {
                retries += 1;
                None
            });
        }
        // …até uma releitura falhar de verdade: aí limpa, em vez de mentir dado velho.
        assert_eq!(cached_value(&cache, &key), None);
        assert_eq!(retries, 1);
    }

    #[test]
    fn review_cpu_counts_machine_even_with_thread_affinity() {
        let expected = sysconf_positive(libc::_SC_NPROCESSORS_ONLN) as f32;
        std::thread::spawn(move || {
            unsafe {
                let mut mask: libc::cpu_set_t = std::mem::zeroed();
                assert_eq!(
                    libc::sched_getaffinity(0, std::mem::size_of_val(&mask), &mut mask),
                    0
                );
                let first = (0..libc::CPU_SETSIZE as usize)
                    .find(|&n| libc::CPU_ISSET(n, &mask))
                    .unwrap();
                libc::CPU_ZERO(&mut mask);
                libc::CPU_SET(first, &mut mask);
                assert_eq!(
                    libc::sched_setaffinity(0, std::mem::size_of_val(&mask), &mask),
                    0
                );
            }
            let sampler = Sampler::new();
            assert_eq!(sampler.ncpu, expected);
            assert_eq!(
                cpu_machine_pct(100, 1.0, 100, sampler.ncpu),
                100.0 / expected
            );
        })
        .join()
        .unwrap();
    }

    #[test]
    fn first_sample_stays_cheap() {
        let mut sampler = Sampler::new();
        let t0 = Instant::now();
        let rows = sampler.sample();
        let elapsed = t0.elapsed();
        assert!(!rows.is_empty());
        assert!(
            elapsed < Duration::from_millis(750),
            "sample took {elapsed:?} for {} processes",
            rows.len()
        );
    }

    #[test]
    fn sample_linux_end_to_end_against_substituted_procfs() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!(
            "ramdog-procfs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let proc_root = base.join("proc");
        let sys_root = base.join("sys");
        std::fs::create_dir_all(proc_root.join("100/fd")).unwrap();
        std::fs::create_dir_all(proc_root.join("200/fd")).unwrap();
        std::fs::create_dir_all(proc_root.join("300/fd")).unwrap();
        std::fs::create_dir_all(sys_root.join("block/zram0")).unwrap();

        std::fs::write(proc_root.join("stat"), "cpu 0 0 0 0\nbtime 1700000000\n").unwrap();
        std::fs::write(proc_root.join("uptime"), "500.00 100.00\n").unwrap();
        std::fs::write(
            proc_root.join("meminfo"),
            concat!(
                "MemTotal:       16000000 kB\n",
                "MemFree:         2000000 kB\n",
                "MemAvailable:    8000000 kB\n",
                "Buffers:          500000 kB\n",
                "Cached:          3000000 kB\n",
                "SReclaimable:     400000 kB\n",
                "SUnreclaim:       300000 kB\n",
                "Shmem:            200000 kB\n",
                "SwapTotal:       4000000 kB\n",
                "SwapFree:        3000000 kB\n",
                "Committed_AS:    9000000 kB\n",
                "CommitLimit:     8000000 kB\n",
            ),
        )
        .unwrap();
        std::fs::write(
            sys_root.join("block/zram0/mm_stat"),
            "104857600 26214400 31457280 0 0 0 0 0\n",
        )
        .unwrap();

        // Helper to write a valid /proc/<pid>/stat line.
        // Fields after (comm): state ppid pgrp session tty tpgid flags minflt cminflt majflt cmajflt utime stime cutime cstime priority nice num_threads itrealvalue starttime vsize rss
        let write_stat = |pid: u32,
                          comm: &str,
                          state: char,
                          ppid: u32,
                          utime: u64,
                          cutime: u64,
                          starttime: u64| {
            let line = format!(
                "{pid} ({comm}) {state} {ppid} {pid} 1 0 -1 0 0 0 0 0 {utime} 0 {cutime} 0 20 0 4 0 {starttime} 4096000 1000\n"
            );
            std::fs::write(proc_root.join(format!("{pid}/stat")), line).unwrap();
        };

        // PID 100: parent started at t=100 ticks (1s after boot).
        write_stat(100, "parent", 'S', 1, 50, 0, 100);
        std::fs::write(proc_root.join("100/statm"), "1000 500 100 0 0 0 0\n").unwrap();
        std::fs::write(
            proc_root.join("100/smaps_rollup"),
            "Rss: 2048 kB\nPss: 1536 kB\nPrivate_Clean: 512 kB\nPrivate_Dirty: 512 kB\nSwap: 256 kB\n",
        )
        .unwrap();
        std::fs::write(proc_root.join("100/cmdline"), b"/usr/bin/node\0server.js\0").unwrap();
        std::fs::write(
            proc_root.join("100/cgroup"),
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/my-app.service\n",
        )
        .unwrap();
        std::fs::write(
            proc_root.join("100/io"),
            "read_bytes: 1024\nwrite_bytes: 2048\n",
        )
        .unwrap();
        std::fs::write(proc_root.join("100/fd/0"), "").unwrap();
        std::fs::write(proc_root.join("100/fd/1"), "").unwrap();
        let _ = symlink("/usr/bin/node", proc_root.join("100/exe"));
        let _ = symlink("/tmp/project", proc_root.join("100/cwd"));

        // PID 200: legitimate child of 100 (started later at t=200).
        write_stat(200, "child", 'S', 100, 10, 0, 200);
        std::fs::write(
            proc_root.join("200/cgroup"),
            "0::/system.slice/bg.service\n",
        )
        .unwrap();

        // PID 300: claims raw_ppid=200, but started BEFORE 200 (t=50 < t=200) -> recycled PID!
        write_stat(300, "recycled", 'S', 200, 5, 0, 50);

        let procfs = ProcFs::new(proc_root.clone(), sys_root.clone());
        let mut sampler = Sampler::with_procfs(procfs.clone(), 4.0, 100, 4096);

        let first = sampler.sample();
        assert_eq!(first.len(), 3);
        let p100 = first.iter().find(|p| p.pid == 100).unwrap();
        let p200 = first.iter().find(|p| p.pid == 200).unwrap();
        let p300 = first.iter().find(|p| p.pid == 300).unwrap();

        assert_eq!(p100.cmdline, "/usr/bin/node server.js");
        assert_eq!(p100.exe_path, "/usr/bin/node");
        assert_eq!(p100.cwd.as_deref(), Some("/tmp/project"));
        assert_eq!(p100.launcher.unit.as_deref(), Some("my-app.service"));
        assert!(p100.launcher.user_unit);
        assert_eq!(p100.linux_memory, Some((1024 * 1024, 1536 * 1024)));
        assert_eq!(p100.swap, 256 * 1024);
        assert_eq!(p100.handles, Some(2));
        assert!(p100.uid.is_some());

        assert_eq!(p200.ppid, 100);
        assert!(!p200.launcher.user_unit);
        assert_eq!(p200.launcher.unit.as_deref(), Some("bg.service"));

        // Recycled parent PID rejected because parent created after child.
        assert_eq!(p300.raw_ppid, 200);
        assert_eq!(p300.ppid, 0);

        // Verify mem_status_in and linux_mem_in against the same fake ProcFs.
        let ms = mem_status_in(&procfs);
        assert_eq!(ms.total_phys, 16_000_000 * 1024);
        assert_eq!(ms.avail_phys, 8_000_000 * 1024);
        assert_eq!(ms.free_phys, 2_000_000 * 1024);
        assert_eq!(ms.cached_phys, 3_000_000 * 1024);
        assert_eq!(ms.buffers_phys, 500_000 * 1024);
        assert_eq!(ms.reclaimable_phys, 400_000 * 1024);
        assert_eq!(ms.shmem_phys, 200_000 * 1024);
        assert_eq!(ms.swap_used, 1_000_000 * 1024);
        assert_eq!(ms.linux_commit, Some((9_000_000 * 1024, 8_000_000 * 1024)));

        let lm = linux_mem_in(&procfs).unwrap();
        assert_eq!(lm.zram_orig, 104_857_600);
        assert_eq!(lm.zram_used, 31_457_280);
        assert_eq!(lm.kernel, 300_000 * 1024);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pid_matches_detects_live_exited_and_recycled_start_time() {
        let root = std::env::temp_dir().join(format!("ramdog-pidmatch-{}", std::process::id()));
        let proc_root = root.join("proc");
        let sys_root = root.join("sys");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(proc_root.join("42")).unwrap();
        std::fs::write(
            proc_root.join("42/stat"),
            "42 (worker) S 1 42 42 0 -1 4194304 0 0 0 0 10 5 0 0 20 0 1 0 500 1000 10 0\n",
        )
        .unwrap();
        let procfs = ProcFs {
            proc_root,
            sys_root,
        };
        let boot_time = 1_700_000_000;
        let expected = unix_to_filetime(boot_time + 5);
        assert!(pid_matches_in(&procfs, boot_time, 100, 42, expected));
        assert!(!pid_matches_in(
            &procfs,
            boot_time,
            100,
            42,
            expected + 10_000_000
        ));
        assert!(!pid_matches_in(&procfs, boot_time, 100, 99, expected));
        assert!(pid_matches_in(&procfs, boot_time, 100, 42, 0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sampler_preserves_static_uid_independent_of_stat_file_owner() {
        let base = std::env::temp_dir().join(format!(
            "ramdog-uid-cache-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let proc_root = base.join("proc");
        let sys_root = base.join("sys");
        std::fs::create_dir_all(proc_root.join("555")).unwrap();
        std::fs::create_dir_all(&sys_root).unwrap();
        std::fs::write(proc_root.join("stat"), "btime 1700000000\n").unwrap();
        std::fs::write(proc_root.join("uptime"), "5000.0 0.0\n").unwrap();

        let write_stat = |starttime: u64| {
            let line = format!(
                "555 (sd-pam) S 1 555 1 0 -1 4194304 0 0 0 0 10 5 0 0 20 0 1 0 {starttime} 409600 100 0\n"
            );
            std::fs::write(proc_root.join("555/stat"), line).unwrap();
        };
        write_stat(100);

        let dir_uid = std::fs::symlink_metadata(proc_root.join("555"))
            .unwrap()
            .uid();
        let procfs = ProcFs::new(proc_root.clone(), sys_root);
        let mut sampler = Sampler::with_procfs(procfs, 4.0, 100, 4096);

        // First contact populates StaticInfo.uid from lstat("/proc/<pid>").
        let s1 = sampler.sample();
        let p1 = s1.iter().find(|p| p.pid == 555).unwrap();
        assert_eq!(p1.uid, Some(dir_uid));
        assert_eq!(sampler.statics.get(&(555, 100)).unwrap().uid, Some(dir_uid));

        // Simulate a cached StaticInfo whose /proc/<pid> UID differs from the
        // owner of /proc/<pid>/stat (as happens on PR_SET_DUMPABLE=0 processes):
        // subsequent ticks must preserve StaticInfo.uid rather than overwriting it
        // from fstat("/proc/<pid>/stat").
        let synthetic_uid = dir_uid.wrapping_add(12345);
        sampler.statics.get_mut(&(555, 100)).unwrap().uid = Some(synthetic_uid);
        let s2 = sampler.sample();
        let p2 = s2.iter().find(|p| p.pid == 555).unwrap();
        assert_eq!(p2.uid, Some(synthetic_uid));

        // If StaticInfo.uid is missing (None), the next tick refills it from
        // entry.metadata() (lstat("/proc/<pid>")).
        sampler.statics.get_mut(&(555, 100)).unwrap().uid = None;
        let s3 = sampler.sample();
        let p3 = s3.iter().find(|p| p.pid == 555).unwrap();
        assert_eq!(p3.uid, Some(dir_uid));
        assert_eq!(sampler.statics.get(&(555, 100)).unwrap().uid, Some(dir_uid));

        // Recycled PID with a new starttime gets a fresh lstat("/proc/<pid>").
        sampler.statics.get_mut(&(555, 100)).unwrap().uid = Some(synthetic_uid);
        write_stat(200);
        let s4 = sampler.sample();
        let p4 = s4.iter().find(|p| p.pid == 555).unwrap();
        assert_eq!(p4.uid, Some(dir_uid));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_stat_smaps_and_ascii_parsers_handle_malformed_and_overflow_edges() {
        assert!(parse_stat("").is_none());
        assert!(parse_stat("123 (only_open").is_none());
        assert!(parse_stat("123 )reversed(").is_none());
        // Truncated field list (< 22 fields after comm)
        assert!(parse_stat("123 (short) S 1 123 1 0 -1").is_none());
        // Overflowing numeric field
        assert!(parse_stat("99999999999999999999 (big) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 1 0 0").is_none());

        assert_eq!(parse_ascii_u32(b""), None);
        assert_eq!(parse_ascii_u32(b"12a"), None);
        assert_eq!(parse_ascii_u32(b"4294967295"), Some(u32::MAX));
        assert_eq!(parse_ascii_u32(b"4294967296"), None);
        assert_eq!(parse_ascii_u64(""), None);
        assert_eq!(parse_ascii_u64("-1"), None);
        assert_eq!(parse_ascii_u64("18446744073709551615"), Some(u64::MAX));
        assert_eq!(parse_ascii_u64("18446744073709551616"), None);

        // Missing Swap defaults to 0; missing Pss/Private returns None.
        let no_swap = "Pss: 100 kB\nPrivate_Clean: 40 kB\nPrivate_Dirty: 60 kB\n";
        assert_eq!(parse_smaps_rollup(no_swap), Some((100 * 1024, 100 * 1024, 0)));
        assert_eq!(parse_smaps_rollup("Pss: 100 kB\nPrivate_Clean: 40 kB\n"), None);
        assert_eq!(parse_smaps_rollup("Pss: 100 MB\nPrivate_Clean: 40 kB\nPrivate_Dirty: 60 kB\n"), None);
    }

    #[test]
    #[ignore = "micro-benchmark; run with cargo test --release bench_procfs_ -- --ignored --nocapture"]
    fn bench_procfs_refresh_and_parsers() {
        fn percentiles_ms(mut samples: Vec<f64>) -> (f64, f64) {
            samples.sort_by(|a, b| a.total_cmp(b));
            let p50 = samples[samples.len() / 2];
            let p95 = samples[((samples.len() as f64 * 0.95) as usize).min(samples.len() - 1)];
            (p50, p95)
        }

        let base = std::env::temp_dir().join(format!(
            "ramdog-bench-procfs-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let proc_root = base.join("proc");
        let sys_root = base.join("sys");
        std::fs::create_dir_all(&proc_root).unwrap();
        std::fs::create_dir_all(sys_root.join("block/zram0")).unwrap();
        std::fs::write(proc_root.join("stat"), "cpu 0 0 0 0\nbtime 1700000000\n").unwrap();
        std::fs::write(proc_root.join("uptime"), "86400.50 12000.00\n").unwrap();
        let meminfo = concat!(
            "MemTotal:       62914560 kB\n",
            "MemFree:         4194304 kB\n",
            "MemAvailable:   25165824 kB\n",
            "Buffers:         1048576 kB\n",
            "Cached:         16777216 kB\n",
            "SwapCached:        65536 kB\n",
            "Active:         20971520 kB\n",
            "Inactive:       12582912 kB\n",
            "SwapTotal:       8388608 kB\n",
            "SwapFree:        4194304 kB\n",
            "Dirty:             16384 kB\n",
            "Writeback:             0 kB\n",
            "AnonPages:      18874368 kB\n",
            "Mapped:          4194304 kB\n",
            "Shmem:           2097152 kB\n",
            "KReclaimable:    2097152 kB\n",
            "Slab:            3145728 kB\n",
            "SReclaimable:    2097152 kB\n",
            "SUnreclaim:      1048576 kB\n",
            "KernelStack:       65536 kB\n",
            "PageTables:       262144 kB\n",
            "SecPageTables:     32768 kB\n",
            "Percpu:            65536 kB\n",
            "VmallocUsed:      524288 kB\n",
            "CommitLimit:    39845888 kB\n",
            "Committed_AS:   32000000 kB\n",
        );
        std::fs::write(proc_root.join("meminfo"), meminfo).unwrap();
        std::fs::write(
            sys_root.join("block/zram0/mm_stat"),
            "2147483648 536870912 600000000 0 0 0 0 0\n",
        )
        .unwrap();

        let smaps_sample = concat!(
            "55a123400000-7fff98765000 ---p 00000000 00:00 0 [rollup]\n",
            "Rss:              262144 kB\n",
            "Pss:              196608 kB\n",
            "Pss_Dirty:        131072 kB\n",
            "Pss_Anon:         131072 kB\n",
            "Pss_File:          65536 kB\n",
            "Pss_Shmem:             0 kB\n",
            "Shared_Clean:      65536 kB\n",
            "Shared_Dirty:      16384 kB\n",
            "Private_Clean:     49152 kB\n",
            "Private_Dirty:    131072 kB\n",
            "Referenced:       200000 kB\n",
            "Anonymous:        131072 kB\n",
            "Swap:              16384 kB\n",
            "SwapPss:           16384 kB\n",
            "Locked:                0 kB\n",
        );

        let names = [
            "chrome",
            "node",
            "python3",
            "rustc",
            "cargo",
            "claude",
            "foot",
            "systemd",
            "kworker/u32:1",
            "brave",
        ];
        const PROCS: u32 = 400;
        let mut stat_lines = Vec::with_capacity(PROCS as usize);
        for i in 0..PROCS {
            let pid = 1000 + i;
            let ppid = if i < 10 { 1 } else { 1000 + (i % 10) };
            let comm = names[(i as usize) % names.len()];
            let is_kthread = comm.starts_with("kworker");
            let (vsize, rss_pages) = if is_kthread {
                (0u64, 0u64)
            } else {
                (500_000_000 + u64::from(i) * 4096, 10_000 + u64::from(i) * 16)
            };
            let dir = proc_root.join(pid.to_string());
            std::fs::create_dir_all(dir.join("fd")).unwrap();
            let line = format!(
                "{pid} ({comm}) S {ppid} {pid} 1 0 -1 4194304 100 0 10 0 {} {} 5 2 20 0 8 0 {} {vsize} {rss_pages} 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n",
                500 + i * 3,
                100 + i,
                1000 + i * 10
            );
            std::fs::write(dir.join("stat"), &line).unwrap();
            stat_lines.push(line);
            if !is_kthread {
                std::fs::write(
                    dir.join("statm"),
                    format!("{} {} 2000 0 0 0 0\n", vsize / 4096, rss_pages),
                )
                .unwrap();
                std::fs::write(
                    dir.join("io"),
                    format!("rchar: 1000\nwchar: 2000\nsyscr: 50\nsyscw: 40\nread_bytes: {}\nwrite_bytes: {}\n", i * 4096, i * 2048),
                )
                .unwrap();
                std::fs::write(dir.join("smaps_rollup"), smaps_sample).unwrap();
                std::fs::write(
                    dir.join("cmdline"),
                    format!("/usr/bin/{comm}\0--worker={i}\0--project=/home/lho/Projects/RamDog\0"),
                )
                .unwrap();
                std::fs::write(
                    dir.join("cgroup"),
                    "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-bench.scope\n",
                )
                .unwrap();
                for fd in 0..4 {
                    std::fs::write(dir.join(format!("fd/{fd}")), "").unwrap();
                }
            }
        }

        let procfs = ProcFs::new(proc_root, sys_root);
        let mut sampler = Sampler::with_procfs(procfs.clone(), 16.0, 100, 4096);
        // Warmup so static caches are populated (steady-state refresh)
        for _ in 0..5 {
            std::hint::black_box(sampler.sample());
        }

        let mut sample_times = Vec::with_capacity(60);
        for _ in 0..60 {
            let t0 = Instant::now();
            let rows = sampler.sample();
            sample_times.push(t0.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(rows.len(), PROCS as usize);
            std::hint::black_box(rows);
        }
        let (s_p50, s_p95) = percentiles_ms(sample_times);

        // Micro-bench pure parsers: parse_stat (400 lines × 25 = 10,000 parses) + parse_smaps_rollup (1,000 parses) + mem_status_in (500 calls)
        let mut parse_stat_times = Vec::with_capacity(50);
        for _ in 0..50 {
            let t0 = Instant::now();
            let mut acc = 0u64;
            for _ in 0..25 {
                for line in &stat_lines {
                    if let Some(st) = parse_stat(std::hint::black_box(line)) {
                        acc = acc.wrapping_add(st.utime).wrapping_add(st.rss_pages);
                    }
                }
            }
            parse_stat_times.push(t0.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(acc);
        }
        let (ps_p50, ps_p95) = percentiles_ms(parse_stat_times);

        let mut smaps_times = Vec::with_capacity(50);
        for _ in 0..50 {
            let t0 = Instant::now();
            let mut acc = 0u64;
            for _ in 0..2_000 {
                if let Some((priv_b, pss, swap)) =
                    parse_smaps_rollup(std::hint::black_box(smaps_sample))
                {
                    acc = acc.wrapping_add(priv_b).wrapping_add(pss).wrapping_add(swap);
                }
            }
            smaps_times.push(t0.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(acc);
        }
        let (sm_p50, sm_p95) = percentiles_ms(smaps_times);

        let mut mem_times = Vec::with_capacity(50);
        for _ in 0..50 {
            let t0 = Instant::now();
            let mut acc = 0u64;
            for _ in 0..100 {
                let ms = mem_status_in(std::hint::black_box(&procfs));
                acc = acc.wrapping_add(ms.total_phys).wrapping_add(ms.avail_phys);
            }
            mem_times.push(t0.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(acc);
        }
        let (m_p50, m_p95) = percentiles_ms(mem_times);

        // Also benchmark refresh_cached_reads selection over 800 candidates (100 calls)
        let candidates: Vec<(ProcessKey, u64)> = (0..800u32)
            .map(|i| ((1000 + i, u64::from(i) * 10), u64::from(i) * 4096))
            .collect();
        let mut rcr_times = Vec::with_capacity(50);
        for _ in 0..50 {
            let mut cache: HashMap<ProcessKey, CachedRead<u32>> = candidates
                .iter()
                .enumerate()
                .map(|(idx, (k, _))| {
                    (
                        *k,
                        CachedRead {
                            value: Some(idx as u32),
                            at: Instant::now() - Duration::from_secs(10 + (idx % 20) as u64),
                        },
                    )
                })
                .collect();
            let now = Instant::now();
            let t0 = Instant::now();
            for _ in 0..100 {
                refresh_cached_reads(
                    &mut cache,
                    std::hint::black_box(&candidates),
                    now,
                    Duration::from_secs(5),
                    96,
                    1005,
                    Some,
                );
            }
            rcr_times.push(t0.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(cache.len());
        }
        let (rcr_p50, rcr_p95) = percentiles_ms(rcr_times);

        println!("BENCH_RAMDOG procfs_sample_400procs p50={s_p50:.3}ms p95={s_p95:.3}ms");
        println!("BENCH_RAMDOG parse_stat_10k p50={ps_p50:.3}ms p95={ps_p95:.3}ms");
        println!("BENCH_RAMDOG parse_smaps_rollup_2k p50={sm_p50:.3}ms p95={sm_p95:.3}ms");
        println!("BENCH_RAMDOG mem_status_in_100x p50={m_p50:.3}ms p95={m_p95:.3}ms");
        println!("BENCH_RAMDOG refresh_cached_reads_800x100 p50={rcr_p50:.3}ms p95={rcr_p95:.3}ms");

        let _ = std::fs::remove_dir_all(&base);
    }
}
