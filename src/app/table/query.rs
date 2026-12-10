//! Filtering, memory-metric projection, and unified sorting across processes and app groups.

use std::cmp::Ordering;
use std::collections::HashSet;

use crate::categories::Category;
use crate::config::MemMetric;
use crate::identity;
use crate::kit::MB;
use crate::procs::ProcInfo;

use super::SortKey;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(in crate::app) struct ResourceFilter {
    pub min_mb: u32,
    pub min_cpu: f32,
    pub min_gpu: f32,
    pub min_vram_mb: u32,
}

impl ResourceFilter {
    pub(super) fn is_active(&self) -> bool {
        self.min_mb > 0 || self.min_cpu > 0.0 || self.min_gpu > 0.0 || self.min_vram_mb > 0
    }

    pub(super) fn passes(&self, ram: u64, cpu: f32, gpu: Option<f32>, vram: Option<u64>) -> bool {
        if ram < self.min_mb as u64 * MB {
            return false;
        }
        if self.min_cpu > 0.0 && cpu < self.min_cpu {
            return false;
        }
        if self.min_gpu > 0.0 && gpu.unwrap_or(0.0) < self.min_gpu {
            return false;
        }
        if self.min_vram_mb > 0 && vram.unwrap_or(0) < self.min_vram_mb as u64 * MB {
            return false;
        }
        true
    }
}

pub(in crate::app) fn metric_of(m: MemMetric, p: &ProcInfo) -> u64 {
    match m {
        #[cfg(target_os = "linux")]
        MemMetric::Proportional => p.linux_memory.map(|m| m.1).unwrap_or(0),
        MemMetric::WorkingSet => p.working_set,
        MemMetric::Private => p.private_ws,
        MemMetric::Commit => p.commit,
    }
}

pub(in crate::app) fn metric_available(metric: MemMetric, p: &ProcInfo) -> bool {
    #[cfg(target_os = "linux")]
    if matches!(metric, MemMetric::Proportional) {
        return p.linux_memory.is_some();
    }
    let _ = (metric, p);
    true
}

fn contains_ci_lower(hay: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if hay.is_empty() {
        return false;
    }
    if hay.is_ascii() && needle_lower.is_ascii() {
        let h = hay.as_bytes();
        let n = needle_lower.as_bytes();
        if h.len() < n.len() {
            return false;
        }
        let first_lo = n[0];
        let first_hi = first_lo.to_ascii_uppercase();
        for i in 0..=h.len() - n.len() {
            let b = h[i];
            if (b == first_lo || b == first_hi) && h[i..i + n.len()].eq_ignore_ascii_case(n) {
                return true;
            }
        }
        false
    } else {
        hay.to_lowercase().contains(needle_lower)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn matches_process(
    p: &ProcInfo,
    cat: Category,
    metric: MemMetric,
    cat_enabled: &HashSet<Category>,
    resources: &ResourceFilter,
    grouped: bool,
    search_lower: &str,
    search_pid: Option<u32>,
) -> bool {
    if !cat_enabled.contains(&cat) {
        return false;
    }
    if !grouped && !resources.passes(metric_of(metric, p), p.cpu_pct, p.gpu_load, p.gpu_vram) {
        return false;
    }
    if !search_lower.is_empty() {
        let hit = p.name_lower.contains(search_lower)
            || search_pid == Some(p.pid)
            || contains_ci_lower(&p.exe_path, search_lower)
            || contains_ci_lower(&p.cmdline, search_lower)
            || p.window_title
                .as_deref()
                .is_some_and(|t| contains_ci_lower(t, search_lower))
            || contains_ci_lower(&p.launcher.short(), search_lower)
            || contains_ci_lower(&identity::of(p).label, search_lower);
        if !hit {
            return false;
        }
    }
    true
}

/// Unified sort key projection shared by single-process rows and `AppGroup` rows so all
/// 12 `SortKey` columns share identical comparison, NaN fallback, and direction handling.
pub(super) struct SortFields<'a> {
    pub name_lower: &'a str,
    pub name_tiebreak_pid: Option<u32>,
    pub ram: u64,
    pub cat: Category,
    pub pid_key: u32,
    pub cpu: f32,
    pub gpu: f32,
    pub vram: u64,
    pub state: (bool, bool, bool),
    pub disk: f64,
    pub create_time: i64,
    pub parent_name: &'a str,
    pub parent_uses_ram_tie: bool,
    pub steal_rank: u8,
    pub steal_cpu: f32,
}

pub(super) fn cmp_sort_fields(
    key: SortKey,
    desc: bool,
    a: &SortFields<'_>,
    b: &SortFields<'_>,
) -> Ordering {
    let ord = match key {
        SortKey::Name => a
            .name_lower
            .cmp(b.name_lower)
            .then(a.name_tiebreak_pid.cmp(&b.name_tiebreak_pid)),
        SortKey::Ram => a.ram.cmp(&b.ram),
        SortKey::Cat => a.cat.cmp(&b.cat).then(b.ram.cmp(&a.ram)),
        SortKey::Pid => a.pid_key.cmp(&b.pid_key),
        SortKey::Cpu => a.cpu.partial_cmp(&b.cpu).unwrap_or(Ordering::Equal),
        SortKey::Gpu => a.gpu.partial_cmp(&b.gpu).unwrap_or(Ordering::Equal),
        SortKey::Vram => a.vram.cmp(&b.vram),
        SortKey::State => a.state.cmp(&b.state),
        SortKey::Disk => a.disk.partial_cmp(&b.disk).unwrap_or(Ordering::Equal),
        SortKey::Age => b.create_time.cmp(&a.create_time),
        SortKey::Parent => {
            let o = a.parent_name.cmp(b.parent_name);
            if a.parent_uses_ram_tie {
                o.then(b.ram.cmp(&a.ram))
            } else {
                o
            }
        }
        SortKey::Steal => a.steal_rank.cmp(&b.steal_rank).then(
            a.steal_cpu
                .partial_cmp(&b.steal_cpu)
                .unwrap_or(Ordering::Equal),
        ),
    };
    if desc {
        ord.reverse()
    } else {
        ord
    }
}
