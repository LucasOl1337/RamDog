//! Deep process-table model: snapshot indexing, subtree sums, app grouping, hover-frozen
//! row caching, and memory/CPU/pressure accounting. No egui context, sampling, or OS actions.

mod accounting;
mod cache;
mod query;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use crate::categories::{classify, Category};
use crate::config::{Locale, MemMetric, ViewMode};
use crate::identity;
use crate::metrics::SysSample;
use crate::pressure::StealKind;
use crate::procs::{KernelMem, MemStatus, ProcInfo};

pub(super) use accounting::{CpuGap, CpuSplit, Largest, MemBreakdown, SysRow, UiDerived};
pub(super) use query::{metric_available, metric_of, ResourceFilter};

use cache::{RowCache, RowCacheAction};
use query::{cmp_sort_fields, matches_process, SortFields};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SortKey {
    Name,
    Ram,
    Cat,
    Pid,
    Cpu,
    Gpu,
    Vram,
    Disk,
    Age,
    Parent,
    State,
    /// Sobra / loop / CPU barata primeiro; depois % de CPU. É o que a faixa "Disputa" liga.
    Steal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Row {
    Proc {
        pid: u32,
        depth: u8,
        has_children: bool,
        expanded: bool,
        dim: bool,
    },
    CatHeader {
        cat: Category,
        count: usize,
        total: u64,
        collapsed: bool,
    },
    /// App header indexing into `ProcessTable::groups`. Totals are refreshed on every sample
    /// even while hover freezes row order.
    AppHeader { gi: usize },
    /// Synthetic non-process memory row so the RAM column adds up to physical "in use".
    System { kind: SysRow, bytes: u64 },
    /// Synthetic CPU gap row: unlisted short-lived/kernel CPU plus processes born while frozen.
    CpuGap,
}

/// Aggregated application group shown as one collapsible row in List and Category views.
#[derive(Clone, Debug)]
pub(super) struct AppGroup {
    pub key: String,
    pub icon_key: String,
    pub name: String,
    pub name_lower: String,
    pub cat: Category,
    pub pids: Vec<u32>,
    pub min_pid: u32,
    pub ram: u64,
    pub ram_complete: bool,
    pub cpu: f32,
    pub gpu: f32,
    pub gpu_known: bool,
    pub vram: u64,
    pub vram_known: bool,
    pub disk: f64,
    pub oldest: i64,
    pub has_window: bool,
    pub focused: bool,
    pub leftover: Option<String>,
    pub origin: String,
    pub steal: Option<StealKind>,
}

/// View parameters supplied per frame by `App`.
pub(super) struct TableView<'a> {
    pub view: ViewMode,
    pub sort: SortKey,
    pub sort_desc: bool,
    pub search: &'a str,
    pub cat_enabled: &'a HashSet<Category>,
    pub expanded: &'a HashSet<u32>,
    pub collapsed_cats: &'a HashSet<Category>,
    pub expanded_apps: &'a HashSet<String>,
    pub group_apps: bool,
    pub show_kernel_rows: bool,
    pub resources: ResourceFilter,
}

impl TableView<'_> {
    fn groups_apps_in_view(&self) -> bool {
        self.group_apps && matches!(self.view, ViewMode::List | ViewMode::Category)
    }

    fn key(&self, metric: MemMetric, locale: Locale) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.view as u8).hash(&mut h);
        (self.sort as u8).hash(&mut h);
        self.sort_desc.hash(&mut h);
        let trimmed = self.search.trim();
        if trimmed.is_ascii() {
            trimmed.len().hash(&mut h);
            for b in trimmed.bytes() {
                b.to_ascii_lowercase().hash(&mut h);
            }
        } else {
            trimmed.to_lowercase().hash(&mut h);
        }
        self.resources.min_mb.hash(&mut h);
        ((self.resources.min_cpu * 100.0) as u32).hash(&mut h);
        ((self.resources.min_gpu * 100.0) as u32).hash(&mut h);
        self.resources.min_vram_mb.hash(&mut h);
        let mut cat_bits = 0u8;
        for c in self.cat_enabled {
            cat_bits |= 1u8 << (*c as u8);
        }
        cat_bits.hash(&mut h);
        if !self.expanded.is_empty() {
            let mut ex: Vec<u32> = self.expanded.iter().copied().collect();
            ex.sort_unstable();
            ex.hash(&mut h);
        } else {
            0usize.hash(&mut h);
        }
        let mut cc_bits = 0u8;
        for c in self.collapsed_cats {
            cc_bits |= 1u8 << (*c as u8);
        }
        cc_bits.hash(&mut h);
        self.group_apps.hash(&mut h);
        self.show_kernel_rows.hash(&mut h);
        (metric as u8).hash(&mut h);
        (locale as u8).hash(&mut h);
        if !self.expanded_apps.is_empty() {
            let mut ca: Vec<&str> = self.expanded_apps.iter().map(String::as_str).collect();
            ca.sort_unstable();
            ca.hash(&mut h);
        } else {
            0usize.hash(&mut h);
        }
        h.finish()
    }
}

#[derive(Clone, Copy, Default)]
struct SubtreeTotals {
    mem: u64,
    count: usize,
    cpu: f32,
}

/// Complete, self-consistent process table and accounting state for one snapshot.
pub(super) struct ProcessTable {
    procs: Vec<ProcInfo>,
    by_pid: HashMap<u32, usize>,
    children: HashMap<u32, Vec<u32>>,
    cats: HashMap<u32, Category>,
    subtrees: HashMap<u32, SubtreeTotals>,
    mem: MemStatus,
    kernel: KernelMem,
    ncpu: usize,
    metric: MemMetric,
    locale: Locale,
    last_sys_cpu: Option<f32>,
    last_load1: Option<f32>,
    last_gpu_pct: Option<f32>,
    groups: Vec<AppGroup>,
    row_cache: RowCache,
    pids_at_rebuild: HashSet<u32>,
    born_frozen: Vec<u32>,
    derived: UiDerived,
    derived_dirty: bool,
}

impl ProcessTable {
    pub(super) fn new(ncpu: usize, metric: MemMetric, locale: Locale) -> Self {
        Self {
            procs: Vec::new(),
            by_pid: HashMap::new(),
            children: HashMap::new(),
            cats: HashMap::new(),
            subtrees: HashMap::new(),
            mem: MemStatus::default(),
            kernel: KernelMem::default(),
            ncpu: ncpu.max(1),
            metric,
            locale,
            last_sys_cpu: None,
            last_load1: None,
            last_gpu_pct: None,
            groups: Vec::new(),
            row_cache: RowCache::default(),
            pids_at_rebuild: HashSet::new(),
            born_frozen: Vec::new(),
            derived: UiDerived::default(),
            derived_dirty: true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn ingest(
        &mut self,
        procs: Vec<ProcInfo>,
        mem: MemStatus,
        kernel: KernelMem,
        sys: &SysSample,
        overrides: &BTreeMap<String, Category>,
        metric: MemMetric,
        locale: Locale,
    ) {
        self.procs = procs;
        self.mem = mem;
        self.kernel = kernel;
        self.metric = metric;
        self.locale = locale;
        self.last_sys_cpu = sys.cpu_pct;
        self.last_load1 = sys.load1;
        self.last_gpu_pct = sys.gpu.as_ref().and_then(|g| g.util_pct);
        self.rebuild_indexes(overrides);
        self.row_cache.snapshot_changed();
        self.derived_dirty = true;
    }

    pub(super) fn reclassify(&mut self, overrides: &BTreeMap<String, Category>) {
        let map: HashMap<String, Category> =
            overrides.iter().map(|(k, v)| (k.clone(), *v)).collect();
        self.cats = classify(&self.procs, &map);
        self.derived_dirty = true;
        self.row_cache.invalidate();
    }

    pub(super) fn set_metric(&mut self, metric: MemMetric) {
        if self.metric == metric {
            return;
        }
        self.metric = metric;
        self.rebuild_subtrees();
        self.derived_dirty = true;
        self.row_cache.invalidate();
    }

    pub(super) fn set_locale(&mut self, locale: Locale) {
        if self.locale == locale {
            return;
        }
        self.locale = locale;
        self.derived_dirty = true;
        self.row_cache.invalidate();
    }

    #[cfg(target_os = "linux")]
    pub(super) fn set_gpu_pct(&mut self, gpu_pct: Option<f32>) {
        self.last_gpu_pct = gpu_pct;
        self.derived_dirty = true;
    }

    pub(super) fn invalidate(&mut self) {
        self.row_cache.invalidate();
    }

    pub(super) fn thaw(&mut self) {
        self.row_cache.thaw();
    }

    pub(super) fn clear_cache(&mut self) {
        self.row_cache.clear();
    }

    pub(super) fn ensure_derived(&mut self, now_ft: i64) {
        if !self.derived_dirty {
            return;
        }
        let breakdown = accounting::calculate_breakdown(&self.procs, &self.mem, &self.kernel);
        let pressure = accounting::calculate_pressure_snap(
            &self.procs,
            &self.cats,
            &self.mem,
            &self.kernel,
            self.last_load1,
            self.last_gpu_pct,
            self.ncpu,
            breakdown.ram_files,
        );
        let thieves = accounting::calculate_thieves(
            &self.procs,
            self.metric,
            self.ncpu,
            now_ft,
            pressure.game_open,
        );
        let cpu_split = accounting::calculate_cpu_split(&self.procs, self.last_sys_cpu);
        let (cat_totals, private_cat_totals, metric_total) =
            accounting::calculate_cat_totals_pair(&self.procs, &self.cats, self.metric);
        let linux_memory_summary =
            accounting::calculate_linux_memory_summary(&self.procs, self.locale);
        self.derived = UiDerived {
            breakdown,
            pressure,
            thieves,
            cpu_split,
            cat_totals,
            private_cat_totals,
            linux_memory_summary,
            metric_total,
        };
        self.derived_dirty = false;
    }

    pub(super) fn derived(&self) -> &UiDerived {
        &self.derived
    }

    pub(super) fn procs(&self) -> &[ProcInfo] {
        &self.procs
    }

    pub(super) fn proc(&self, pid: u32) -> Option<&ProcInfo> {
        self.by_pid.get(&pid).map(|&i| &self.procs[i])
    }

    pub(super) fn mem(&self) -> &MemStatus {
        &self.mem
    }

    pub(super) fn ncpu(&self) -> usize {
        self.ncpu
    }

    pub(super) fn mem_of(&self, p: &ProcInfo) -> u64 {
        metric_of(self.metric, p)
    }

    pub(super) fn cat(&self, pid: u32) -> Category {
        self.cats.get(&pid).copied().unwrap_or(Category::Other)
    }

    pub(super) fn group(&self, gi: usize) -> Option<&AppGroup> {
        self.groups.get(gi)
    }

    pub(super) fn groups(&self) -> &[AppGroup] {
        &self.groups
    }

    pub(super) fn parent_pids(&self) -> impl Iterator<Item = u32> + '_ {
        self.children.keys().copied()
    }

    pub(super) fn subtree_mem(&self, pid: u32) -> u64 {
        self.subtrees
            .get(&pid)
            .map(|s| s.mem)
            .unwrap_or_else(|| self.proc(pid).map(|p| self.mem_of(p)).unwrap_or(0))
    }

    pub(super) fn subtree_count(&self, pid: u32) -> usize {
        self.subtrees.get(&pid).map(|s| s.count).unwrap_or(1)
    }

    pub(super) fn subtree_cpu(&self, pid: u32) -> f32 {
        self.subtrees
            .get(&pid)
            .map(|s| s.cpu)
            .unwrap_or_else(|| self.proc(pid).map(|p| p.cpu_pct).unwrap_or(0.0))
    }

    pub(super) fn subtree_memory_available(&self, pid: u32) -> bool {
        let mut pending = vec![pid];
        let mut seen = HashSet::new();
        while let Some(pid) = pending.pop() {
            if !seen.insert(pid) {
                continue;
            }
            if self
                .proc(pid)
                .is_some_and(|p| !metric_available(self.metric, p))
            {
                return false;
            }
            if let Some(children) = self.children.get(&pid) {
                pending.extend(children);
            }
        }
        true
    }

    pub(super) fn descendants(&self, pid: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut stack = vec![pid];
        let mut guard = 0;
        while let Some(x) = stack.pop() {
            guard += 1;
            if guard > 100_000 {
                break;
            }
            if let Some(kids) = self.children.get(&x) {
                for &k in kids {
                    out.push(k);
                    stack.push(k);
                }
            }
        }
        out
    }

    pub(super) fn ancestry(&self, pid: u32) -> Vec<u32> {
        let mut chain = Vec::new();
        let mut cur = self.proc(pid).map(|p| p.ppid).unwrap_or(0);
        let mut guard = 0;
        while cur != 0 && guard < 64 {
            guard += 1;
            chain.push(cur);
            cur = self.proc(cur).map(|p| p.ppid).unwrap_or(0);
        }
        chain.reverse();
        chain
    }

    pub(super) fn steal_of(&self, p: &ProcInfo, now_ft: i64) -> Option<StealKind> {
        accounting::steal_of(p, self.metric, self.ncpu, now_ft)
    }

    pub(super) fn largest_now(&self, n: usize, group_apps: bool) -> Vec<Largest> {
        accounting::calculate_largest_now(&self.procs, &self.cats, self.metric, group_apps, n)
    }

    pub(super) fn cpu_gap(&self) -> Option<CpuGap> {
        let split = self.derived.cpu_split?;
        let parents = accounting::by_name(
            self.procs
                .iter()
                .filter(|p| p.cpu_children_pct >= 0.05)
                .map(|p| (p.name.as_str(), p.cpu_children_pct)),
        );
        let born = accounting::by_name(
            self.born_frozen
                .iter()
                .filter_map(|pid| self.proc(*pid))
                .map(|p| (p.name.as_str(), p.cpu_pct)),
        );
        Some(CpuGap {
            split,
            parents,
            born,
        })
    }

    pub(super) fn sys_row_tip(&self, kind: SysRow, locale: Locale) -> String {
        accounting::sys_row_tip(kind, &self.procs, &self.kernel, locale)
    }

    pub(super) fn shown_count(&self) -> usize {
        self.row_cache.shown_count()
    }

    pub(super) fn order_frozen(&self) -> bool {
        self.row_cache.order_frozen()
    }

    pub(super) fn rows_for_frame(
        &mut self,
        hovering: bool,
        view: &TableView<'_>,
        now_ft: i64,
    ) -> &[Row] {
        self.ensure_derived(now_ft);
        let key = view.key(self.metric, self.locale);
        match self.row_cache.action(key, hovering) {
            RowCacheAction::Reuse => self.row_cache.rows(),
            RowCacheAction::ReconcileSnapshot => {
                let search = view.search.trim().to_lowercase();
                let mut keep: HashSet<u32> =
                    self.matching_pids(view, &search).into_iter().collect();
                let shown_count = keep.len();
                if view.view == ViewMode::Tree {
                    let hits: Vec<u32> = keep.iter().copied().collect();
                    for h in hits {
                        for a in self.ancestry(h) {
                            keep.insert(a);
                        }
                    }
                }
                self.born_frozen = born_since_rebuild(&keep, &self.pids_at_rebuild);
                self.reconcile_groups(&mut keep, &view.resources, now_ft);
                let groups = &self.groups;
                self.row_cache.reconcile(&keep, shown_count, |gi| {
                    groups.get(gi).map(|g| g.pids.as_slice())
                });
                self.row_cache.rows()
            }
            RowCacheAction::Rebuild => {
                let (rows, shown_count) = self.build_rows(view, now_ft);
                self.pids_at_rebuild = self.procs.iter().map(|p| p.pid).collect();
                self.born_frozen.clear();
                self.row_cache.rebuilt(key, rows, shown_count);
                self.row_cache.rows()
            }
        }
    }

    // ---------- internals ----------

    fn rebuild_indexes(&mut self, overrides: &BTreeMap<String, Category>) {
        self.by_pid.clear();
        self.by_pid.reserve(self.procs.len());
        for (i, p) in self.procs.iter().enumerate() {
            self.by_pid.insert(p.pid, i);
        }
        self.children.clear();
        for p in &self.procs {
            if p.ppid != 0 {
                self.children.entry(p.ppid).or_default().push(p.pid);
            }
        }
        let map: HashMap<String, Category> =
            overrides.iter().map(|(k, v)| (k.clone(), *v)).collect();
        self.cats = classify(&self.procs, &map);
        self.rebuild_subtrees();
    }

    fn rebuild_subtrees(&mut self) {
        self.subtrees.clear();
        self.subtrees.reserve(self.procs.len());
        let procs = &self.procs;
        let by_pid = &self.by_pid;
        let children = &self.children;
        let metric = self.metric;
        for p in procs {
            compute_subtree(p.pid, procs, by_pid, children, metric, &mut self.subtrees, 0);
        }
    }

    fn matching_pids(&self, view: &TableView<'_>, search_lower: &str) -> Vec<u32> {
        let grouped = view.groups_apps_in_view();
        let search_pid = if search_lower.is_empty() {
            None
        } else {
            search_lower.parse::<u32>().ok()
        };
        self.procs
            .iter()
            .filter(|p| {
                matches_process(
                    p,
                    self.cat(p.pid),
                    self.metric,
                    view.cat_enabled,
                    &view.resources,
                    grouped,
                    search_lower,
                    search_pid,
                )
            })
            .map(|p| p.pid)
            .collect()
    }

    fn steal_rank(&self, p: &ProcInfo, now_ft: i64) -> u8 {
        self.steal_of(p, now_ft).map(StealKind::rank).unwrap_or(0)
    }

    fn sort_pids(&self, pids: &mut [u32], tree: bool, sort: SortKey, desc: bool, now_ft: i64) {
        if pids.len() < 2 {
            return;
        }
        let order_dir = |ord: std::cmp::Ordering| if desc { ord.reverse() } else { ord };
        // Small slices (e.g., per-node children in Tree view): sort in-place without heap allocation.
        if pids.len() <= 8 {
            match sort {
                SortKey::Ram => {
                    pids.sort_unstable_by(|&a, &b| {
                        let ra = if tree {
                            self.subtrees.get(&a).map(|s| s.mem).unwrap_or(0)
                        } else {
                            self.proc(a).map(|p| self.mem_of(p)).unwrap_or(0)
                        };
                        let rb = if tree {
                            self.subtrees.get(&b).map(|s| s.mem).unwrap_or(0)
                        } else {
                            self.proc(b).map(|p| self.mem_of(p)).unwrap_or(0)
                        };
                        order_dir(ra.cmp(&rb)).then(a.cmp(&b))
                    });
                    return;
                }
                SortKey::Cpu => {
                    pids.sort_by(|&a, &b| {
                        let ca = if tree {
                            self.subtrees
                                .get(&a)
                                .map(|s| s.cpu)
                                .unwrap_or_else(|| self.proc(a).map(|p| p.cpu_pct).unwrap_or(0.0))
                        } else {
                            self.proc(a)
                                .map(|p| p.cpu_pct + p.cpu_children_pct)
                                .unwrap_or(0.0)
                        };
                        let cb = if tree {
                            self.subtrees
                                .get(&b)
                                .map(|s| s.cpu)
                                .unwrap_or_else(|| self.proc(b).map(|p| p.cpu_pct).unwrap_or(0.0))
                        } else {
                            self.proc(b)
                                .map(|p| p.cpu_pct + p.cpu_children_pct)
                                .unwrap_or(0.0)
                        };
                        order_dir(ca.total_cmp(&cb)).then(a.cmp(&b))
                    });
                    return;
                }
                SortKey::Pid => {
                    pids.sort_unstable_by(|a, b| order_dir(a.cmp(b)).then(a.cmp(b)));
                    return;
                }
                _ => {}
            }
        }
        match sort {
            SortKey::Ram => {
                let mut keyed: Vec<(u64, u32)> = pids
                    .iter()
                    .map(|&pid| {
                        let ram = if tree {
                            self.subtrees.get(&pid).map(|s| s.mem).unwrap_or(0)
                        } else {
                            self.proc(pid).map(|p| self.mem_of(p)).unwrap_or(0)
                        };
                        (ram, pid)
                    })
                    .collect();
                keyed.sort_unstable_by(|a, b| order_dir(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
                for (dst, (_, pid)) in pids.iter_mut().zip(keyed) {
                    *dst = pid;
                }
            }
            SortKey::Cpu => {
                let mut keyed: Vec<(f32, u32)> = pids
                    .iter()
                    .map(|&pid| {
                        let cpu = if tree {
                            self.subtrees
                                .get(&pid)
                                .map(|s| s.cpu)
                                .unwrap_or_else(|| self.proc(pid).map(|p| p.cpu_pct).unwrap_or(0.0))
                        } else {
                            self.proc(pid)
                                .map(|p| p.cpu_pct + p.cpu_children_pct)
                                .unwrap_or(0.0)
                        };
                        (cpu, pid)
                    })
                    .collect();
                keyed.sort_by(|a, b| order_dir(a.0.total_cmp(&b.0)).then(a.1.cmp(&b.1)));
                for (dst, (_, pid)) in pids.iter_mut().zip(keyed) {
                    *dst = pid;
                }
            }
            SortKey::Pid => {
                pids.sort_unstable_by(|a, b| order_dir(a.cmp(b)).then(a.cmp(b)));
            }
            SortKey::Name => {
                let mut keyed: Vec<(&str, u32)> = pids
                    .iter()
                    .map(|&pid| {
                        let name = self
                            .proc(pid)
                            .map(|p| p.name_lower.as_str())
                            .unwrap_or("");
                        (name, pid)
                    })
                    .collect();
                keyed.sort_unstable_by(|a, b| {
                    order_dir(a.0.cmp(b.0).then(a.1.cmp(&b.1))).then(a.1.cmp(&b.1))
                });
                for (dst, (_, pid)) in pids.iter_mut().zip(keyed) {
                    *dst = pid;
                }
            }
            SortKey::Vram => {
                let mut keyed: Vec<(u64, u32)> = pids
                    .iter()
                    .map(|&pid| {
                        let v = self.proc(pid).and_then(|p| p.gpu_vram).unwrap_or(0);
                        (v, pid)
                    })
                    .collect();
                keyed.sort_unstable_by(|a, b| order_dir(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
                for (dst, (_, pid)) in pids.iter_mut().zip(keyed) {
                    *dst = pid;
                }
            }
            SortKey::Gpu => {
                let mut keyed: Vec<(f32, u32)> = pids
                    .iter()
                    .map(|&pid| {
                        let g = self.proc(pid).and_then(|p| p.gpu_load).unwrap_or(-1.0);
                        (g, pid)
                    })
                    .collect();
                keyed.sort_by(|a, b| order_dir(a.0.total_cmp(&b.0)).then(a.1.cmp(&b.1)));
                for (dst, (_, pid)) in pids.iter_mut().zip(keyed) {
                    *dst = pid;
                }
            }
            SortKey::Disk => {
                let mut keyed: Vec<(f64, u32)> = pids
                    .iter()
                    .map(|&pid| {
                        let d = self.proc(pid).map(|p| p.disk_bps).unwrap_or(0.0);
                        (d, pid)
                    })
                    .collect();
                keyed.sort_by(|a, b| order_dir(a.0.total_cmp(&b.0)).then(a.1.cmp(&b.1)));
                for (dst, (_, pid)) in pids.iter_mut().zip(keyed) {
                    *dst = pid;
                }
            }
            SortKey::Age => {
                let mut keyed: Vec<(i64, u32)> = pids
                    .iter()
                    .map(|&pid| {
                        let ct = self.proc(pid).map(|p| p.create_time).unwrap_or(0);
                        (ct, pid)
                    })
                    .collect();
                keyed.sort_unstable_by(|a, b| order_dir(b.0.cmp(&a.0)).then(a.1.cmp(&b.1)));
                for (dst, (_, pid)) in pids.iter_mut().zip(keyed) {
                    *dst = pid;
                }
            }
            SortKey::State => {
                let mut keyed: Vec<((bool, bool, bool), u32)> = pids
                    .iter()
                    .map(|&pid| {
                        let st = self
                            .proc(pid)
                            .map(|p| (p.focused, p.has_window, p.kernel_state == Some('Z')))
                            .unwrap_or((false, false, false));
                        (st, pid)
                    })
                    .collect();
                keyed.sort_unstable_by(|a, b| order_dir(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
                for (dst, (_, pid)) in pids.iter_mut().zip(keyed) {
                    *dst = pid;
                }
            }
            SortKey::Cat => {
                let mut keyed: Vec<(Category, u64, u32)> = pids
                    .iter()
                    .map(|&pid| {
                        let ram = if tree {
                            self.subtrees.get(&pid).map(|s| s.mem).unwrap_or(0)
                        } else {
                            self.proc(pid).map(|p| self.mem_of(p)).unwrap_or(0)
                        };
                        (self.cat(pid), ram, pid)
                    })
                    .collect();
                keyed.sort_unstable_by(|a, b| {
                    order_dir(a.0.cmp(&b.0).then(b.1.cmp(&a.1))).then(a.2.cmp(&b.2))
                });
                for (dst, (_, _, pid)) in pids.iter_mut().zip(keyed) {
                    *dst = pid;
                }
            }
            SortKey::Parent => {
                let mut keyed: Vec<(&str, u64, u32)> = pids
                    .iter()
                    .map(|&pid| {
                        let p = self.proc(pid);
                        let parent_name = p
                            .and_then(|x| self.proc(x.ppid))
                            .map(|parent| parent.name_lower.as_str())
                            .unwrap_or("");
                        let ram = if tree {
                            self.subtrees.get(&pid).map(|s| s.mem).unwrap_or(0)
                        } else {
                            p.map(|x| self.mem_of(x)).unwrap_or(0)
                        };
                        (parent_name, ram, pid)
                    })
                    .collect();
                keyed.sort_unstable_by(|a, b| {
                    order_dir(a.0.cmp(b.0).then(b.1.cmp(&a.1))).then(a.2.cmp(&b.2))
                });
                for (dst, (_, _, pid)) in pids.iter_mut().zip(keyed) {
                    *dst = pid;
                }
            }
            SortKey::Steal => {
                let mut keyed: Vec<(u8, f32, u32)> = pids
                    .iter()
                    .map(|&pid| {
                        let (rank, cpu) = self
                            .proc(pid)
                            .map(|p| (self.steal_rank(p, now_ft), p.cpu_pct))
                            .unwrap_or((0, 0.0));
                        (rank, cpu, pid)
                    })
                    .collect();
                keyed.sort_by(|a, b| {
                    order_dir(a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))).then(a.2.cmp(&b.2))
                });
                for (dst, (_, _, pid)) in pids.iter_mut().zip(keyed) {
                    *dst = pid;
                }
            }
        }
    }

    fn group_sort_fields<'a>(&self, g: &'a AppGroup) -> SortFields<'a> {
        SortFields {
            name_lower: &g.name_lower,
            name_tiebreak_pid: None,
            ram: g.ram,
            cat: g.cat,
            pid_key: g.min_pid,
            cpu: g.cpu,
            gpu: if g.gpu_known { g.gpu } else { -1.0 },
            vram: g.vram,
            state: (g.focused, g.has_window, false),
            disk: g.disk,
            create_time: g.oldest,
            parent_name: &g.name_lower,
            parent_uses_ram_tie: false,
            steal_rank: g.steal.map(StealKind::rank).unwrap_or(0),
            steal_cpu: g.cpu,
        }
    }

    fn system_rows(&self, view: &TableView<'_>, search_lower: &str) -> Vec<Row> {
        if !view.show_kernel_rows
            || !search_lower.is_empty()
            || view.cat_enabled.len() != Category::ALL.len()
        {
            return Vec::new();
        }
        let b = self.derived.breakdown;
        if !b.kernel_ok {
            return Vec::new();
        }
        let mut out = b.parts();
        out.push((SysRow::SharedAndCache, b.shared_and_cache));
        out.retain(|(_, bytes)| *bytes > 0);
        out.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
        out.into_iter()
            .map(|(kind, bytes)| Row::System { kind, bytes })
            .collect()
    }

    fn build_rows(&mut self, view: &TableView<'_>, now_ft: i64) -> (Vec<Row>, usize) {
        let search = view.search.trim().to_lowercase();
        let hits = self.matching_pids(view, &search);
        let shown_count = hits.len();
        let sys_rows = self.system_rows(view, &search);
        let rows = match view.view {
            ViewMode::List
            | ViewMode::Drains
            | ViewMode::Thermal
            | ViewMode::Boot
            | ViewMode::Screens
            | ViewMode::Clean
            | ViewMode::Sweep
            | ViewMode::Heat => {
                let sys_rows = if view.view == ViewMode::List {
                    sys_rows
                } else {
                    Vec::new()
                };
                if view.view == ViewMode::List && view.group_apps {
                    self.groups.clear();
                    let rows = self.push_app_rows(hits, view, &search, now_ft);
                    let rows = self.place_cpu_gap(rows, view, &search);
                    self.place_sys_rows(rows, sys_rows, view.sort, view.sort_desc, false)
                } else {
                    self.groups.clear();
                    let mut pids = hits;
                    self.sort_pids(&mut pids, false, view.sort, view.sort_desc, now_ft);
                    let rows = pids
                        .into_iter()
                        .map(|pid| Row::Proc {
                            pid,
                            depth: 0,
                            has_children: false,
                            expanded: false,
                            dim: false,
                        })
                        .collect();
                    let rows = self.place_cpu_gap(rows, view, &search);
                    self.place_sys_rows(rows, sys_rows, view.sort, view.sort_desc, false)
                }
            }
            ViewMode::Category => {
                let mut groups: HashMap<Category, Vec<u32>> = HashMap::new();
                for pid in hits {
                    groups.entry(self.cat(pid)).or_default().push(pid);
                }
                let mut cats: Vec<(Category, u64, Vec<u32>)> = groups
                    .into_iter()
                    .map(|(c, pids)| {
                        let total = pids
                            .iter()
                            .map(|p| self.proc(*p).map(|x| self.mem_of(x)).unwrap_or(0))
                            .sum();
                        (c, total, pids)
                    })
                    .collect();
                cats.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                self.groups.clear();
                let mut rows = Vec::new();
                for (cat, total, mut pids) in cats {
                    let collapsed = view.collapsed_cats.contains(&cat);
                    rows.push(Row::CatHeader {
                        cat,
                        count: pids.len(),
                        total,
                        collapsed,
                    });
                    if !collapsed && view.group_apps {
                        rows.extend(self.push_app_rows(pids, view, &search, now_ft));
                    } else if !collapsed {
                        self.sort_pids(&mut pids, false, view.sort, view.sort_desc, now_ft);
                        for pid in pids {
                            rows.push(Row::Proc {
                                pid,
                                depth: 1,
                                has_children: false,
                                expanded: false,
                                dim: false,
                            });
                        }
                    }
                }
                rows
            }
            ViewMode::Tree => {
                let filtering = !search.is_empty()
                    || view.cat_enabled.len() != Category::ALL.len()
                    || view.resources.is_active();
                let mut rows = Vec::with_capacity(hits.len());
                if !filtering {
                    let mut roots: Vec<u32> = self
                        .procs
                        .iter()
                        .filter(|p| p.ppid == 0 || !self.by_pid.contains_key(&p.ppid))
                        .map(|p| p.pid)
                        .collect();
                    self.sort_pids(&mut roots, true, view.sort, view.sort_desc, now_ft);
                    let mut stack: Vec<(u32, u8)> =
                        roots.into_iter().rev().map(|p| (p, 0u8)).collect();
                    let mut kids_buf: Vec<u32> = Vec::new();
                    while let Some((pid, depth)) = stack.pop() {
                        let has_children = self
                            .children
                            .get(&pid)
                            .is_some_and(|k| !k.is_empty());
                        let expanded = has_children && view.expanded.contains(&pid);
                        rows.push(Row::Proc {
                            pid,
                            depth,
                            has_children,
                            expanded,
                            dim: false,
                        });
                        if expanded && depth < 60 {
                            if let Some(k) = self.children.get(&pid) {
                                kids_buf.clear();
                                kids_buf.extend_from_slice(k);
                                self.sort_pids(
                                    &mut kids_buf,
                                    true,
                                    view.sort,
                                    view.sort_desc,
                                    now_ft,
                                );
                                for &child in kids_buf.iter().rev() {
                                    stack.push((child, depth + 1));
                                }
                            }
                        }
                    }
                } else {
                    let hitset: HashSet<u32> = hits.iter().copied().collect();
                    let mut visible: HashSet<u32> = hitset.clone();
                    let mut auto_expand: HashSet<u32> = HashSet::new();
                    for &h in &hits {
                        let mut cur = self.proc(h).map(|p| p.ppid).unwrap_or(0);
                        let mut guard = 0;
                        while cur != 0 && guard < 64 {
                            guard += 1;
                            let newly_added = visible.insert(cur);
                            auto_expand.insert(cur);
                            if !newly_added {
                                break;
                            }
                            cur = self.proc(cur).map(|p| p.ppid).unwrap_or(0);
                        }
                    }
                    let mut roots: Vec<u32> = visible
                        .iter()
                        .copied()
                        .filter(|pid| {
                            let pp = self.proc(*pid).map(|p| p.ppid).unwrap_or(0);
                            pp == 0 || !visible.contains(&pp)
                        })
                        .collect();
                    self.sort_pids(&mut roots, true, view.sort, view.sort_desc, now_ft);
                    let mut stack: Vec<(u32, u8)> =
                        roots.into_iter().rev().map(|p| (p, 0u8)).collect();
                    let mut kids_buf: Vec<u32> = Vec::new();
                    while let Some((pid, depth)) = stack.pop() {
                        kids_buf.clear();
                        if let Some(k) = self.children.get(&pid) {
                            kids_buf.extend(k.iter().copied().filter(|c| visible.contains(c)));
                        }
                        let has_children = !kids_buf.is_empty();
                        let expanded = has_children
                            && (view.expanded.contains(&pid) || auto_expand.contains(&pid));
                        rows.push(Row::Proc {
                            pid,
                            depth,
                            has_children,
                            expanded,
                            dim: !hitset.contains(&pid),
                        });
                        if expanded && depth < 60 {
                            self.sort_pids(
                                &mut kids_buf,
                                true,
                                view.sort,
                                view.sort_desc,
                                now_ft,
                            );
                            for &k in kids_buf.iter().rev() {
                                stack.push((k, depth + 1));
                            }
                        }
                    }
                }
                self.place_sys_rows(rows, sys_rows, view.sort, view.sort_desc, true)
            }
        };
        (rows, shown_count)
    }

    fn place_sys_rows(
        &self,
        mut rows: Vec<Row>,
        mut sys: Vec<Row>,
        sort: SortKey,
        desc: bool,
        tree: bool,
    ) -> Vec<Row> {
        if sys.is_empty() {
            return rows;
        }
        if sort != SortKey::Ram {
            rows.extend(sys);
            return rows;
        }
        let bytes = |r: &Row| match *r {
            Row::System { bytes, .. } => bytes,
            _ => 0,
        };
        let ram_of = |r: &Row| match *r {
            Row::Proc { pid, depth: 0, .. } => Some(
                tree.then(|| self.subtrees.get(&pid).map(|s| s.mem))
                    .flatten()
                    .unwrap_or_else(|| self.proc(pid).map(|p| self.mem_of(p)).unwrap_or(0)),
            ),
            Row::AppHeader { gi } => self.groups.get(gi).map(|g| g.ram),
            _ => None,
        };
        sys.sort_by_key(|r| bytes(r));
        if desc {
            sys.reverse();
        }
        let mut sys = sys.into_iter().peekable();
        let mut out = Vec::with_capacity(rows.len() + sys.len());
        for row in rows {
            if let Some(v) = ram_of(&row) {
                while let Some(s) = sys.next_if(|s| if desc { bytes(s) > v } else { bytes(s) < v })
                {
                    out.push(s);
                }
            }
            out.push(row);
        }
        out.extend(sys);
        out
    }

    fn place_cpu_gap(
        &self,
        mut rows: Vec<Row>,
        view: &TableView<'_>,
        search_lower: &str,
    ) -> Vec<Row> {
        if view.view != ViewMode::List || view.sort != SortKey::Cpu || !search_lower.is_empty() {
            return rows;
        }
        let Some(gap) = self.cpu_gap() else {
            return rows;
        };
        insert_by_value(
            &mut rows,
            Row::CpuGap,
            gap.total(),
            view.sort_desc,
            |r| match *r {
                Row::Proc { pid, depth: 0, .. } => self.proc(pid).map(|p| p.cpu_pct),
                Row::AppHeader { gi } => self.groups.get(gi).map(|g| g.cpu),
                _ => None,
            },
        );
        rows
    }

    fn push_app_rows(
        &mut self,
        hits: Vec<u32>,
        view: &TableView<'_>,
        search_lower: &str,
        now_ft: i64,
    ) -> Vec<Row> {
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::with_capacity(64);
        let mut resolved: Vec<(u32, identity::Identity)> = Vec::with_capacity(hits.len());
        for pid in hits {
            let Some(p) = self.proc(pid) else { continue };
            let id = identity::of(p);
            let idx = resolved.len();
            if let Some(bucket) = by_key.get_mut(&id.key) {
                bucket.push(idx);
            } else {
                by_key.insert(id.key.clone(), vec![idx]);
            }
            resolved.push((pid, id));
        }
        let mut groups: Vec<AppGroup> = Vec::with_capacity(by_key.len());
        for (key, mut member_indices) in by_key {
            let mut pids: Vec<u32> = member_indices.iter().map(|&idx| resolved[idx].0).collect();
            self.sort_pids(&mut pids, false, view.sort, view.sort_desc, now_ft);
            let Some(p) = pids.first().and_then(|pid| self.proc(*pid)) else {
                continue;
            };
            let icon_key = if p.exe_path.is_ascii() {
                p.exe_path.to_ascii_lowercase()
            } else {
                p.exe_path.to_lowercase()
            };
            let mut g = AppGroup {
                key,
                icon_key,
                name: String::new(),
                name_lower: String::new(),
                cat: self.cat(pids[0]),
                pids,
                min_pid: 0,
                ram: 0,
                ram_complete: true,
                cpu: 0.0,
                gpu: 0.0,
                gpu_known: false,
                vram: 0,
                vram_known: false,
                disk: 0.0,
                oldest: 0,
                has_window: false,
                focused: false,
                leftover: None,
                origin: String::new(),
                steal: None,
            };
            self.fill_group_with_identities(&mut g, now_ft, &mut member_indices, &resolved);
            if !view.resources.passes(
                g.ram,
                g.cpu,
                g.gpu_known.then_some(g.gpu),
                g.vram_known.then_some(g.vram),
            ) {
                continue;
            }
            groups.push(g);
        }

        groups.sort_by(|ga, gb| {
            let fa = self.group_sort_fields(ga);
            let fb = self.group_sort_fields(gb);
            cmp_sort_fields(view.sort, view.sort_desc, &fa, &fb).then(ga.key.cmp(&gb.key))
        });

        let base = self.groups.len();
        let added = groups.len();
        self.groups.extend(groups);
        let searching = !search_lower.is_empty();
        let mut rows: Vec<Row> = Vec::with_capacity(added + 8);
        for (offset, g) in self.groups[base..base + added].iter().enumerate() {
            let gi = base + offset;
            if g.pids.len() < 2 {
                rows.push(Row::Proc {
                    pid: g.pids[0],
                    depth: 0,
                    has_children: false,
                    expanded: false,
                    dim: false,
                });
                continue;
            }
            rows.push(Row::AppHeader { gi });
            if searching || view.expanded_apps.contains(&g.key) {
                for &pid in &g.pids {
                    rows.push(Row::Proc {
                        pid,
                        depth: 1,
                        has_children: false,
                        expanded: false,
                        dim: false,
                    });
                }
            }
        }
        rows
    }

    fn fill_group_with_identities(
        &self,
        g: &mut AppGroup,
        now_ft: i64,
        member_indices: &mut [usize],
        resolved: &[(u32, identity::Identity)],
    ) {
        let mut origin: Option<&str> = None;
        let mut best_label: Option<&str> = None;
        let mut best_richness = 0u8;
        let use_bsearch = member_indices.len() > 16;
        if use_bsearch {
            member_indices.sort_unstable_by_key(|&idx| resolved[idx].0);
        }
        // Iterate in `g.pids` order (already sorted by `sort_pids`) so richness ties
        // always pick the same primary process as `fill_group_metrics` / `reconcile_groups`.
        for &pid in &g.pids {
            let idx = if member_indices.len() == 1 {
                Some(member_indices[0])
            } else if use_bsearch {
                member_indices
                    .binary_search_by_key(&pid, |&idx| resolved[idx].0)
                    .ok()
                    .map(|pos| member_indices[pos])
            } else {
                member_indices
                    .iter()
                    .copied()
                    .find(|&idx| resolved[idx].0 == pid)
            };
            let Some(idx) = idx else {
                continue;
            };
            let id = &resolved[idx].1;
            let r = identity::richness(id);
            let id_origin = id.origin.as_deref().filter(|o| !o.is_empty());
            if best_richness < r {
                best_richness = r;
                best_label = Some(id.label.as_str());
                if let Some(o) = id_origin {
                    origin = Some(o);
                }
            } else if origin.is_none() {
                if let Some(o) = id_origin {
                    origin = Some(o);
                }
            }
        }
        self.fill_group_metrics(g, now_ft, false);
        if let Some(o) = origin {
            g.origin.clear();
            g.origin.push_str(o);
        }
        if let Some(label) = best_label {
            g.name.clear();
            g.name.push_str(label);
            g.name_lower.clear();
            if label.is_ascii() {
                g.name_lower.push_str(label);
                g.name_lower.make_ascii_lowercase();
            } else {
                g.name_lower.push_str(&label.to_lowercase());
            }
        }
    }

    fn fill_group_metrics(&self, g: &mut AppGroup, now_ft: i64, refresh_identity: bool) {
        let (mut ram, mut cpu, mut disk, mut oldest) = (0u64, 0.0f32, 0.0f64, 0i64);
        let mut min_pid = u32::MAX;
        let mut ram_complete = true;
        let mut gpu_max = 0.0f32;
        let mut gpu_known = false;
        let mut vram = 0u64;
        let mut vram_known = false;
        let mut has_window = false;
        let mut focused = false;
        let mut leftover = None;
        let mut origin = String::new();
        let mut best_label = String::new();
        let mut best_richness = 0u8;
        let mut steal = None::<StealKind>;
        for &pid in &g.pids {
            let Some(p) = self.proc(pid) else {
                continue;
            };
            if pid < min_pid {
                min_pid = pid;
            }
            ram += self.mem_of(p);
            ram_complete &= metric_available(self.metric, p);
            cpu += p.cpu_pct;
            disk += p.disk_bps;
            if let Some(load) = p.gpu_load {
                gpu_known = true;
                if load > gpu_max {
                    gpu_max = load;
                }
            }
            if let Some(v) = p.gpu_vram {
                vram_known = true;
                vram += v;
            }
            has_window |= p.has_window;
            focused |= p.focused;
            if oldest == 0 || p.create_time < oldest {
                oldest = p.create_time;
            }
            if refresh_identity {
                let id = identity::of(p);
                let r = identity::richness(&id);
                if best_richness < r {
                    best_richness = r;
                    best_label = id.label;
                    if let Some(o) = id.origin {
                        origin = o;
                    }
                } else if origin.is_empty() {
                    if let Some(o) = id.origin {
                        origin = o;
                    }
                }
            }
            if leftover.is_none() {
                leftover = identity::leftover_reason_for(
                    &p.cmdline,
                    p.kernel_state,
                    p.has_window,
                    self.locale,
                )
                .map(|s| s.to_string());
            }
            if let Some(s) = self.steal_of(p, now_ft) {
                if steal.map(StealKind::rank).unwrap_or(0) < s.rank() {
                    steal = Some(s);
                }
            }
        }
        g.min_pid = if min_pid == u32::MAX { 0 } else { min_pid };
        g.ram = ram;
        g.ram_complete = ram_complete;
        g.cpu = cpu;
        g.gpu = gpu_max;
        g.gpu_known = gpu_known;
        g.vram = vram;
        g.vram_known = vram_known;
        g.disk = disk;
        g.oldest = oldest;
        g.has_window = has_window;
        g.focused = focused;
        g.leftover = leftover;
        g.steal = steal;
        if refresh_identity {
            if !origin.is_empty() {
                g.origin = origin;
            }
            if best_richness > 0 {
                g.name_lower.clear();
                if best_label.is_ascii() {
                    g.name_lower.push_str(&best_label);
                    g.name_lower.make_ascii_lowercase();
                } else {
                    g.name_lower.push_str(&best_label.to_lowercase());
                }
                g.name = best_label;
            }
        }
    }

    /// Reconcile existing groups under hover against `keep` (exited OR filtered-out PIDs
    /// leave the group) and re-check group resource thresholds.
    fn reconcile_groups(
        &mut self,
        keep: &mut HashSet<u32>,
        resources: &ResourceFilter,
        now_ft: i64,
    ) {
        if self.groups.is_empty() {
            return;
        }
        let mut dropped_pids = Vec::new();
        let mut gs = std::mem::take(&mut self.groups);
        for g in gs.iter_mut() {
            let before = g.pids.len();
            g.pids.retain(|pid| keep.contains(pid));
            // Only re-resolve group identity if membership changed or name is empty;
            // under steady hover, PIDs and identity stay identical while live numbers refresh.
            let need_identity = g.pids.len() != before || g.name.is_empty();
            self.fill_group_metrics(g, now_ft, need_identity);
            if !g.pids.is_empty()
                && !resources.passes(
                    g.ram,
                    g.cpu,
                    g.gpu_known.then_some(g.gpu),
                    g.vram_known.then_some(g.vram),
                )
            {
                dropped_pids.append(&mut g.pids);
            }
        }
        self.groups = gs;
        for pid in dropped_pids {
            keep.remove(&pid);
        }
    }
}

fn compute_subtree(
    pid: u32,
    procs: &[ProcInfo],
    by_pid: &HashMap<u32, usize>,
    children: &HashMap<u32, Vec<u32>>,
    metric: MemMetric,
    out: &mut HashMap<u32, SubtreeTotals>,
    depth: usize,
) -> SubtreeTotals {
    if let Some(&cached) = out.get(&pid) {
        return cached;
    }
    let (own, own_cpu) = by_pid
        .get(&pid)
        .map(|&i| (metric_of(metric, &procs[i]), procs[i].cpu_pct))
        .unwrap_or((0, 0.0));
    let mut totals = SubtreeTotals {
        mem: own,
        count: 1,
        cpu: own_cpu,
    };
    if depth < 128 {
        if let Some(kids) = children.get(&pid) {
            for &k in kids {
                let child = compute_subtree(k, procs, by_pid, children, metric, out, depth + 1);
                totals.mem += child.mem;
                totals.count += child.count;
                totals.cpu += child.cpu;
            }
        }
    }
    out.insert(pid, totals);
    totals
}

fn insert_by_value(
    rows: &mut Vec<Row>,
    row: Row,
    value: f32,
    desc: bool,
    value_of: impl Fn(&Row) -> Option<f32>,
) {
    let at = rows
        .iter()
        .position(|r| value_of(r).is_some_and(|v| if desc { value > v } else { value < v }))
        .unwrap_or(rows.len());
    rows.insert(at, row);
}

fn born_since_rebuild(keep: &HashSet<u32>, at_rebuild: &HashSet<u32>) -> Vec<u32> {
    let mut out: Vec<u32> = keep.difference(at_rebuild).copied().collect();
    out.sort_unstable();
    out
}

#[cfg(test)]
mod tests;
