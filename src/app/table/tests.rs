use std::collections::{BTreeMap, HashSet};

use super::*;
use crate::categories::Category;
use crate::config::{Locale, MemMetric, ViewMode};
use crate::kit::MB;
use crate::metrics::SysSample;
use crate::procs::{KernelMem, MemStatus, ProcInfo};

const NOW_FT: i64 = 10_000_000 * 3600; // 1 hour since epoch

fn proc_info(pid: u32, name: &str, ram_mb: u64) -> ProcInfo {
    ProcInfo {
        pid,
        name: name.into(),
        name_lower: name.to_lowercase(),
        exe_path: format!("/usr/bin/{name}"),
        private_ws: ram_mb * MB,
        working_set: ram_mb * MB,
        commit: ram_mb * MB,
        create_time: NOW_FT - 10_000_000 * 600,
        ..ProcInfo::default()
    }
}

fn flat_proc(pid: u32) -> Row {
    Row::Proc {
        pid,
        depth: 0,
        has_children: false,
        expanded: false,
        dim: false,
    }
}

struct ViewState {
    view: ViewMode,
    sort: SortKey,
    sort_desc: bool,
    search: String,
    cat_enabled: HashSet<Category>,
    expanded: HashSet<u32>,
    collapsed_cats: HashSet<Category>,
    expanded_apps: HashSet<String>,
    group_apps: bool,
    show_kernel_rows: bool,
    resources: ResourceFilter,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            view: ViewMode::List,
            sort: SortKey::Ram,
            sort_desc: true,
            search: String::new(),
            cat_enabled: Category::ALL.into_iter().collect(),
            expanded: HashSet::new(),
            collapsed_cats: HashSet::new(),
            expanded_apps: HashSet::new(),
            group_apps: false,
            show_kernel_rows: false,
            resources: ResourceFilter::default(),
        }
    }
}

impl ViewState {
    fn as_view(&self) -> TableView<'_> {
        TableView {
            view: self.view,
            sort: self.sort,
            sort_desc: self.sort_desc,
            search: &self.search,
            cat_enabled: &self.cat_enabled,
            expanded: &self.expanded,
            collapsed_cats: &self.collapsed_cats,
            expanded_apps: &self.expanded_apps,
            group_apps: self.group_apps,
            show_kernel_rows: self.show_kernel_rows,
            resources: self.resources,
        }
    }
}

fn table_with(procs: Vec<ProcInfo>) -> ProcessTable {
    let mut table = ProcessTable::new(16, MemMetric::Private, Locale::Portuguese);
    table.ingest(
        procs,
        MemStatus::default(),
        KernelMem::default(),
        &SysSample::default(),
        &BTreeMap::new(),
        MemMetric::Private,
        Locale::Portuguese,
    );
    table
}

fn proc_pids(rows: &[Row]) -> Vec<u32> {
    rows.iter()
        .filter_map(|r| match *r {
            Row::Proc { pid, .. } => Some(pid),
            _ => None,
        })
        .collect()
}

#[test]
fn every_sort_column_preserves_ascending_and_descending_semantics() {
    let mut a = proc_info(10, "alpha", 1);
    let mut b = proc_info(20, "beta", 2);
    a.cpu_pct = 1.0;
    b.cpu_pct = 2.0;
    a.gpu_load = Some(1.0);
    b.gpu_load = Some(2.0);
    a.gpu_vram = Some(1);
    b.gpu_vram = Some(2);
    a.disk_bps = 1.0;
    b.disk_bps = 2.0;
    a.create_time = NOW_FT - 10_000_000 * 100;
    b.create_time = NOW_FT - 10_000_000 * 200;
    b.focused = true;
    a.ppid = 10;
    b.ppid = 20;
    // Make b rank higher on Steal (leftover headless process using high CPU)
    b.cmdline = "qemu-system-x86_64 -display none".into();
    b.cpu_pct = 25.0;
    a.cpu_pct = 1.0;

    let mut overrides = BTreeMap::new();
    overrides.insert("alpha".into(), Category::Ai);
    overrides.insert("beta".into(), Category::Dev);

    let mut table = ProcessTable::new(16, MemMetric::Private, Locale::Portuguese);
    table.ingest(
        vec![b, a],
        MemStatus::default(),
        KernelMem::default(),
        &SysSample::default(),
        &overrides,
        MemMetric::Private,
        Locale::Portuguese,
    );

    let mut vs = ViewState::default();
    for key in [
        SortKey::Name,
        SortKey::Ram,
        SortKey::Cat,
        SortKey::Pid,
        SortKey::Cpu,
        SortKey::Gpu,
        SortKey::Vram,
        SortKey::Disk,
        SortKey::Age,
        SortKey::Parent,
        SortKey::State,
        SortKey::Steal,
    ] {
        for desc in [false, true] {
            vs.sort = key;
            vs.sort_desc = desc;
            let pids = proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT));
            assert_eq!(
                pids,
                if desc { vec![20, 10] } else { vec![10, 20] },
                "{key:?}, desc={desc}"
            );
        }
    }
}

#[test]
fn tied_numeric_columns_keep_pid_ascending_even_when_descending() {
    let mut table = table_with(vec![proc_info(2, "same", 0), proc_info(1, "same", 0)]);
    let mut vs = ViewState {
        sort_desc: true,
        ..ViewState::default()
    };
    for key in [
        SortKey::Ram,
        SortKey::Cat,
        SortKey::Cpu,
        SortKey::Gpu,
        SortKey::Vram,
        SortKey::Disk,
        SortKey::Age,
        SortKey::Parent,
        SortKey::State,
        SortKey::Steal,
    ] {
        vs.sort = key;
        let pids = proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT));
        assert_eq!(pids, vec![1, 2], "{key:?}");
    }
    vs.sort = SortKey::Name;
    let pids = proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT));
    assert_eq!(pids, vec![2, 1]);
}

#[test]
fn unknown_gpu_sorts_below_measured_zero_and_nan_falls_back_to_pid() {
    let mut a = proc_info(1, "one", 0);
    let mut b = proc_info(2, "two", 0);
    a.cpu_pct = f32::NAN;
    a.disk_bps = f64::NAN;
    b.gpu_load = Some(0.0);
    let mut table = table_with(vec![b, a]);

    let mut vs = ViewState {
        sort: SortKey::Gpu,
        sort_desc: true,
        ..ViewState::default()
    };
    assert_eq!(
        proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT)),
        vec![2, 1]
    );
    for key in [SortKey::Cpu, SortKey::Disk] {
        vs.sort = key;
        assert_eq!(
            proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT)),
            vec![1, 2]
        );
    }
}

#[test]
fn search_matches_all_sources_and_exact_pid_only() {
    let mut p = proc_info(1234, "worker", 10);
    p.exe_path = "/opt/Vendor/tool".into();
    p.cmdline = "worker --Project=Alpha".into();
    p.launcher.host = Some("TerminalHost".into());
    p.window_title = Some("Unpublished document".into());
    let label = crate::identity::of(&p).label;
    let mut table = table_with(vec![p]);
    let mut vs = ViewState::default();

    for search in [
        "WORKER",
        "vendor",
        "project=alpha",
        "terminalhost",
        "unpublished",
        "1234",
        label.as_str(),
    ] {
        vs.search = search.into();
        assert_eq!(
            proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT)),
            vec![1234],
            "{search}"
        );
    }
    for miss in ["123", "absent"] {
        vs.search = miss.into();
        assert!(table
            .rows_for_frame(false, &vs.as_view(), NOW_FT)
            .is_empty());
    }
}

#[test]
fn memory_metric_switches_drive_filtering_sorting_and_subtrees() {
    let mut parent = proc_info(1, "parent", 4);
    parent.working_set = 8 * MB;
    parent.commit = 16 * MB;
    #[cfg(target_os = "linux")]
    {
        parent.linux_memory = Some(crate::procs::LinuxProcessMemory {
            uss: 3 * MB,
            pss: 12 * MB,
            ..Default::default()
        });
    }
    let mut child = proc_info(2, "child", 6);
    child.ppid = 1;
    child.working_set = 7 * MB;
    child.commit = 12 * MB;

    let mut table = table_with(vec![parent, child]);
    let mut vs = ViewState {
        sort: SortKey::Ram,
        sort_desc: true,
        ..ViewState::default()
    };

    assert_eq!(table.subtree_mem(1), 10 * MB);
    assert_eq!(table.subtree_count(1), 2);
    assert_eq!(
        proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT)),
        vec![2, 1]
    );

    table.set_metric(MemMetric::WorkingSet);
    assert_eq!(table.subtree_mem(1), 15 * MB);
    assert_eq!(
        proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT)),
        vec![1, 2]
    );
    vs.resources.min_mb = 8;
    assert_eq!(
        proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT)),
        vec![1]
    );

    table.set_metric(MemMetric::Commit);
    assert_eq!(table.subtree_mem(1), 28 * MB);
    assert_eq!(
        proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT)),
        vec![1, 2]
    );

    #[cfg(target_os = "linux")]
    {
        table.set_metric(MemMetric::Proportional);
        assert!(table.subtree_memory_available(2) == false);
        assert!(table.subtree_memory_available(1) == false);
        assert_eq!(table.subtree_mem(1), 12 * MB);
    }
}

#[test]
fn tree_view_sorts_by_subtree_totals_and_auto_expands_filtered_ancestors() {
    let mut shell = proc_info(1, "shell", 1);
    shell.cpu_pct = 1.0;
    shell.cpu_children_pct = 10.0;
    let mut leaf = proc_info(3, "target_leaf", 99);
    leaf.ppid = 1;
    leaf.cpu_pct = 2.0;
    let mut worker = proc_info(2, "worker", 5);
    worker.cpu_pct = 5.0;
    let mut sub = proc_info(4, "sub", 1);
    sub.ppid = 2;
    sub.cpu_pct = 20.0;

    let mut table = table_with(vec![shell, worker, leaf, sub]);

    // List CPU sort credits exited children to shell (11%) over worker (5%).
    let mut vs = ViewState {
        view: ViewMode::List,
        sort: SortKey::Cpu,
        sort_desc: true,
        ..ViewState::default()
    };
    let list_pids = proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT));
    assert_eq!(list_pids[0], 4);
    assert_eq!(list_pids[1], 1);

    // Tree CPU sort ranks worker root (5+20=25%) above shell root (1+2=3%).
    vs.view = ViewMode::Tree;
    let tree_roots = proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT));
    assert_eq!(tree_roots, vec![2, 1]);

    // Tree RAM sort ranks shell root (1+99=100 MB) above worker root (5+1=6 MB).
    vs.sort = SortKey::Ram;
    let tree_roots = proc_pids(table.rows_for_frame(false, &vs.as_view(), NOW_FT));
    assert_eq!(tree_roots, vec![1, 2]);

    // Filtering by leaf auto-expands dimmed ancestor 1 and shows leaf 3 at depth 1.
    vs.search = "target_leaf".into();
    let rows = table.rows_for_frame(false, &vs.as_view(), NOW_FT);
    assert_eq!(
        rows,
        &[
            Row::Proc {
                pid: 1,
                depth: 0,
                has_children: true,
                expanded: true,
                dim: true,
            },
            Row::Proc {
                pid: 3,
                depth: 1,
                has_children: false,
                expanded: false,
                dim: false,
            },
        ]
    );
    assert_eq!(table.descendants(1), vec![3]);
    assert_eq!(table.ancestry(3), vec![1]);
}

#[test]
fn hover_freezes_order_reconciles_exits_and_tracks_born_frozen_until_thaw() {
    let mut table = table_with(vec![proc_info(1, "one", 30), proc_info(2, "two", 20)]);
    let mut vs = ViewState {
        resources: ResourceFilter {
            min_mb: 10,
            ..ResourceFilter::default()
        },
        ..ViewState::default()
    };

    // Initial build even while hovering must populate rows.
    let r = table.rows_for_frame(true, &vs.as_view(), NOW_FT).to_vec();
    assert_eq!(r, vec![flat_proc(1), flat_proc(2)]);
    assert!(!table.order_frozen());
    assert_eq!(table.shown_count(), 2);

    // Next snapshot: pid 1 drops below filter, pid 2 grows, pid 3 is newly born with top RAM.
    let mut p3 = proc_info(3, "three", 50);
    p3.cpu_pct = 36.0;
    p3.cpu_raw_pct = 36.0;
    let mut p2 = proc_info(2, "two", 40);
    p2.cpu_pct = 43.0;
    p2.cpu_raw_pct = 43.0;
    let mut sys = SysSample::default();
    sys.cpu_pct = Some(100.0);
    table.ingest(
        vec![proc_info(1, "one", 5), p2, p3],
        MemStatus::default(),
        KernelMem::default(),
        &sys,
        &BTreeMap::new(),
        MemMetric::Private,
        Locale::Portuguese,
    );

    // Under hover: pid 1 removed, pid 3 waits (not inserted), order frozen, CpuGap includes pid 3!
    let r = table.rows_for_frame(true, &vs.as_view(), NOW_FT).to_vec();
    assert_eq!(r, vec![flat_proc(2)]);
    assert!(table.order_frozen());
    assert_eq!(table.shown_count(), 2);
    let gap = table.cpu_gap().expect("cpu_gap present");
    // Unlisted (100 - 79 = 21) + born_frozen (36) = 57
    assert!((gap.total() - 57.0).abs() < 1e-4);
    assert_eq!(gap.born.len(), 1);
    assert_eq!(gap.born[0].name, "three");

    // Leaving hover applies the deferred order once and clears born_frozen.
    let r = table.rows_for_frame(false, &vs.as_view(), NOW_FT).to_vec();
    assert_eq!(r, vec![flat_proc(3), flat_proc(2)]);
    assert!(!table.order_frozen());
    assert!(table.cpu_gap().unwrap().born.is_empty());

    // Explicit search change rebuilds immediately even while hovering.
    vs.search = "two".into();
    let r = table.rows_for_frame(true, &vs.as_view(), NOW_FT).to_vec();
    assert_eq!(r, vec![flat_proc(2)]);
}

#[test]
fn grouped_reconcile_drops_filtered_members_and_avoids_duplicate_when_expanded_group_shrinks() {
    let a1 = proc_info(10, "brave", 30);
    let a2 = proc_info(11, "brave", 30);
    let b1 = proc_info(20, "worker", 10);
    let b2 = proc_info(21, "worker", 10);
    let mut table = table_with(vec![a1, a2, b1, b2]);

    let brave_key = crate::identity::of(table.proc(10).unwrap()).key;
    let vs = ViewState {
        group_apps: true,
        expanded_apps: HashSet::from([brave_key]),
        resources: ResourceFilter {
            min_mb: 15,
            ..ResourceFilter::default()
        },
        ..ViewState::default()
    };

    // Both groups pass min_mb=15 (brave=60 MB expanded, worker=20 MB collapsed).
    let rows = table.rows_for_frame(false, &vs.as_view(), NOW_FT).to_vec();
    assert_eq!(
        rows,
        vec![
            Row::AppHeader { gi: 0 },
            Row::Proc {
                pid: 10,
                depth: 1,
                has_children: false,
                expanded: false,
                dim: false,
            },
            Row::Proc {
                pid: 11,
                depth: 1,
                has_children: false,
                expanded: false,
                dim: false,
            },
            Row::AppHeader { gi: 1 },
        ]
    );

    // Next snapshot under hover:
    // - brave loses pid 11 (shrinks 2 -> 1 while expanded; pid 10 has 40 MB >= 15 MB)
    // - worker drops to 5 + 5 = 10 MB (< 15 MB resource threshold!)
    table.ingest(
        vec![
            proc_info(10, "brave", 40),
            proc_info(20, "worker", 5),
            proc_info(21, "worker", 5),
        ],
        MemStatus::default(),
        KernelMem::default(),
        &SysSample::default(),
        &BTreeMap::new(),
        MemMetric::Private,
        Locale::Portuguese,
    );

    let rows = table.rows_for_frame(true, &vs.as_view(), NOW_FT).to_vec();
    // brave promotes cleanly to ONE depth-0 row (no duplicate depth-1!),
    // and worker disappears because its group total dropped below min_mb=15!
    assert_eq!(rows, vec![flat_proc(10)]);
    assert!(table.order_frozen());
}

#[test]
fn system_rows_and_cpu_gap_interleave_by_value_without_splitting_open_apps() {
    let mut b1 = proc_info(1, "brave", 500);
    b1.cpu_pct = 20.0;
    b1.cpu_raw_pct = 20.0;
    let mut b2 = proc_info(2, "brave", 500);
    b2.cpu_pct = 20.0;
    b2.cpu_raw_pct = 20.0;
    let mut small = proc_info(3, "small", 100);
    small.cpu_pct = 5.0;
    small.cpu_raw_pct = 5.0;

    let mut mem = MemStatus::default();
    mem.total_phys = 4096 * MB;
    mem.avail_phys = 2096 * MB; // 2000 MB used
    let mut kernel = KernelMem::default();
    kernel.ok = true;
    #[cfg(target_os = "linux")]
    {
        kernel.linux.slab = 400 * MB;
        kernel.linux.shmem = 200 * MB;
    }
    #[cfg(not(target_os = "linux"))]
    {
        kernel.paged_pool = 400 * MB;
        kernel.nonpaged_pool = 200 * MB;
    }
    let mut sys = SysSample::default();
    sys.cpu_pct = Some(66.0); // listed = 45%, unlisted = 21% -> sits between brave (40%) and small (5%)

    #[cfg(target_os = "linux")]
    for p in [&mut b1, &mut b2, &mut small] {
        p.linux_memory = Some(crate::procs::LinuxProcessMemory {
            pss: p.private_ws,
            shmem: Some(0),
            ..Default::default()
        });
    }
    let mut table = ProcessTable::new(16, MemMetric::DEFAULT, Locale::Portuguese);
    table.ingest(
        vec![b1, b2, small],
        mem,
        kernel,
        &sys,
        &BTreeMap::new(),
        MemMetric::DEFAULT,
        Locale::Portuguese,
    );
    let brave_key = crate::identity::of(table.proc(1).unwrap()).key;
    let mut vs = ViewState {
        group_apps: true,
        expanded_apps: HashSet::from([brave_key]),
        show_kernel_rows: true,
        sort: SortKey::Cpu,
        sort_desc: true,
        ..ViewState::default()
    };

    // CpuGap (21%) must appear AFTER brave's two open depth-1 rows and BEFORE small (5%).
    let rows = table.rows_for_frame(false, &vs.as_view(), NOW_FT).to_vec();
    let gap_pos = rows.iter().position(|r| matches!(r, Row::CpuGap)).unwrap();
    let small_pos = rows
        .iter()
        .position(|r| matches!(r, Row::Proc { pid: 3, .. }))
        .unwrap();
    assert_eq!(gap_pos, 3, "rows: {rows:?}");
    assert_eq!(small_pos, 4, "rows: {rows:?}");
    // On non-RAM sort, System rows are appended at the end.
    assert!(matches!(rows.last(), Some(Row::System { .. })));

    // On RAM sort desc: brave (1000 MB + 2 children) > System rows (400/300/200 MB) > small (100 MB).
    vs.sort = SortKey::Ram;
    let rows = table.rows_for_frame(false, &vs.as_view(), NOW_FT).to_vec();
    assert!(matches!(rows[0], Row::AppHeader { .. }));
    assert!(matches!(rows[1], Row::Proc { depth: 1, .. }));
    assert!(matches!(rows[2], Row::Proc { depth: 1, .. }));
    assert!(matches!(rows[3], Row::System { .. }));
    assert!(matches!(rows.last(), Some(Row::Proc { pid: 3, .. })));

    // MemBreakdown accounting sums exactly to used physical memory.
    let b = table.derived().breakdown;
    assert_eq!(b.used, 2000 * MB);
    assert_eq!(b.processes, 1100 * MB);
    assert_eq!(b.measured() + b.shared_and_cache, b.used);
}

#[test]
fn cpu_gap_summary_aggregates_repeated_names_and_handles_empty_attribution() {
    let mut procs = Vec::new();
    for i in 0..40 {
        let mut p = proc_info(100 + i, "clang++", 1);
        p.cpu_pct = 0.5;
        p.cpu_raw_pct = 0.5;
        procs.push(p);
    }
    let mut cue = proc_info(200, "cue4mesh", 1);
    cue.cpu_pct = 15.0;
    cue.cpu_raw_pct = 15.0;
    procs.push(cue);
    let mut parent1 = proc_info(1, "dotnet", 1);
    parent1.cpu_children_pct = 12.0;
    let mut parent2 = proc_info(2, "node", 1);
    parent2.cpu_children_pct = 11.0;

    let mut sys = SysSample::default();
    sys.cpu_pct = Some(100.0);

    // First build with only parents (under hover next tick so clang++ and cue4mesh are born_frozen).
    let mut table = ProcessTable::new(16, MemMetric::Private, Locale::Portuguese);
    table.ingest(
        vec![parent1.clone(), parent2.clone()],
        MemStatus::default(),
        KernelMem::default(),
        &sys,
        &BTreeMap::new(),
        MemMetric::Private,
        Locale::Portuguese,
    );
    let vs = ViewState::default();
    table.rows_for_frame(false, &vs.as_view(), NOW_FT);

    // Second snapshot under hover adds 40 clang++ + cue4mesh.
    let mut next = vec![parent1, parent2];
    next.extend(procs);
    table.ingest(
        next,
        MemStatus::default(),
        KernelMem::default(),
        &sys,
        &BTreeMap::new(),
        MemMetric::Private,
        Locale::Portuguese,
    );
    table.rows_for_frame(true, &vs.as_view(), NOW_FT);
    let gap = table.cpu_gap().unwrap();
    assert_eq!(
        gap.summary(Locale::Portuguese),
        "novo: clang++ ×40 20% · novo: cue4mesh 15% · filhos curtos de dotnet 12%, node 11%"
    );

    // With no born and no short children, summary falls back to generic English label.
    let mut quiet = ProcessTable::new(16, MemMetric::Private, Locale::English);
    quiet.ingest(
        vec![proc_info(1, "idle", 1)],
        MemStatus::default(),
        KernelMem::default(),
        &sys,
        &BTreeMap::new(),
        MemMetric::Private,
        Locale::English,
    );
    quiet.ensure_derived(NOW_FT);
    assert_eq!(
        quiet.cpu_gap().unwrap().summary(Locale::English),
        "short-lived processes and kernel"
    );
}

#[test]
fn category_view_largest_now_and_reclassify_stay_consistent() {
    let mut table = table_with(vec![
        proc_info(1, "brave", 200),
        proc_info(2, "brave", 150),
        proc_info(3, "mygame", 400),
    ]);
    let vs = ViewState {
        view: ViewMode::Category,
        group_apps: true,
        ..ViewState::default()
    };

    let rows = table.rows_for_frame(false, &vs.as_view(), NOW_FT).to_vec();
    assert!(rows.iter().any(|r| matches!(r, Row::CatHeader { .. })));
    assert!(rows.iter().any(|r| matches!(r, Row::AppHeader { .. })));

    // Largest now sums brave across both PIDs when grouped.
    let top_grouped = table.largest_now(2, true);
    assert_eq!(top_grouped.len(), 2);
    assert_eq!(top_grouped[0].name, "mygame");
    assert_eq!(top_grouped[1].bytes, 350 * MB);
    assert_eq!(top_grouped[1].count, 2);

    // Reclassifying mygame as Games updates derived.pressure.game_open and cat_totals.
    assert!(!table.derived().pressure.game_open);
    let mut overrides = BTreeMap::new();
    overrides.insert("mygame".into(), Category::Games);
    table.reclassify(&overrides);
    table.ensure_derived(NOW_FT);
    assert!(table.derived().pressure.game_open);
    assert_eq!(
        table.derived().cat_totals.get(&Category::Games),
        Some(&(400 * MB, 1))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_global_total_uses_pss_once_and_does_not_guess_zram_ownership() {
    use crate::procs::LinuxProcessMemory;
    let mut app = proc_info(1, "browser", 170);
    app.linux_memory = Some(LinuxProcessMemory {
        uss: 170 * MB,
        pss: 350 * MB,
        anon: Some(200 * MB),
        file: Some(60 * MB),
        shmem: Some(90 * MB),
        swap: 400 * MB,
        swap_pss: Some(140 * MB),
    });
    let mut missing = proc_info(2, "unreadable", 80);
    missing.linux_pss_pending = true;
    let mem = MemStatus {
        total_phys: 1500 * MB,
        avail_phys: 500 * MB,
        swap_total: 900 * MB,
        swap_used: 800 * MB,
        ..Default::default()
    };
    let mut kernel = KernelMem {
        ok: true,
        ..Default::default()
    };
    kernel.linux.shmem = 440 * MB;
    kernel.linux.zram_used = 100 * MB;
    kernel.linux.zram_orig = 700 * MB;
    kernel.linux.slab = 60 * MB;
    kernel.linux.stacks = 10 * MB;
    kernel.linux.page_tables = 20 * MB;
    kernel.linux.percpu = 10 * MB;
    kernel.linux.tmpfs.push(("/tmp".into(), 1600 * MB));

    let parts = accounting::calculate_breakdown(&[app.clone(), missing.clone()], &mem, &kernel);
    assert_eq!((parts.unread, parts.pending), (1, 1));
    assert_eq!(parts.processes, 350 * MB);
    assert_eq!(parts.ram_files, 350 * MB);
    assert_eq!(parts.zram_swap, 100 * MB);
    assert_eq!(parts.linux_kernel, 100 * MB);
    assert_eq!(parts.difference(), (100 * MB) as i128);
    assert_eq!(parts.processes + parts.non_process(), mem.used_phys());

    app.linux_memory.as_mut().unwrap().swap = 0;
    app.linux_memory.as_mut().unwrap().swap_pss = None;
    assert_eq!(
        accounting::calculate_breakdown(&[app.clone(), missing], &mem, &kernel),
        parts
    );
    app.linux_memory.as_mut().unwrap().shmem = None;
    let old = accounting::calculate_breakdown(&[app], &mem, &kernel);
    assert_eq!(old.unsplit_pss, 350 * MB);
    assert_eq!(old.ram_files, 90 * MB);
    assert_eq!(old.measured() as i128 + old.difference(), old.used as i128);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_system_rows_update_without_moving_under_the_pointer() {
    let mut app = proc_info(1, "app", 40);
    app.linux_memory = Some(crate::procs::LinuxProcessMemory {
        pss: 70 * MB,
        shmem: Some(0),
        ..Default::default()
    });
    let mem = MemStatus {
        total_phys: 200 * MB,
        avail_phys: 20 * MB,
        ..Default::default()
    };
    let mut table = ProcessTable::new(8, MemMetric::DEFAULT, Locale::Portuguese);
    let feed = |table: &mut ProcessTable, shmem| {
        let mut k = KernelMem {
            ok: true,
            ..Default::default()
        };
        k.linux.shmem = shmem;
        table.ingest(
            vec![app.clone()],
            mem,
            k,
            &SysSample::default(),
            &BTreeMap::new(),
            MemMetric::DEFAULT,
            Locale::Portuguese,
        );
    };
    let mut vs = ViewState {
        show_kernel_rows: true,
        ..Default::default()
    };
    feed(&mut table, 90 * MB);
    let rows = table.rows_for_frame(false, &vs.as_view(), NOW_FT);
    assert_eq!(
        rows[0],
        Row::System {
            kind: SysRow::RamFiles,
            bytes: 90 * MB
        }
    );
    feed(&mut table, 10 * MB);
    let rows = table.rows_for_frame(true, &vs.as_view(), NOW_FT);
    assert_eq!(
        rows[0],
        Row::System {
            kind: SysRow::RamFiles,
            bytes: 10 * MB
        }
    );
    assert_eq!(
        rows[2],
        Row::System {
            kind: SysRow::SharedAndCache,
            bytes: 100 * MB
        }
    );
    let rows = table.rows_for_frame(false, &vs.as_view(), NOW_FT);
    assert_eq!(
        rows[0],
        Row::System {
            kind: SysRow::SharedAndCache,
            bytes: 100 * MB
        }
    );

    vs.view = ViewMode::Tree;
    feed(&mut table, 140 * MB);
    let rows = table.rows_for_frame(false, &vs.as_view(), NOW_FT);
    assert!(rows.contains(&Row::System {
        kind: SysRow::RamFiles,
        bytes: 140 * MB
    }));
    let b = table.derived().breakdown;
    assert_eq!(b.difference(), -((30 * MB) as i128));
    assert_eq!(b.measured() as i128 + b.difference(), b.used as i128);
    for metric in [MemMetric::WorkingSet, MemMetric::Private, MemMetric::Commit] {
        table.set_metric(metric);
        assert!(!table
            .rows_for_frame(false, &vs.as_view(), NOW_FT)
            .iter()
            .any(|r| matches!(r, Row::System { .. })));
        assert_eq!(table.derived().breakdown, b);
    }
}

#[test]
fn frozen_category_headers_follow_filtered_memory_and_exits() {
    let mut table = table_with(vec![
        proc_info(10, "test-app", 45),
        proc_info(14, "test-app", 35),
        proc_info(16, "unrelated", 55),
    ]);
    let vs = ViewState {
        view: ViewMode::Category,
        search: "test-app".into(),
        ..Default::default()
    };
    let rows = table.rows_for_frame(false, &vs.as_view(), NOW_FT);
    assert!(matches!(rows[0], Row::CatHeader{count:2,total,..} if total==80*MB));
    table.ingest(
        vec![
            proc_info(10, "test-app", 14),
            proc_info(16, "unrelated", 400),
        ],
        MemStatus::default(),
        KernelMem::default(),
        &SysSample::default(),
        &BTreeMap::new(),
        MemMetric::Private,
        Locale::Portuguese,
    );
    let rows = table.rows_for_frame(true, &vs.as_view(), NOW_FT);
    assert!(matches!(rows[0], Row::CatHeader{count:1,total,..} if total==14*MB));
    assert!(table.order_frozen());
}
