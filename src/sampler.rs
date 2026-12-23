//! Background sampling thread: collects processes, memory, desktop windows, GPU,
//! and sensors into one complete `Snapshot` consumed identically by `App` and `Gerenciador`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use egui::TextureHandle;

use crate::hwtemp::{HwCmd, HwTemp, HwTempReader};
use crate::icons::{icon_for_exe, RgbaIcon};
use crate::metrics::{Metrics, SysSample};
use crate::procs::{memory_snapshot, KernelMem, MemStatus, ProcInfo, Sampler};

/// Mapped desktop window captured alongside the process snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopWindow {
    pub address: String,
    pub pid: u32,
    pub title: String,
    pub class: String,
    pub focused: bool,
}

pub struct Snapshot {
    pub procs: Vec<ProcInfo>,
    /// Mapped desktop windows in compositor order (empty where no window backend exists).
    pub windows: Vec<DesktopWindow>,
    pub mem: MemStatus,
    /// Kernel memory outside any process row.
    pub kernel: KernelMem,
    /// (lowercase exe path, icon) — only newly seen executables.
    pub new_icons: Vec<(String, Option<RgbaIcon>)>,
    pub taken: Instant,
    pub sample_ms: f32,
    /// Machine-wide CPU, GPU, disk, and load average; per-process GPU is already applied on `procs`.
    pub sys: SysSample,
    /// `false` when per-process GPU telemetry is unavailable so UI explains instead of showing 0.
    pub gpu_per_proc: bool,
    /// Hardware temperatures & fan telemetry.
    pub hwtemp: HwTemp,
}

pub struct SamplerHandle {
    pub rx: Receiver<Snapshot>,
    pub interval_ms: Arc<AtomicU64>,
    pub paused: Arc<AtomicBool>,
    pub force: Arc<AtomicBool>,
    /// Fan-control command channel for the thermal helper (`None` if unsupported).
    pub hw_cmd: Option<HwCmd>,
}

impl SamplerHandle {
    /// Drain queued snapshots and return only the newest one, so the UI never processes stale frames.
    pub fn drain_latest(&self) -> Option<Snapshot> {
        let mut latest = None;
        while let Ok(s) = self.rx.try_recv() {
            latest = Some(s);
        }
        latest
    }
}

/// Upload newly discovered executable icons into an egui texture cache.
pub fn upload_icons(
    ctx: &egui::Context,
    icons: &mut HashMap<String, Option<TextureHandle>>,
    new_icons: Vec<(String, Option<RgbaIcon>)>,
) {
    for (key, icon) in new_icons {
        let tex = icon.map(|ic| {
            let img = egui::ColorImage::from_rgba_unmultiplied([ic.width, ic.height], &ic.rgba);
            ctx.load_texture(format!("icon:{key}"), img, egui::TextureOptions::LINEAR)
        });
        icons.insert(key, tex);
    }
}

/// Attach a Linux desktop window snapshot to processes and return the mapped window list.
#[cfg(target_os = "linux")]
pub fn attach_desktop(procs: &mut [ProcInfo]) -> Vec<DesktopWindow> {
    let desk = crate::desktop_linux::snapshot();
    apply_desktop_snapshot(procs, &desk)
}

#[cfg(target_os = "linux")]
fn apply_desktop_snapshot(
    procs: &mut [ProcInfo],
    desk: &crate::desktop_linux::DesktopSnapshot,
) -> Vec<DesktopWindow> {
    for p in procs.iter_mut() {
        if let Some(w) = desk.by_pid.get(&p.pid) {
            p.has_window = w.mapped;
            p.window_title = (!w.title.is_empty()).then(|| w.title.clone());
            p.window_class = (!w.class.is_empty()).then(|| w.class.clone());
        } else {
            p.has_window = false;
            p.window_title = None;
            p.window_class = None;
        }
        p.focused = desk.focused == Some(p.pid);
    }
    desk.clients
        .iter()
        .map(|w| DesktopWindow {
            address: w.address.clone(),
            pid: w.pid,
            title: w.title.clone(),
            class: w.class.clone(),
            focused: w.focused,
        })
        .collect()
}

pub fn spawn(ctx: egui::Context, interval_ms: u64) -> SamplerHandle {
    let (tx, rx): (Sender<Snapshot>, Receiver<Snapshot>) = channel();
    let interval = Arc::new(AtomicU64::new(interval_ms));
    let paused = Arc::new(AtomicBool::new(false));
    let force = Arc::new(AtomicBool::new(true));
    let hwtemp_reader = HwTempReader::spawn();
    let h = SamplerHandle {
        rx,
        interval_ms: interval.clone(),
        paused: paused.clone(),
        force: force.clone(),
        hw_cmd: hwtemp_reader.as_ref().map(|r| r.sender()),
    };
    thread::Builder::new()
        .name("ramdog-sampler".into())
        .spawn(move || {
            let mut sampler = Sampler::new();
            let mut metrics = Metrics::new();

            let mut icons_sent: HashSet<String> = HashSet::new();
            let mut last_cpu_pct: Option<f32> = None;
            let mut last = Instant::now() - Duration::from_secs(3600);
            loop {
                let iv = Duration::from_millis(interval.load(Ordering::Relaxed).max(200));
                let due = last.elapsed() >= iv;
                let forced = force.swap(false, Ordering::Relaxed);
                if (due && !paused.load(Ordering::Relaxed)) || forced {
                    let t0 = Instant::now();
                    let mut procs = sampler.sample();
                    let (mem, kernel) = memory_snapshot();
                    let mut sys = metrics.sample();
                    let gpu_per_proc = metrics.gpu_per_process_available();
                    // Carry forward the last CPU meter value if a tick has no delta yet.
                    if let Some(cpu) = sys.cpu_pct {
                        last_cpu_pct = Some(cpu);
                    } else {
                        sys.cpu_pct = last_cpu_pct;
                    }
                    cap_children_to_gap(&mut procs, sys.cpu_pct);
                    for p in procs.iter_mut() {
                        p.gpu_load = sys.gpu_by_pid.get(&p.pid).copied();
                        p.gpu_pct = p.gpu_load.unwrap_or(0.0);
                        #[cfg(target_os = "linux")]
                        {
                            p.gpu_vram = sys.gpu_linux.memory_by_pid.get(&p.pid).copied();
                        }
                    }
                    #[cfg(target_os = "linux")]
                    let windows = attach_desktop(&mut procs);
                    #[cfg(not(target_os = "linux"))]
                    let windows = Vec::new();

                    let mut new_icons = Vec::new();
                    for p in &procs {
                        if p.exe_path.is_empty() {
                            continue;
                        }
                        let key = p.exe_path.to_lowercase();
                        if icons_sent.insert(key.clone()) {
                            new_icons.push((key, icon_for_exe(&p.exe_path)));
                        }
                    }
                    if icons_sent.len() > 4000 {
                        icons_sent.clear();
                    }
                    let mut hwtemp = hwtemp_reader.as_ref().map(|r| r.read()).unwrap_or_default();
                    #[cfg(target_os = "linux")]
                    for gpu in &sys.gpu_linux.cards {
                        if let Some(temp) = gpu.temp_c {
                            hwtemp.sensors.push(crate::hwtemp::SensorRow {
                                hw: format!("GPU · {}", gpu.name),
                                name: "Temperature".into(),
                                kind: "temp".into(),
                                value: temp as f32,
                            });
                        }
                        if let Some(load) = gpu.util_pct {
                            hwtemp.sensors.push(crate::hwtemp::SensorRow {
                                hw: format!("GPU · {}", gpu.name),
                                name: "Load".into(),
                                kind: "load".into(),
                                value: load,
                            });
                        }
                    }
                    #[cfg(target_os = "linux")]
                    crate::shared_metrics::publish(&mem, &sys, &hwtemp, iv.as_millis() as u64);
                    let snap = Snapshot {
                        procs,
                        windows,
                        mem,
                        kernel,
                        new_icons,
                        taken: t0,
                        sample_ms: t0.elapsed().as_secs_f32() * 1000.0,
                        sys,
                        gpu_per_proc,
                        hwtemp,
                    };
                    last = Instant::now();
                    if tx.send(snap).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
                thread::sleep(Duration::from_millis(50));
            }
        })
        .expect("spawn sampler thread");
    h
}

/// `cutime` credits a reaped child's entire lifetime CPU to its parent in the tick
/// it exits. Cap total children credit to the unexplained gap between the machine
/// meter and live processes, scaled proportionally across parents.
fn cap_children_to_gap(procs: &mut [ProcInfo], total_cpu: Option<f32>) {
    let Some(total) = total_cpu else {
        for p in procs.iter_mut() {
            p.cpu_children_pct = 0.0;
        }
        return;
    };
    let listed: f32 = procs.iter().map(|p| p.cpu_raw_pct).sum();
    let children: f32 = procs.iter().map(|p| p.cpu_children_pct).sum();
    let gap = (total - listed).max(0.0);
    if children <= gap || children <= 0.0 {
        return;
    }
    let scale = gap / children;
    for p in procs.iter_mut() {
        p.cpu_children_pct *= scale;
    }
}

#[cfg(test)]
mod tests {
    use super::cap_children_to_gap;
    use crate::procs::ProcInfo;

    fn proc(raw: f32, children: f32) -> ProcInfo {
        ProcInfo {
            cpu_raw_pct: raw,
            cpu_children_pct: children,
            ..Default::default()
        }
    }

    #[test]
    fn children_credit_never_exceeds_what_the_meter_left_unexplained() {
        let mut procs = vec![proc(6.0, 45.0), proc(4.0, 15.0)];
        cap_children_to_gap(&mut procs, Some(30.0));
        assert!((procs[0].cpu_children_pct - 15.0).abs() < 1e-4);
        assert!((procs[1].cpu_children_pct - 5.0).abs() < 1e-4);
    }

    #[test]
    fn children_credit_within_the_gap_is_kept_as_is() {
        let mut procs = vec![proc(6.0, 8.0), proc(4.0, 2.0)];
        cap_children_to_gap(&mut procs, Some(30.0));
        assert_eq!(procs[0].cpu_children_pct, 8.0);
        assert_eq!(procs[1].cpu_children_pct, 2.0);
    }

    #[test]
    fn without_a_meter_there_is_nothing_to_explain() {
        let mut procs = vec![proc(6.0, 8.0)];
        cap_children_to_gap(&mut procs, None);
        assert_eq!(procs[0].cpu_children_pct, 0.0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_snapshot_attaches_windows_and_focus_in_one_pass() {
        use std::collections::HashMap;
        let mut procs = vec![
            ProcInfo {
                pid: 10,
                ..Default::default()
            },
            ProcInfo {
                pid: 20,
                ..Default::default()
            },
        ];
        let desk = crate::desktop_linux::DesktopSnapshot {
            focused: Some(10),
            by_pid: HashMap::from([(
                10,
                crate::desktop_linux::WindowInfo {
                    title: "Editor".into(),
                    class: "code".into(),
                    mapped: true,
                },
            )]),
            clients: vec![crate::desktop_linux::ClientWindow {
                address: "0xabc".into(),
                pid: 10,
                title: "Editor".into(),
                class: "code".into(),
                focused: true,
            }],
        };
        let windows = super::apply_desktop_snapshot(&mut procs, &desk);
        assert!(procs[0].has_window);
        assert!(procs[0].focused);
        assert_eq!(procs[0].window_title.as_deref(), Some("Editor"));
        assert_eq!(procs[0].window_class.as_deref(), Some("code"));
        assert!(!procs[1].has_window);
        assert!(!procs[1].focused);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].address, "0xabc");
    }
}
