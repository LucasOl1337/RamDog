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
    /// Temporary file previews are inserted after sorting, never part of the process total.
    #[cfg(target_os = "linux")]
    FilePreview(Option<usize>),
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
        self.search.trim().to_lowercase().hash(&mut h);
        self.resources.min_mb.hash(&mut h);
        ((self.resources.min_cpu * 100.0) as u32).hash(&mut h);
        ((self.resources.min_gpu * 100.0) as u32).hash(&mut h);
        self.resources.min_vram_mb.hash(&mut h);
        let mut cats: Vec<u8> = self.cat_enabled.iter().map(|c| *c as u8).collect();
        cats.sort_unstable();
        cats.hash(&mut h);
        let mut ex: Vec<u32> = self.expanded.iter().copied().collect();
        ex.sort_unstable();
        ex.hash(&mut h);
        let mut cc: Vec<u8> = self.collapsed_cats.iter().map(|c| *c as u8).collect();
        cc.sort_unstable();
        cc.hash(&mut h);
        self.group_apps.hash(&mut h);
        self.show_kernel_rows.hash(&mut h);
        (metric as u8).hash(&mut h);
        (locale as u8).hash(&mut h);
        let mut ca: Vec<&String> = self.expanded_apps.iter().collect();
        ca.sort_unstable();
        ca.hash(&mut h);
        h.finish()
    }
}

/// Complete, self-consistent process table and accounting state for one snapshot.
pub(super) struct ProcessTable {
    procs: Vec<ProcInfo>,
    by_pid: HashMap<u32, usize>,
    children: HashMap<u32, Vec<u32>>,
    cats: HashMap<u32, Category>,
    subtree: HashMap<u32, u64>,
    subtree_count: HashMap<u32, usize>,
    subtree_cpu: HashMap<u32, f32>,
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
            subtree: HashMap::new(),
            subtree_count: HashMap::new(),
            subtree_cpu: HashMap::new(),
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
        );
        let thieves = accounting::calculate_thieves(
            &self.procs,
            self.metric,
            self.ncpu,
            now_ft,
            pressure.game_open,
        );
        let cpu_split = accounting::calculate_cpu_split(&self.procs, self.last_sys_cpu);
        let cat_totals = accounting::calculate_cat_totals(&self.procs, &self.cats, self.metric);
        let private_cat_totals =
            accounting::calculate_cat_totals(&self.procs, &self.cats, MemMetric::Private);
        let metric_total = self.procs.iter().map(|p| self.mem_of(p)).sum();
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

    #[cfg(target_os = "linux")]
    pub(super) fn linux_mem(&self) -> &crate::procs::LinuxMem {
        &self.kernel.linux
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
        self.subtree
            .get(&pid)
            .copied()
            .unwrap_or_else(|| self.proc(pid).map(|p| self.mem_of(p)).unwrap_or(0))
    }

    pub(super) fn subtree_count(&self, pid: u32) -> usize {
        self.subtree_count.get(&pid).copied().unwrap_or(1)
    }

    pub(super) fn subtree_cpu(&self, pid: u32) -> f32 {
        self.subtree_cpu
            .get(&pid)
            .copied()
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
        accounting::sys_row_tip(kind, &self.kernel, locale)
    }

    pub(super) fn shown_count(&self) -> usize {
        self.row_cache.shown_count()
    }

    pub(super) fn waiting_for_rows(&self) -> usize {
        self.born_frozen.len()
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
                let mut categories = HashMap::new();
                if view.view == ViewMode::Category {
                    for &pid in &keep {
                        if let Some(p) = self.proc(pid) {
                            let (bytes, count) = categories.entry(self.cat(pid)).or_insert((0, 0));
                            *bytes += self.mem_of(p);
                            *count += 1;
                        }
                    }
                }
                let groups = &self.groups;
                self.row_cache.reconcile(
                    &keep,
                    shown_count,
                    self.derived.breakdown,
                    &categories,
                    |gi| groups.get(gi).map(|g| g.pids.as_slice()),
                );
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
        self.by_pid = self
            .procs
            .iter()
            .enumerate()
            .map(|(i, p)| (p.pid, i))
            .collect();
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
        self.subtree.clear();
        self.subtree_count.clear();
        self.subtree_cpu.clear();
        let pids: Vec<u32> = self.procs.iter().map(|p| p.pid).collect();
        for pid in pids {
            self.subtree_total(pid, 0);
        }
    }

    fn subtree_total(&mut self, pid: u32, depth: usize) -> (u64, usize, f32) {
        if let (Some(&t), Some(&c), Some(&u)) = (
            self.subtree.get(&pid),
            self.subtree_count.get(&pid),
            self.subtree_cpu.get(&pid),
        ) {
            return (t, c, u);
        }
        let (own, own_cpu) = self
            .by_pid
            .get(&pid)
            .map(|&i| {
                (
                    metric_of(self.metric, &self.procs[i]),
                    self.procs[i].cpu_pct,
                )
            })
            .unwrap_or((0, 0.0));
        let mut total = own;
        let mut count = 1usize;
        let mut cpu = own_cpu;
        if depth < 128 {
            let kids = self.children.get(&pid).cloned().unwrap_or_default();
            for k in kids {
                let (t, c, u) = self.subtree_total(k, depth + 1);
                total += t;
                count += c;
                cpu += u;
            }
        }
        self.subtree.insert(pid, total);
        self.subtree_count.insert(pid, count);
        self.subtree_cpu.insert(pid, cpu);
        (total, count, cpu)
    }

    fn matching_pids(&self, view: &TableView<'_>, search_lower: &str) -> Vec<u32> {
        let grouped = view.groups_apps_in_view();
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
                )
            })
            .map(|p| p.pid)
            .collect()
    }

    fn steal_rank(&self, p: &ProcInfo, now_ft: i64) -> u8 {
        self.steal_of(p, now_ft).map(StealKind::rank).unwrap_or(0)
    }

    fn sort_pids(&self, pids: &mut [u32], tree: bool, sort: SortKey, desc: bool, now_ft: i64) {
        pids.sort_by(|a, b| {
            let (pa, pb) = match (self.proc(*a), self.proc(*b)) {
                (Some(x), Some(y)) => (x, y),
                _ => return std::cmp::Ordering::Equal,
            };
            let fa = self.proc_sort_fields(pa, tree, now_ft);
            let fb = self.proc_sort_fields(pb, tree, now_ft);
            cmp_sort_fields(sort, desc, &fa, &fb).then(pa.pid.cmp(&pb.pid))
        });
    }

    fn proc_sort_fields<'a>(&'a self, p: &'a ProcInfo, tree: bool, now_ft: i64) -> SortFields<'a> {
        SortFields {
            name_lower: &p.name_lower,
            name_tiebreak_pid: Some(p.pid),
            ram: if tree {
                self.subtree.get(&p.pid).copied().unwrap_or(0)
            } else {
                self.mem_of(p)
            },
            cat: self.cat(p.pid),
            pid_key: p.pid,
            cpu: if tree {
                self.subtree_cpu.get(&p.pid).copied().unwrap_or(p.cpu_pct)
            } else {
                p.cpu_pct + p.cpu_children_pct
            },
            gpu: p.gpu_load.unwrap_or(-1.0),
            vram: p.gpu_vram.unwrap_or(0),
            state: (p.focused, p.has_window, p.kernel_state == Some('Z')),
            disk: p.disk_bps,
            create_time: p.create_time,
            parent_name: self
                .proc(p.ppid)
                .map(|parent| parent.name_lower.as_str())
                .unwrap_or(""),
            parent_uses_ram_tie: true,
            steal_rank: self.steal_rank(p, now_ft),
            steal_cpu: p.cpu_pct,
        }
    }

    fn group_sort_fields<'a>(&self, g: &'a AppGroup) -> SortFields<'a> {
        SortFields {
            name_lower: &g.name_lower,
            name_tiebreak_pid: None,
            ram: g.ram,
            cat: g.cat,
            pid_key: g.pids.iter().min().copied().unwrap_or(0),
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
        // System rows reconcile with PSS. Do not mix them with virtual, RSS or USS columns.
        #[cfg(target_os = "linux")]
        if self.metric != MemMetric::Proportional {
            return Vec::new();
        }
        let b = self.derived.breakdown;
        if !b.kernel_ok {
            return Vec::new();
        }
        let mut out = b.parts();
        out.push((
            SysRow::SharedAndCache,
            b.system_bytes(SysRow::SharedAndCache),
        ));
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
                let hitset: HashSet<u32> = hits.iter().copied().collect();
                let mut visible: HashSet<u32> = hitset.clone();
                let mut auto_expand: HashSet<u32> = HashSet::new();
                for &h in &hits {
                    for a in self.ancestry(h) {
                        visible.insert(a);
                        auto_expand.insert(a);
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
                let mut rows = Vec::new();
                let mut stack: Vec<(u32, u8)> = roots.into_iter().rev().map(|p| (p, 0u8)).collect();
                while let Some((pid, depth)) = stack.pop() {
                    let mut kids: Vec<u32> = self
                        .children
                        .get(&pid)
                        .map(|k| k.iter().copied().filter(|c| visible.contains(c)).collect())
                        .unwrap_or_default();
                    let has_children = !kids.is_empty();
                    let expanded = has_children
                        && (view.expanded.contains(&pid)
                            || (filtering && auto_expand.contains(&pid)));
                    rows.push(Row::Proc {
                        pid,
                        depth,
                        has_children,
                        expanded,
                        dim: filtering && !hitset.contains(&pid),
                    });
                    if expanded && depth < 60 {
                        self.sort_pids(&mut kids, true, view.sort, view.sort_desc, now_ft);
                        for k in kids.into_iter().rev() {
                            stack.push((k, depth + 1));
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
                tree.then(|| self.subtree.get(&pid).copied())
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
        let mut by_key: HashMap<String, Vec<u32>> = HashMap::new();
        for pid in hits {
            let Some(p) = self.proc(pid) else { continue };
            by_key.entry(identity::of(p).key).or_default().push(pid);
        }
        let mut groups: Vec<AppGroup> = Vec::with_capacity(by_key.len());
        for (key, mut pids) in by_key {
            self.sort_pids(&mut pids, false, view.sort, view.sort_desc, now_ft);
            let Some(p) = pids.first().and_then(|pid| self.proc(*pid)) else {
                continue;
            };
            let mut g = AppGroup {
                key,
                icon_key: p.exe_path.to_lowercase(),
                name: String::new(),
                name_lower: String::new(),
                cat: self.cat(pids[0]),
                pids,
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
            self.fill_group(&mut g, now_ft);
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
        for gi in base..(base + added) {
            let g = &self.groups[gi];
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

    fn fill_group(&self, g: &mut AppGroup, now_ft: i64) {
        let (mut ram, mut cpu, mut disk, mut oldest) = (0u64, 0.0f32, 0.0f64, 0i64);
        let mut ram_complete = true;
        let mut gpu_max = 0.0f32;
        let mut gpu_known = false;
        let mut vram = 0u64;
        let mut vram_known = false;
        let mut has_window = false;
        let mut focused = false;
        let mut leftover = None;
        let mut origin = String::new();
        let mut best = None::<identity::Identity>;
        let mut steal = None::<StealKind>;
        for &pid in &g.pids {
            let Some(p) = self.proc(pid) else { continue };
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
            let id = identity::of(p);
            if best.as_ref().map(|b| identity::richness(b)).unwrap_or(0) < identity::richness(&id) {
                if let Some(o) = &id.origin {
                    origin = o.clone();
                }
                best = Some(id);
            } else if origin.is_empty() {
                if let Some(o) = &id.origin {
                    origin = o.clone();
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
        if !origin.is_empty() {
            g.origin = origin;
        }
        g.steal = steal;
        if let Some(id) = best {
            g.name = id.label;
            g.name_lower = g.name.to_lowercase();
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
            g.pids.retain(|pid| keep.contains(pid));
            self.fill_group(g, now_ft);
            if !g.pids.is_empty()
                && !resources.passes(
                    g.ram,
                    g.cpu,
                    g.gpu_known.then_some(g.gpu),
                    g.vram_known.then_some(g.vram),
                )
            {
                dropped_pids.extend(g.pids.drain(..));
            }
        }
        self.groups = gs;
        for pid in dropped_pids {
            keep.remove(&pid);
        }
    }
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
