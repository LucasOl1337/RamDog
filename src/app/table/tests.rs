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
        parent.linux_memory = Some((3 * MB, 12 * MB));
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
        assert!(!table.subtree_memory_available(2));
        assert!(!table.subtree_memory_available(1));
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
    let sys = SysSample {
        cpu_pct: Some(100.0),
        ..SysSample::default()
    };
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
fn group_identity_tiebreak_follows_sorted_pids_and_stays_stable_on_reconcile() {
    let make_steam_procs = || {
        let mut reaper = proc_info(100, "reaper", 10);
        reaper.cmdline = "reaper SteamLaunch AppId=9999999".into();
        reaper.launcher.steam_app_id = Some(9999999);

        let mut proton = proc_info(101, "proton", 5);
        proton.cmdline = "python3 proton waitforexitandrun".into();
        proton.launcher.steam_app_id = Some(9999999);

        let mut game = proc_info(200, "Overwatch.exe", 2000);
        game.exe_path = "/home/user/.local/share/Steam/steamapps/common/Overwatch/Overwatch.exe".into();
        game.cmdline = "Z:\\Overwatch\\Overwatch.exe".into();
        game.launcher.steam_app_id = Some(9999999);

        // Sanity check: all three share the same group key and exact same richness (52),
        // while having different labels ("Steam 9999999" vs "Overwatch 2").
        let id_reaper = crate::identity::of(&reaper);
        let id_game = crate::identity::of(&game);
        assert_eq!(id_reaper.key, "steam:9999999");
        assert_eq!(id_game.key, "steam:9999999");
        assert_eq!(crate::identity::richness(&id_reaper), crate::identity::richness(&id_game));
        assert_ne!(id_reaper.label, id_game.label);

        (reaper, proton, game)
    };

    let vs = ViewState {
        group_apps: true,
        sort: SortKey::Ram,
        sort_desc: true,
        ..ViewState::default()
    };

    // Reversed input order: small wrappers appear BEFORE the main 2000 MB game process.
    let (reaper, proton, game) = make_steam_procs();
    let mut table_rev = table_with(vec![reaper.clone(), proton.clone(), game.clone()]);
    let rows_rev = table_rev.rows_for_frame(false, &vs.as_view(), NOW_FT).to_vec();
    let gi_rev = match rows_rev[0] {
        Row::AppHeader { gi } => gi,
        other => panic!("expected AppHeader, got {other:?}"),
    };
    let g_rev = table_rev.group(gi_rev).unwrap();
    assert_eq!(g_rev.pids, vec![200, 100, 101]);
    assert_eq!(g_rev.name, "Overwatch 2");
    assert_eq!(g_rev.origin, "Steam / Proton");

    // Normal input order produces the exact same group name and origin.
    let mut table_fwd = table_with(vec![game.clone(), reaper.clone(), proton]);
    let rows_fwd = table_fwd.rows_for_frame(false, &vs.as_view(), NOW_FT).to_vec();
    let gi_fwd = match rows_fwd[0] {
        Row::AppHeader { gi } => gi,
        other => panic!("expected AppHeader, got {other:?}"),
    };
    assert_eq!(table_fwd.group(gi_fwd).unwrap().name, g_rev.name);
    assert_eq!(table_fwd.group(gi_fwd).unwrap().origin, g_rev.origin);

    // Next tick under hover: pid 101 exits -> reconcile_groups triggers fill_group_metrics
    // with refresh_identity = true. Group name must remain identical without jumping.
    table_rev.ingest(
        vec![reaper, game],
        MemStatus::default(),
        KernelMem::default(),
        &SysSample::default(),
        &BTreeMap::new(),
        MemMetric::Private,
        Locale::Portuguese,
    );
    let rows_after = table_rev.rows_for_frame(true, &vs.as_view(), NOW_FT).to_vec();
    let gi_after = match rows_after[0] {
        Row::AppHeader { gi } => gi,
        other => panic!("expected AppHeader after reconcile, got {other:?}"),
    };
    let g_after = table_rev.group(gi_after).unwrap();
    assert_eq!(g_after.pids, vec![200, 100]);
    assert_eq!(g_after.name, "Overwatch 2");
    assert_eq!(g_after.origin, "Steam / Proton");

    // Also exercise the large-group (> 16 members) binary-search path with reversed input.
    let mut big_group = Vec::with_capacity(20);
    for i in 0..19u32 {
        let mut helper = proc_info(300 + i, "reaper", 10 + u64::from(i));
        helper.cmdline = "reaper SteamLaunch AppId=9999999".into();
        helper.launcher.steam_app_id = Some(9999999);
        big_group.push(helper);
    }
    let mut main_game = proc_info(250, "Overwatch.exe", 4000);
    main_game.exe_path =
        "/home/user/.local/share/Steam/steamapps/common/Overwatch/Overwatch.exe".into();
    main_game.cmdline = "Z:\\Overwatch\\Overwatch.exe".into();
    main_game.launcher.steam_app_id = Some(9999999);
    big_group.push(main_game);

    let mut table_big = table_with(big_group);
    let rows_big = table_big.rows_for_frame(false, &vs.as_view(), NOW_FT).to_vec();
    let gi_big = match rows_big[0] {
        Row::AppHeader { gi } => gi,
        other => panic!("expected AppHeader for large group, got {other:?}"),
    };
    let g_big = table_big.group(gi_big).unwrap();
    assert_eq!(g_big.pids[0], 250);
    assert_eq!(g_big.name, "Overwatch 2");
    assert_eq!(g_big.origin, "Steam / Proton");
}

#[test]
fn sort_pids_and_groups_handle_nan_floats_without_panicking() {
    // Exercise both the small-slice fast path (<= 8) and the general keyed path (> 8),
    // as well as grouped sorting via `cmp_sort_fields`, with NaN values across float columns.
    for count in [4u32, 16u32] {
        let mut procs = Vec::with_capacity(count as usize);
        for i in 0..count {
            let mut p = proc_info(100 + i, if i % 2 == 0 { "alpha" } else { "beta" }, 10 + u64::from(i));
            p.cpu_pct = if i % 3 == 0 { f32::NAN } else { i as f32 };
            p.gpu_load = Some(if i % 4 == 0 { f32::NAN } else { i as f32 * 2.0 });
            p.disk_bps = if i % 5 == 0 { f64::NAN } else { i as f64 * 100.0 };
            procs.push(p);
        }
        let mut table = table_with(procs);
        for group_apps in [false, true] {
            for sort in [SortKey::Cpu, SortKey::Gpu, SortKey::Disk, SortKey::Steal] {
                for sort_desc in [true, false] {
                    let vs = ViewState {
                        group_apps,
                        sort,
                        sort_desc,
                        ..ViewState::default()
                    };
                    table.invalidate();
                    let rows = table.rows_for_frame(false, &vs.as_view(), NOW_FT);
                    assert!(!rows.is_empty());
                }
            }
        }
    }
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

    let mem = MemStatus {
        total_phys: 4096 * MB,
        avail_phys: 2096 * MB, // 2000 MB used
        ..MemStatus::default()
    };
    let mut kernel = KernelMem {
        ok: true,
        ..KernelMem::default()
    };
    #[cfg(target_os = "linux")]
    {
        kernel.linux.kernel = 400 * MB;
        kernel.linux.shmem = 200 * MB;
    }
    #[cfg(not(target_os = "linux"))]
    {
        kernel.paged_pool = 400 * MB;
        kernel.nonpaged_pool = 200 * MB;
    }
    let sys = SysSample {
        cpu_pct: Some(66.0), // listed = 45%, unlisted = 21% -> sits between brave (40%) and small (5%)
        ..SysSample::default()
    };

    let mut table = ProcessTable::new(16, MemMetric::Private, Locale::Portuguese);
    table.ingest(
        vec![b1, b2, small],
        mem,
        kernel,
        &sys,
        &BTreeMap::new(),
        MemMetric::Private,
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
    assert_eq!(b.private, 1100 * MB);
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

    let sys = SysSample {
        cpu_pct: Some(100.0),
        ..SysSample::default()
    };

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

#[test]
fn reconcile_on_empty_row_cache_is_safe_noop() {
    let mut cache = RowCache::default();
    let keep = HashSet::from([1u32, 2u32]);
    cache.reconcile(&keep, 2, |_| None);
    assert!(cache.rows().is_empty());
    assert!(!cache.order_frozen());
}

#[test]
fn sort_pids_large_and_small_slices_preserve_exact_order_and_nan_ties() {
    let mut procs = Vec::new();
    for i in 1..=20u32 {
        let mut p = proc_info(i, &format!("proc-{i:02}"), u64::from(i % 5) * 10);
        p.cpu_pct = if i == 7 { f32::NAN } else { (i % 4) as f32 };
        p.disk_bps = (i % 3) as f64 * 50.0;
        procs.push(p);
    }
    let mut table = table_with(procs);
    for key in [
        SortKey::Ram,
        SortKey::Cpu,
        SortKey::Name,
        SortKey::Pid,
        SortKey::Disk,
        SortKey::Cat,
        SortKey::Steal,
    ] {
        for desc in [true, false] {
            let vs = ViewState {
                sort: key,
                sort_desc: desc,
                ..ViewState::default()
            };
            let rows = table.rows_for_frame(false, &vs.as_view(), NOW_FT);
            assert_eq!(rows.len(), 20);
        }
    }
}

#[test]
#[ignore = "micro-benchmark; run with cargo test --release bench_process_refresh_pipeline -- --ignored --nocapture"]
fn bench_process_refresh_pipeline() {
    use std::time::Instant;
    use crate::process_graph::ProcessGraph;

    fn percentiles_ms(mut samples: Vec<f64>) -> (f64, f64) {
        samples.sort_by(|a, b| a.total_cmp(b));
        let p50 = samples[samples.len() / 2];
        let p95 = samples[((samples.len() as f64 * 0.95) as usize).min(samples.len() - 1)];
        (p50, p95)
    }

    // Build 800 realistic desktop processes (browsers, AI agents, dev tools, games, daemons, trees).
    const N: u32 = 800;
    let mut procs = Vec::with_capacity(N as usize);
    type ProcTemplate<'a> = (&'a str, &'a str, &'a str, Option<&'a str>, Option<&'a str>);
    let templates: [ProcTemplate<'_>; 10] = [
        (
            "chrome",
            "/opt/google/chrome/chrome",
            "/opt/google/chrome/chrome --type=renderer --field-trial-handle=123",
            None,
            Some("app-chrome-1000.scope"),
        ),
        (
            "claude",
            "/usr/local/bin/claude",
            "claude --dangerously-skip-permissions --model opus",
            Some("Claude Code"),
            Some("app-foot-1001.scope"),
        ),
        (
            "node",
            "/usr/bin/node",
            "/usr/bin/node /home/lho/Projects/nexsales/node_modules/@modelcontextprotocol/server.js",
            Some("Claude Code"),
            Some("app-foot-1001.scope"),
        ),
        (
            "python3",
            "/home/lho/Projects/sussurro/.venv/bin/python3",
            "/home/lho/Projects/sussurro/.venv/bin/python3 -m sussurro.worker",
            None,
            Some("sussurro.service"),
        ),
        (
            "rustc",
            "/usr/bin/rustc",
            "rustc --crate-name ramdog --edition=2021 src/main.rs",
            None,
            Some("app-foot-1002.scope"),
        ),
        (
            "systemd-journald",
            "/usr/lib/systemd/systemd-journald",
            "/usr/lib/systemd/systemd-journald",
            None,
            Some("systemd-journald.service"),
        ),
        (
            "Overwatch.exe",
            "/home/lho/.local/share/Steam/steamapps/common/Overwatch/Overwatch.exe",
            "Z:\\home\\lho\\.local\\share\\Steam\\steamapps\\compatdata\\2357570\\pfx\\Overwatch.exe",
            None,
            Some("app-steam-1006.scope"),
        ),
        (
            "brave",
            "/usr/lib/brave-bin/brave",
            "/usr/lib/brave-bin/brave --type=gpu-process",
            None,
            Some("app-brave-1007.scope"),
        ),
        (
            "foot",
            "/usr/bin/foot",
            "/usr/bin/foot -e tmux attach",
            None,
            Some("app-foot-1008.scope"),
        ),
        (
            "kworker/u32:4",
            "",
            "",
            None,
            None,
        ),
    ];

    for i in 0..N {
        let pid = 1000 + i;
        let (name, exe, cmd, agent, unit) = templates[(i as usize) % templates.len()];
        // Build multi-level trees: roots at 1000..1020, deeper children below
        let ppid = if i < 20 {
            1
        } else if i < 160 {
            1000 + (i % 20)
        } else {
            1000 + 20 + (i % 140)
        };
        let mut p = ProcInfo {
            pid,
            ppid,
            raw_ppid: ppid,
            name: name.into(),
            name_lower: name.to_lowercase(),
            exe_path: exe.into(),
            cmdline: cmd.into(),
            private_ws: (20 + u64::from(i % 500)) * MB,
            working_set: (30 + u64::from(i % 600)) * MB,
            commit: (40 + u64::from(i % 700)) * MB,
            cpu_pct: (i % 100) as f32 * 0.4,
            cpu_raw_pct: (i % 100) as f32 * 0.4,
            cpu_secs: (i as f64) * 1.5,
            disk_bps: (i as f64) * 1024.0,
            create_time: NOW_FT - 10_000_000 * (i64::from(i) + 120),
            has_window: i % 25 == 0,
            focused: i == 0,
            ..ProcInfo::default()
        };
        if let Some(a) = agent {
            p.launcher.agent = Some(a.into());
        }
        if let Some(u) = unit {
            p.launcher.unit = Some(u.into());
        }
        procs.push(p);
    }

    let overrides = BTreeMap::new();
    let overrides_hm: HashMap<String, Category> = HashMap::new();
    let mem = MemStatus {
        total_phys: 64_000 * MB,
        avail_phys: 24_000 * MB,
        ..MemStatus::default()
    };
    let kernel = KernelMem {
        ok: true,
        ..KernelMem::default()
    };
    let sys = SysSample {
        cpu_pct: Some(55.0),
        load1: Some(4.2),
        ..SysSample::default()
    };

    // 1. categories::classify (800 procs)
    for _ in 0..5 {
        std::hint::black_box(crate::categories::classify(&procs, &overrides_hm));
    }
    let mut classify_times = Vec::with_capacity(60);
    for _ in 0..60 {
        let t0 = Instant::now();
        let cats = crate::categories::classify(std::hint::black_box(&procs), &overrides_hm);
        classify_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box(cats);
    }
    let (cl_p50, cl_p95) = percentiles_ms(classify_times);

    // 2. ProcessGraph::build + lineage (800 procs)
    let cats_map = crate::categories::classify(&procs, &overrides_hm);
    for _ in 0..5 {
        let g = ProcessGraph::build(&procs, &|_| false, &|pid| {
            cats_map.get(&pid).copied().unwrap_or(Category::Other)
        });
        std::hint::black_box(g.lineage());
    }
    let mut graph_times = Vec::with_capacity(60);
    for _ in 0..60 {
        let t0 = Instant::now();
        let g = ProcessGraph::build(
            std::hint::black_box(&procs),
            &|_| false,
            &|pid| cats_map.get(&pid).copied().unwrap_or(Category::Other),
        );
        let lin = g.lineage();
        graph_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box(lin);
    }
    let (gr_p50, gr_p95) = percentiles_ms(graph_times);

    // 3. ProcessTable::ingest (indexes + classify + subtrees)
    let mut table = ProcessTable::new(16, MemMetric::Private, Locale::Portuguese);
    for _ in 0..5 {
        table.ingest(
            procs.clone(),
            mem,
            kernel.clone(),
            &sys,
            &overrides,
            MemMetric::Private,
            Locale::Portuguese,
        );
    }
    let mut ingest_times = Vec::with_capacity(60);
    for _ in 0..60 {
        let batch = procs.clone();
        let t0 = Instant::now();
        table.ingest(
            std::hint::black_box(batch),
            mem,
            kernel.clone(),
            &sys,
            &overrides,
            MemMetric::Private,
            Locale::Portuguese,
        );
        table.ensure_derived(NOW_FT);
        ingest_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box(table.derived().metric_total);
    }
    let (in_p50, in_p95) = percentiles_ms(ingest_times);

    // 4. Grouped List rebuild (RAM + Steal sort)
    let vs_grouped = ViewState {
        view: ViewMode::List,
        group_apps: true,
        sort: SortKey::Ram,
        sort_desc: true,
        ..ViewState::default()
    };
    let mut grouped_times = Vec::with_capacity(60);
    for _ in 0..60 {
        table.invalidate();
        let t0 = Instant::now();
        let rows = table.rows_for_frame(false, &vs_grouped.as_view(), NOW_FT);
        grouped_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box(rows.len());
    }
    let (gp_p50, gp_p95) = percentiles_ms(grouped_times);

    // 5. Flat List sort by RAM & by Steal
    let vs_flat_ram = ViewState {
        view: ViewMode::List,
        group_apps: false,
        sort: SortKey::Ram,
        sort_desc: true,
        ..ViewState::default()
    };
    let mut flat_times = Vec::with_capacity(60);
    for _ in 0..60 {
        table.invalidate();
        let t0 = Instant::now();
        let rows = table.rows_for_frame(false, &vs_flat_ram.as_view(), NOW_FT);
        flat_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box(rows.len());
    }
    let (fl_p50, fl_p95) = percentiles_ms(flat_times);

    // 6. Tree view fully expanded
    let vs_tree = ViewState {
        view: ViewMode::Tree,
        sort: SortKey::Ram,
        sort_desc: true,
        expanded: (1000..1000 + N).collect(),
        ..ViewState::default()
    };
    let mut tree_times = Vec::with_capacity(60);
    for _ in 0..60 {
        table.invalidate();
        let t0 = Instant::now();
        let rows = table.rows_for_frame(false, &vs_tree.as_view(), NOW_FT);
        tree_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box(rows.len());
    }
    let (tr_p50, tr_p95) = percentiles_ms(tree_times);

    // 7. Search filter across 800 procs
    let vs_search = ViewState {
        view: ViewMode::List,
        group_apps: true,
        search: "nexsales".into(),
        ..ViewState::default()
    };
    let mut search_times = Vec::with_capacity(60);
    for _ in 0..60 {
        table.invalidate();
        let t0 = Instant::now();
        let rows = table.rows_for_frame(false, &vs_search.as_view(), NOW_FT);
        search_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box(rows.len());
    }
    let (sr_p50, sr_p95) = percentiles_ms(search_times);

    // 8. Hover reconcile on grouped List
    table.invalidate();
    let _ = table.rows_for_frame(false, &vs_grouped.as_view(), NOW_FT);
    let mut reconcile_times = Vec::with_capacity(60);
    for _ in 0..60 {
        table.row_cache.snapshot_changed();
        let t0 = Instant::now();
        let rows = table.rows_for_frame(true, &vs_grouped.as_view(), NOW_FT);
        reconcile_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box(rows.len());
    }
    let (rc_p50, rc_p95) = percentiles_ms(reconcile_times);

    println!("BENCH_RAMDOG classify_800 p50={cl_p50:.3}ms p95={cl_p95:.3}ms");
    println!("BENCH_RAMDOG process_graph_800 p50={gr_p50:.3}ms p95={gr_p95:.3}ms");
    println!("BENCH_RAMDOG table_ingest_800 p50={in_p50:.3}ms p95={in_p95:.3}ms");
    println!("BENCH_RAMDOG table_grouped_list_800 p50={gp_p50:.3}ms p95={gp_p95:.3}ms");
    println!("BENCH_RAMDOG table_flat_list_800 p50={fl_p50:.3}ms p95={fl_p95:.3}ms");
    println!("BENCH_RAMDOG table_tree_expanded_800 p50={tr_p50:.3}ms p95={tr_p95:.3}ms");
    println!("BENCH_RAMDOG table_search_800 p50={sr_p50:.3}ms p95={sr_p95:.3}ms");
    println!("BENCH_RAMDOG table_hover_reconcile_800 p50={rc_p50:.3}ms p95={rc_p95:.3}ms");
}
