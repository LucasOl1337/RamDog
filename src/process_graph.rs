//! Deep module for process-tree indexing, instance grouping, ownership lineage,
//! and human-readable origin/invoker traversal.
//!
//! Built once per snapshot and shared across `App`, `Sweep`, `Heat`, and `Gerenciador`
//! so graph traversal, lineage rules, and origin resolution live in one place.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::categories::{self, Category};
use crate::config::Locale;
use crate::identity::{self, Identity, Kind};
use crate::kit::launcher_label;
use crate::procs::ProcInfo;

/// Thin shell/wrapper intermediates that do not count as the real owning app.
const THIN: &[&str] = &[
    "bash",
    "zsh",
    "fish",
    "sh",
    "dash",
    "sudo",
    "env",
    "nohup",
    "setsid",
    "uwsm-app",
    "systemd-run",
    "script",
    "timeout",
    "npm",
    "npx",
    "pnpm",
    "uv",
];

fn base_name(p: &ProcInfo) -> &str {
    p.name_lower.strip_suffix(".exe").unwrap_or(&p.name_lower)
}

/// PID encoded at the end of a scope unit (`app-maestri\x2dapp-1118925.scope`).
/// uwsm scopes end in an 8-digit random hex suffix and do not match.
fn scope_pid(unit: &str) -> Option<u32> {
    let (_, tail) = unit.strip_suffix(".scope")?.rsplit_once('-')?;
    if tail.is_empty() || tail.len() > 7 || !tail.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    tail.parse().ok()
}

/// Human label of a `.service` unit when the process belongs to a background service.
pub fn is_service(p: &ProcInfo) -> Option<String> {
    let unit = p.launcher.unit.as_deref()?;
    if unit.ends_with(".service") && !unit.starts_with("app-") {
        Some(p.launcher.unit_label().unwrap_or_else(|| unit.to_string()))
    } else {
        None
    }
}

/// Compositor / desktop shell: root of user-launched apps and noise in invoker chains.
pub fn is_desktop_shell(name_lower: &str) -> bool {
    matches!(
        name_lower.strip_suffix(".exe").unwrap_or(name_lower),
        "hyprland"
            | "start-hyprland"
            | "sway"
            | "niri"
            | "river"
            | "gnome-shell"
            | "gnome-session-b"
            | "plasmashell"
            | "kwin_wayland"
            | "kwin_x11"
            | "xfce4-session"
            | "explorer"
            | "finder"
            | "loginwindow"
            | "windowserver"
    )
}

/// Program name for runtime-hosted processes (`node .../chrome-devtools-axi/...`).
pub fn program_label(p: &ProcInfo) -> String {
    fn base(s: &str) -> &str {
        s.rsplit('/').next().unwrap_or(s)
    }
    let exe_str = base(&p.exe_path);
    let exe = if exe_str.is_empty() {
        p.name.as_str()
    } else {
        exe_str
    };
    let runtime = ["node", "bun", "deno", "python", "python3", "java"]
        .iter()
        .any(|r| exe == *r || exe.strip_prefix(r).is_some_and(|rest| rest.starts_with('.')));
    if runtime {
        let script = p
            .cmdline
            .split_whitespace()
            .skip(1)
            .find(|a| !a.starts_with('-'));
        if let Some(script) = script {
            if let Some((_, rest)) = script.rsplit_once("node_modules/") {
                let pkg = if rest.starts_with('@') {
                    let mut parts = rest.splitn(3, '/');
                    match (parts.next(), parts.next()) {
                        (Some(scope), Some(name)) => format!("{scope}/{name}"),
                        (Some(scope), None) => scope.to_string(),
                        _ => rest.to_string(),
                    }
                } else {
                    rest.split('/').next().unwrap_or(rest).to_string()
                };
                return pkg;
            }
            return format!("{exe} {}", base(script));
        }
    }
    exe.to_string()
}

/// Lightweight indexed parent-child view over a process slice, shared by graph,
/// table, origin resolution, and `--gerenciador`.
pub struct ProcessIndex<'a> {
    pub procs: &'a [ProcInfo],
    pub by_pid: HashMap<u32, usize>,
    pub children: HashMap<u32, Vec<u32>>,
}

impl<'a> ProcessIndex<'a> {
    pub fn build(procs: &'a [ProcInfo]) -> Self {
        let mut by_pid: HashMap<u32, usize> = HashMap::with_capacity(procs.len());
        for (i, p) in procs.iter().enumerate() {
            by_pid.insert(p.pid, i);
        }
        let mut children: HashMap<u32, Vec<u32>> = HashMap::with_capacity(procs.len() / 4);
        for p in procs {
            if p.ppid != 0 && p.ppid != p.pid && by_pid.contains_key(&p.ppid) {
                children.entry(p.ppid).or_default().push(p.pid);
            }
        }
        for kids in children.values_mut() {
            kids.sort_unstable();
        }
        Self {
            procs,
            by_pid,
            children,
        }
    }

    #[cfg(test)]
    pub fn proc(&self, pid: u32) -> Option<&'a ProcInfo> {
        self.by_pid.get(&pid).map(|&i| &self.procs[i])
    }

    /// Ancestors of `pid` from root down to its immediate parent (cycle-guarded).
    #[cfg(test)]
    pub fn ancestry(&self, pid: u32) -> Vec<u32> {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        seen.insert(pid);
        let mut cur = self.proc(pid).map(|p| p.ppid).unwrap_or(0);
        let mut guard = 0;
        while cur != 0 && guard < 64 && seen.insert(cur) {
            guard += 1;
            chain.push(cur);
            cur = self.proc(cur).map(|p| p.ppid).unwrap_or(0);
        }
        chain.reverse();
        chain
    }

    /// All descendants of `root` (including `root`), cycle-guarded.
    #[cfg(test)]
    pub fn descendants(&self, root: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) {
                continue;
            }
            out.push(pid);
            if let Some(kids) = self.children.get(&pid) {
                stack.extend(kids.iter().copied());
            }
        }
        out
    }

    /// BFS subtree collection starting at `root`, skipping any PIDs for which `skip(pid)` is true
    /// or that are already present in `claimed` (marking newly collected PIDs in `claimed`).
    pub fn collect_subtree_bfs(
        &self,
        root: u32,
        claimed: &mut HashSet<u32>,
        skip: impl Fn(u32) -> bool,
    ) -> Vec<u32> {
        let mut members = vec![root];
        claimed.insert(root);
        let mut queue = VecDeque::from([root]);
        let mut guard = 0;
        while let Some(x) = queue.pop_front() {
            guard += 1;
            if guard > 100_000 {
                break;
            }
            for &k in self.children.get(&x).map(Vec::as_slice).unwrap_or(&[]) {
                if skip(k) || !claimed.insert(k) {
                    continue;
                }
                members.push(k);
                queue.push_back(k);
            }
        }
        members
    }
}

/// One logical running instance: a root process folded with descendants sharing its identity.
pub struct Instance {
    pub root: usize,
    pub members: Vec<usize>,
    pub kind: Kind,
    pub label: String,
    pub protected: bool,
    pub thin: bool,
    /// Child instance indices inside `ProcessGraph::insts`.
    pub kids: Vec<usize>,
    pub parent: Option<usize>,
    pub window: bool,
    /// Lifetime CPU across all members in seconds.
    pub cpu_secs: f64,
}

/// Ownership of an instance looking upward along the process tree and systemd cgroups.
#[derive(Clone, Debug, PartialEq)]
pub enum Owner {
    /// System process, RamDog itself, or user-locked.
    Protected,
    /// Main process of a `.service` unit: raw unit name and display label.
    Service { unit: String, label: String },
    /// Opener already exited: only thin shells and systemd/init remain above it.
    Detached,
    /// Parented to systemd because the desktop session opened it (Hyprland, autostart).
    Session,
    /// Has a live owning app/terminal/agent above it.
    Owned(Option<String>),
}

/// Ownership summary of one instance for `Heat` and other monitors.
#[derive(Clone, Debug)]
pub struct Lineage {
    pub pid: u32,
    pub create_time: i64,
    pub label: String,
    pub kind: Kind,
    pub owner: Owner,
    /// At least one member owns a mapped window.
    pub window: bool,
    /// Root is a live coding-agent CLI (Claude, Codex, jcode…), not a leftover.
    pub agent_cli: bool,
    pub members: Vec<u32>,
    /// Instance plus all non-protected descendants below it.
    pub kill: Vec<u32>,
    /// Lifetime CPU across members in seconds.
    pub cpu_secs: f64,
}

/// Single-pass process graph combining parent-child index, identities, instances,
/// and unit ownership. Built once per snapshot and consumed by `Sweep`, `Heat`, and `App`.
pub struct ProcessGraph<'a> {
    pub index: ProcessIndex<'a>,
    pub ids: Vec<Identity>,
    pub insts: Vec<Instance>,
    pub inst_of: Vec<usize>,
    /// Oldest live process per systemd unit (the main process of that unit).
    unit_main: HashMap<&'a str, usize>,
}

impl<'a> ProcessGraph<'a> {
    pub fn build(
        procs: &'a [ProcInfo],
        locked: &dyn Fn(&ProcInfo) -> bool,
        cat: &dyn Fn(u32) -> Category,
    ) -> Self {
        let index = ProcessIndex::build(procs);
        let ids: Vec<Identity> = procs.iter().map(identity::of).collect();

        // Climb while parent shares the same identity key (memoized per process index).
        let mut root_cache: Vec<usize> = vec![usize::MAX; procs.len()];
        let mut path_buf: Vec<usize> = Vec::with_capacity(16);
        let mut inst_of: Vec<usize> = vec![usize::MAX; procs.len()];
        let mut insts: Vec<Instance> = Vec::with_capacity(procs.len() / 2);
        let mut by_root: HashMap<usize, usize> = HashMap::with_capacity(procs.len() / 2);
        for i in 0..procs.len() {
            let r = if root_cache[i] != usize::MAX {
                root_cache[i]
            } else {
                path_buf.clear();
                let mut cur = i;
                for _ in 0..64 {
                    if root_cache[cur] != usize::MAX {
                        cur = root_cache[cur];
                        break;
                    }
                    path_buf.push(cur);
                    let Some(&pi) = index.by_pid.get(&procs[cur].ppid) else {
                        break;
                    };
                    if procs[cur].ppid == 0 || ids[pi].key != ids[cur].key {
                        break;
                    }
                    cur = pi;
                }
                for &node in &path_buf {
                    root_cache[node] = cur;
                }
                cur
            };
            let n = *by_root.entry(r).or_insert_with(|| {
                let rp = &procs[r];
                insts.push(Instance {
                    root: r,
                    members: Vec::new(),
                    kind: ids[r].kind,
                    label: ids[r].label.clone(),
                    protected: rp.pid <= 2 || cat(rp.pid) == Category::System,
                    thin: THIN.contains(&base_name(rp)),
                    kids: Vec::new(),
                    parent: None,
                    window: false,
                    cpu_secs: 0.0,
                });
                insts.len() - 1
            });
            inst_of[i] = n;
            let p = &procs[i];
            let it = &mut insts[n];
            it.members.push(i);
            it.protected |= locked(p);
            it.window |= p.has_window;
            it.cpu_secs += p.cpu_secs;
        }
        for n in 0..insts.len() {
            let rp = &procs[insts[n].root];
            if let Some(&pi) = index.by_pid.get(&rp.ppid).filter(|_| rp.ppid != 0) {
                let parent = inst_of[pi];
                if parent != n {
                    insts[n].parent = Some(parent);
                    insts[parent].kids.push(n);
                }
            }
        }
        let mut unit_main: HashMap<&str, usize> = HashMap::new();
        for (i, p) in procs.iter().enumerate() {
            let Some(unit) = p.launcher.unit.as_deref() else {
                continue;
            };
            let e = unit_main.entry(unit).or_insert(i);
            let cur = &procs[*e];
            if (p.create_time, p.pid) < (cur.create_time, cur.pid) {
                *e = i;
            }
        }
        Self {
            index,
            ids,
            insts,
            inst_of,
            unit_main,
        }
    }

    pub fn procs(&self) -> &'a [ProcInfo] {
        self.index.procs
    }

    /// `.service` unit label when instance `n` is the main process of that unit.
    pub fn service_main(&self, n: usize) -> Option<String> {
        let i = self.insts[n].root;
        let rp = &self.index.procs[i];
        let unit = rp.launcher.unit.as_deref()?;
        if self.unit_main.get(unit) != Some(&i) {
            return None;
        }
        is_service(rp)
    }

    /// First non-thin, non-protected parent instance above `n`.
    pub fn real_parent(&self, n: usize) -> Option<usize> {
        let mut cur = self.insts[n].parent;
        for _ in 0..32 {
            let c = cur?;
            if self.insts[c].protected {
                return None;
            }
            if !self.insts[c].thin {
                return Some(c);
            }
            cur = self.insts[c].parent;
        }
        None
    }

    /// First non-thin parent instance above `n` (protected or not).
    pub fn opener(&self, n: usize) -> Option<usize> {
        let mut cur = self.insts[n].parent;
        for _ in 0..32 {
            let c = cur?;
            if self.insts[c].protected || !self.insts[c].thin {
                return Some(c);
            }
            cur = self.insts[c].parent;
        }
        None
    }

    /// Climbing through thin shells reaches init or systemd: original opener exited.
    pub fn detached(&self, n: usize) -> bool {
        let mut cur = self.insts[n].parent;
        for _ in 0..32 {
            let Some(c) = cur else { return true };
            let r = &self.index.procs[self.insts[c].root];
            if r.pid == 1 || base_name(r) == "systemd" {
                return true;
            }
            if self.insts[c].protected || !self.insts[c].thin {
                return false;
            }
            cur = self.insts[c].parent;
        }
        false
    }

    /// True when this instance is the app for which its desktop scope/autostart unit was created.
    pub fn session_app(&self, n: usize) -> bool {
        let it = &self.insts[n];
        let Some(unit) = self.index.procs[it.root].launcher.unit.as_deref() else {
            return false;
        };
        if let Some(&i) = scope_pid(unit).and_then(|pid| self.index.by_pid.get(&pid)) {
            return self.inst_of[i] == n;
        }
        self.unit_main
            .get(unit)
            .is_some_and(|&i| self.inst_of[i] == n)
    }

    /// Detached and NOT the session app of its unit: a real leftover.
    pub fn left_behind(&self, n: usize) -> bool {
        self.detached(n) && !self.session_app(n)
    }

    /// Process indices of instance `n` and all non-protected descendant instances below it.
    pub fn subtree(&self, n: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack = vec![n];
        let mut guard = 0;
        while let Some(c) = stack.pop() {
            guard += 1;
            if guard > 4096 {
                break;
            }
            if self.insts[c].protected {
                continue;
            }
            out.extend(self.insts[c].members.iter().copied());
            stack.extend(self.insts[c].kids.iter().copied());
        }
        out
    }

    fn subtree_pids(&self, n: usize, stack: &mut Vec<usize>) -> Vec<u32> {
        let procs = self.index.procs;
        let mut out = Vec::with_capacity(self.insts[n].members.len());
        stack.clear();
        stack.push(n);
        let mut guard = 0;
        while let Some(c) = stack.pop() {
            guard += 1;
            if guard > 4096 {
                break;
            }
            if self.insts[c].protected {
                continue;
            }
            out.extend(self.insts[c].members.iter().map(|&i| procs[i].pid));
            stack.extend(self.insts[c].kids.iter().copied());
        }
        out
    }

    /// Compute ownership lineage for every instance in the graph.
    pub fn lineage(&self) -> Vec<Lineage> {
        let procs = self.index.procs;
        let mut stack = Vec::with_capacity(32);
        let mut out = Vec::with_capacity(self.insts.len());
        for (n, it) in self.insts.iter().enumerate() {
            let rp = &procs[it.root];
            let owner = if it.protected {
                Owner::Protected
            } else if let Some(label) = self.service_main(n) {
                Owner::Service {
                    unit: rp.launcher.unit.clone().unwrap_or_default(),
                    label,
                }
            } else if self.detached(n) {
                if !self.session_app(n) {
                    Owner::Detached
                } else {
                    Owner::Session
                }
            } else {
                Owner::Owned(self.opener(n).map(|c| self.insts[c].label.clone()))
            };
            out.push(Lineage {
                pid: rp.pid,
                create_time: rp.create_time,
                label: it.label.clone(),
                kind: it.kind,
                owner,
                window: it.window,
                agent_cli: identity::is_agent_cli(rp),
                members: it.members.iter().map(|&i| procs[i].pid).collect(),
                kill: self.subtree_pids(n, &mut stack),
                cpu_secs: it.cpu_secs,
            });
        }
        out
    }
}

/// Convenience helper for standalone tests that only need `lineage`.
#[cfg(test)]
pub fn lineage(
    procs: &[ProcInfo],
    locked: &dyn Fn(&ProcInfo) -> bool,
    cat: &dyn Fn(u32) -> Category,
) -> Vec<Lineage> {
    ProcessGraph::build(procs, locked, cat).lineage()
}

/// Resolved origin badge/tooltip for the details panel and table subtitle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginInfo {
    pub label: String,
    pub target_pid: Option<u32>,
    pub tip: String,
    pub via_env: bool,
}

/// Resolve the origin label for `p` using live parent chains, inherited launcher env, and cgroups.
pub fn origin_label<'a>(
    lookup: &dyn Fn(u32) -> Option<&'a ProcInfo>,
    p: &ProcInfo,
    locale: Locale,
) -> OriginInfo {
    let id = identity::of(p);
    if matches!(id.kind, Kind::Game | Kind::Project | Kind::Emulator) {
        if let Some(origin) = id.origin {
            let origin = launcher_label(origin, locale);
            let mut tip = origin.clone();
            if let Some(title) = &p.window_title {
                tip.push_str(&format!("\n{}: {title}", locale.text("janela", "window")));
            }
            return OriginInfo {
                label: origin,
                target_pid: None,
                tip,
                via_env: true,
            };
        }
    }
    let l = &p.launcher;
    let unit = l.unit_label().map(|u| launcher_label(u, locale));
    let mut cur = p.ppid;
    let mut chain: Vec<String> = Vec::new();
    let mut guard = 0;
    while cur != 0 && guard < 64 {
        guard += 1;
        let Some(a) = lookup(cur) else { break };
        if a.name_lower == "systemd" || a.pid == 1 {
            break;
        }
        chain.push(format!("{} ({})", a.name, a.pid));
        if !categories::is_generic_host(&a.name_lower) {
            let mut tip = if chain.len() > 1 {
                format!(
                    "{}\n{}",
                    chain.iter().rev().cloned().collect::<Vec<_>>().join(" › "),
                    locale.text("clique para selecionar", "click to select")
                )
            } else {
                format!(
                    "PID {} — {}",
                    a.pid,
                    locale.text("clique para selecionar o pai", "click to select the parent")
                )
            };
            let mut label = a.name.clone();
            let redundant = |u: &str| {
                let (u, n) = (
                    u.to_lowercase(),
                    a.name_lower.trim_end_matches(": server").to_string(),
                );
                u.starts_with("desktop") || u.contains(&n) || n.contains(&u)
            };
            if let Some(u) = unit.as_deref().filter(|u| !redundant(u)) {
                label = format!("{label} · {u}");
            }
            if let Some(raw) = &l.unit {
                tip.push_str(&format!("\n{}: {raw}", locale.text("unidade", "unit")));
            }
            return OriginInfo {
                label,
                target_pid: Some(a.pid),
                tip,
                via_env: false,
            };
        }
        cur = a.ppid;
    }
    if !l.short().is_empty() {
        let mut tip = if l.agent.is_some() || l.host.is_some() {
            locale
                .text(
                    "Deduzido das variáveis de ambiente herdadas",
                    "Inferred from inherited environment variables",
                )
                .to_string()
        } else {
            locale
                .text(
                    "Deduzido da unidade do systemd (cgroup) que contém o processo",
                    "Inferred from the systemd unit (cgroup) containing the process",
                )
                .to_string()
        };
        if let Some(raw) = &l.unit {
            tip.push_str(&format!("\n{}: {raw}", locale.text("unidade", "unit")));
        }
        if let Some(sid) = &l.session {
            tip.push_str(&format!(" · {} {sid}", locale.text("sessão", "session")));
        }
        if let Some(apid) = l.agent_pid.filter(|x| lookup(*x).is_some()) {
            let an = lookup(apid).map(|a| a.name.clone()).unwrap_or_default();
            tip.push_str(&format!(
                "\n{an} (PID {apid}) — {}",
                locale.text("clique para selecionar", "click to select")
            ));
            return OriginInfo {
                label: format!("{} · {an}", l.agent.clone().unwrap_or_default()),
                target_pid: Some(apid),
                tip,
                via_env: true,
            };
        }
        if !chain.is_empty() {
            tip.push_str(&format!(
                "\n{}: {}",
                locale.text("cadeia", "chain"),
                chain.iter().rev().cloned().collect::<Vec<_>>().join(" › ")
            ));
        } else if p.raw_ppid != 0 {
            tip.push_str(&format!(
                "\n{} (PID {})",
                locale.text("pai já encerrado", "parent exited"),
                p.raw_ppid
            ));
        }
        return OriginInfo {
            label: launcher_label(l.short(), locale),
            target_pid: None,
            tip,
            via_env: true,
        };
    }
    if let Some(pp) = lookup(p.ppid) {
        return OriginInfo {
            label: pp.name.clone(),
            target_pid: Some(pp.pid),
            tip: format!(
                "PID {} — {}",
                pp.pid,
                locale.text("clique para selecionar o pai", "click to select the parent")
            ),
            via_env: false,
        };
    }
    if p.raw_ppid != 0 {
        OriginInfo {
            label: format!(
                "(pid {} {})",
                p.raw_ppid,
                locale.text("encerrado", "exited")
            ),
            target_pid: None,
            tip: String::new(),
            via_env: false,
        }
    } else {
        OriginInfo {
            label: "–".into(),
            target_pid: None,
            tip: String::new(),
            via_env: false,
        }
    }
}

/// Resolved "Who opened" column cell text, tooltip, and click target PID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvokerInfo {
    pub label: String,
    pub tip: String,
    pub target_pid: Option<u32>,
}

/// Resolve the "Who opened" chain from root to immediate parent for `p`.
pub fn invoker_of<'a>(
    lookup: &dyn Fn(u32) -> Option<&'a ProcInfo>,
    seen_names: &HashMap<u32, String>,
    p: &ProcInfo,
    locale: Locale,
) -> InvokerInfo {
    let mut chain: Vec<(String, u32)> = Vec::new();
    let mut cur = p.ppid;
    let mut guard = 0;
    let mut from_desktop = false;
    while cur != 0 && guard < 64 {
        guard += 1;
        let Some(a) = lookup(cur) else { break };
        if a.pid == 1 || a.name_lower == "systemd" {
            break;
        }
        if is_desktop_shell(&a.name_lower) {
            from_desktop = true;
            break;
        }
        chain.push((a.name.clone(), a.pid));
        cur = a.ppid;
    }
    chain.reverse();
    let target_pid = chain.last().map(|(_, pid)| *pid);
    let mut names: Vec<String> = Vec::new();
    for (n, _) in &chain {
        if names.last() != Some(n) {
            names.push(n.clone());
        }
    }
    let l = &p.launcher;
    let mut tip = String::new();
    let known = |what: &str| {
        let w = what.to_lowercase();
        let head = w
            .split(|c: char| !c.is_alphanumeric())
            .next()
            .unwrap_or("")
            .to_string();
        let hit = |n: &str| {
            let n = n.to_lowercase();
            n == w || (head.len() >= 4 && (n.contains(&head) || head.contains(&n)))
        };
        hit(&p.name) || names.iter().any(|n| hit(n))
    };
    let mut prefix: Vec<String> = Vec::new();
    if let Some(u) = l.unit_label().map(|u| launcher_label(u, locale)) {
        let desktop = u.to_lowercase().starts_with("desktop");
        if (!desktop || names.is_empty()) && !known(&u) {
            prefix.push(u);
        }
    }
    if let Some(a) = l.agent.as_deref().filter(|a| !known(a)) {
        prefix.push(a.to_string());
    }
    if let Some(h) = l.host.as_deref().filter(|h| !known(h)) {
        prefix.push(h.to_string());
    }
    let mut parts = prefix;
    if names.len() > 4 {
        parts.push("…".into());
        parts.extend(names[names.len() - 4..].iter().cloned());
    } else {
        parts.extend(names.iter().cloned());
    }
    let label = if parts.is_empty() {
        if from_desktop {
            "desktop".to_string()
        } else if p.raw_ppid == 1 || lookup(p.raw_ppid).is_some_and(|a| a.name_lower == "systemd") {
            locale
                .text("sistema (systemd)", "system (systemd)")
                .to_string()
        } else if p.raw_ppid != 0 {
            match seen_names.get(&p.raw_ppid) {
                Some(n) if locale == Locale::Portuguese => format!("{n} (já saiu)"),
                Some(n) => format!("{n} (exited)"),
                None if locale == Locale::Portuguese => format!("pai {} (já saiu)", p.raw_ppid),
                None => format!("parent {} (exited)", p.raw_ppid),
            }
        } else {
            "–".to_string()
        }
    } else {
        parts.join(" › ")
    };
    if !chain.is_empty() {
        tip.push_str(locale.text(
            "Quem chamou quem, da raiz até este processo:\n",
            "Who launched whom, from the root to this process:\n",
        ));
        for (n, pid) in &chain {
            tip.push_str(&format!("  {n} ({pid})\n"));
        }
        tip.push_str(&format!(
            "  {} ({})\n{}",
            p.name,
            p.pid,
            locale.text("clique: selecionar o pai", "click: select the parent")
        ));
    } else if p.raw_ppid > 1 {
        if locale == Locale::Portuguese {
            tip.push_str(&format!(
                "O pai (PID {}) já saiu; a cadeia acima dele não dá para reconstruir.",
                p.raw_ppid
            ));
        } else {
            tip.push_str(&format!(
                "The parent (PID {}) has exited; its ancestry cannot be reconstructed.",
                p.raw_ppid
            ));
        }
    }
    if let Some(raw) = &l.unit {
        tip.push_str(&format!("\n{}: {raw}", locale.text("unidade", "unit")));
    }
    if let Some(a) = &l.agent {
        tip.push_str(&format!("\n{}: {a}", locale.text("agente", "agent")));
        if let Some(sid) = &l.session {
            tip.push_str(&format!(" ({} {sid})", locale.text("sessão", "session")));
        }
    }
    if let Some(cwd) = &l.init_cwd {
        tip.push_str(&format!("\n{}: {cwd}", locale.text("projeto", "project")));
    }
    let cmd = if p.cmdline.is_empty() {
        p.exe_path.as_str()
    } else {
        p.cmdline.as_str()
    };
    if !cmd.is_empty() {
        let short: String = cmd.chars().take(400).collect();
        tip.push_str(&format!(
            "\n\n{}: {short}{}",
            locale.text("comando", "command"),
            if cmd.chars().count() > 400 { "…" } else { "" }
        ));
    }
    InvokerInfo {
        label,
        tip: tip.trim_start_matches('\n').to_string(),
        target_pid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procs::Launcher;

    fn mk(pid: u32, ppid: u32, name: &str) -> ProcInfo {
        ProcInfo {
            pid,
            ppid,
            raw_ppid: ppid,
            name: name.into(),
            name_lower: name.to_lowercase(),
            exe_path: format!("/usr/bin/{name}"),
            ..Default::default()
        }
    }

    #[test]
    fn origin_skips_generic_shells_and_annotates_systemd_unit() {
        let mut child = mk(30, 20, "python3");
        child.launcher.unit = Some("hermes-gateway.service".into());
        let procs = vec![mk(10, 1, "devin"), mk(20, 10, "bash"), child];
        let idx = ProcessIndex::build(&procs);

        let origin = origin_label(&|pid| idx.proc(pid), &procs[2], Locale::English);
        assert_eq!(origin.label, "devin · Hermes (gateway)");
        assert_eq!(origin.target_pid, Some(10));
        assert!(!origin.via_env);
        assert!(origin.tip.contains("devin (10) › bash (20)"));
        assert!(origin.tip.contains("unit: hermes-gateway.service"));
    }

    #[test]
    fn origin_falls_back_to_inherited_agent_and_links_live_agent_pid() {
        let mut worker = mk(50, 40, "node");
        worker.launcher = Launcher {
            agent: Some("Claude Code".into()),
            agent_pid: Some(15),
            session: Some("abc123".into()),
            ..Default::default()
        };
        let procs = vec![mk(15, 1, "claude"), mk(40, 1, "bash"), worker];
        let idx = ProcessIndex::build(&procs);

        let origin = origin_label(&|pid| idx.proc(pid), &procs[2], Locale::English);
        assert_eq!(origin.label, "Claude Code · claude");
        assert_eq!(origin.target_pid, Some(15));
        assert!(origin.via_env);
        assert!(origin.tip.contains("session abc123"));
    }

    #[test]
    fn invoker_strips_desktop_shell_collapses_repeats_and_uses_seen_names() {
        let procs = vec![
            mk(10, 1, "Hyprland"),
            mk(20, 10, "foot"),
            mk(30, 20, "chromium"),
            mk(40, 30, "chromium"),
            mk(50, 40, "worker"),
        ];
        let idx = ProcessIndex::build(&procs);
        let seen = HashMap::new();

        let inv = invoker_of(&|pid| idx.proc(pid), &seen, &procs[4], Locale::English);
        assert_eq!(inv.label, "foot › chromium");
        assert_eq!(inv.target_pid, Some(40));

        // Direct child of desktop compositor gets "desktop".
        let direct = invoker_of(&|pid| idx.proc(pid), &seen, &procs[1], Locale::English);
        assert_eq!(direct.label, "desktop");

        // Orphaned process whose parent exited names the previously seen parent.
        let mut orphan = mk(99, 0, "node");
        orphan.raw_ppid = 777;
        let seen = HashMap::from([(777, "claude".to_string())]);
        let orph_inv = invoker_of(&|pid| idx.proc(pid), &seen, &orphan, Locale::English);
        assert_eq!(orph_inv.label, "claude (exited)");
        assert_eq!(orph_inv.target_pid, None);
    }

    #[test]
    fn process_index_ancestry_and_descendants_are_cycle_safe() {
        let mut a = mk(10, 20, "a");
        let mut b = mk(20, 10, "b");
        a.ppid = 20;
        b.ppid = 10;
        let procs = vec![a, b, mk(30, 20, "c")];
        let idx = ProcessIndex::build(&procs);

        assert_eq!(idx.ancestry(30), vec![10, 20]);
        let mut desc = idx.descendants(10);
        desc.sort_unstable();
        assert_eq!(desc, vec![10, 20, 30]);
    }
}
