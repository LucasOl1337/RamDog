//! Unified process protection policy, identity-verified termination, zombie reaping /
//! settlement, and graceful-to-forced close tracking.
//!
//! All user-initiated kills, addon kills, zombie parent kills, and `Gerenciador` close /
//! force-quit actions flow through this module so lock checks, recycled-PID guards, and
//! zombie settlement rules live in one place and are tested deterministically through
//! `ProcessOs`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::categories;
use crate::config::Locale;
use crate::identity;
use crate::kit::fmt_bytes;
use crate::procs::{self, KillOutcome, ProcInfo};

/// Grace period between polite termination (`SIGTERM`) and forced kill (`SIGKILL`).
const TERM_GRACE: Duration = Duration::from_millis(150);
/// Settlement polls after `SIGKILL` / `SIGCHLD` (10 × 40 ms = 400 ms).
const SETTLE_POLLS: usize = 10;
const SETTLE_STEP: Duration = Duration::from_millis(40);
/// How long `Gerenciador` waits for an app to close politely before offering Force Quit.
pub const CLOSE_GRACE: Duration = Duration::from_secs(5);

// ---------- protection policy ----------

/// Single source of truth for process protection across `App`, `Gerenciador`, `Clean`,
/// `Sweep`, and `Heat`.
#[derive(Clone, Copy)]
pub struct ProtectionPolicy<'a> {
    locked: &'a BTreeSet<String>,
    me: u32,
}

impl<'a> ProtectionPolicy<'a> {
    pub fn new(locked: &'a BTreeSet<String>) -> Self {
        Self {
            locked,
            me: std::process::id(),
        }
    }

    pub fn with_self_pid(locked: &'a BTreeSet<String>, me: u32) -> Self {
        Self { locked, me }
    }

    pub fn is_critical(name_lower: &str, pid: u32) -> bool {
        categories::is_critical(name_lower, pid)
    }

    pub fn is_locked_name(&self, name_lower: &str, pid: u32) -> bool {
        Self::is_critical(name_lower, pid) || self.locked.contains(name_lower) || pid == self.me
    }

    pub fn is_locked(&self, p: &ProcInfo) -> bool {
        self.is_locked_name(&p.name_lower, p.pid)
    }

    /// Session and desktop plumbing: portals, D-Bus, audio, input methods, bars,
    /// authenticators, and display servers. Used by `Gerenciador` (to place them in System
    /// rather than Background) and by `Heat` (never auto-killed even when orphaned under
    /// systemd).
    pub fn is_session_plumbing(p: &ProcInfo) -> bool {
        let base = exe_base(p);
        Self::is_session_plumbing_name(&base) || Self::is_session_plumbing_name(&p.name_lower)
    }

    pub fn is_session_plumbing_name(base: &str) -> bool {
        base.starts_with("xdg-")
            || base.starts_with("gvfs")
            || base.starts_with("at-spi")
            || base.starts_with("dbus")
            || base.starts_with("systemd")
            || base.starts_with("pipewire")
            || base.starts_with("localsearch")
            || base.starts_with("tracker")
            || matches!(
                base,
                "wireplumber"
                    | "gnome-keyring-daemon"
                    | "dconf-service"
                    | "fcitx5"
                    | "ibus-daemon"
                    | "uwsm"
                    | "hyprland"
                    | "xwayland"
                    | "waybar"
                    | "quickshell"
                    | "qs"
                    | "hyprpaper"
                    | "hyprmoncfgd"
                    | "hypridle"
                    | "hyprsunset"
                    | "hyprpolkitagent"
                    | "polkit-gnome-authentication-agent-1"
                    | "mako"
                    | "swayosd-server"
                    | "elephant"
                    | "walker"
                    | "upowerd"
                    | "sddm"
                    | "sddm-helper"
                    | "login"
                    | "sshd"
                    | "(sd-pam)"
            )
    }

    /// Protected from automatic background termination (e.g. `Heat` auto-kill): includes
    /// desktop session plumbing plus RamDog itself.
    pub fn is_auto_kill_protected_name(name_lower: &str) -> bool {
        name_lower == "ramdog" || Self::is_session_plumbing_name(name_lower)
    }
}

fn exe_base(p: &ProcInfo) -> String {
    std::path::Path::new(&p.exe_path)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_lowercase)
        .unwrap_or_else(|| p.name_lower.clone())
}

// ---------- OS port ----------

/// Narrow port isolating OS signaling, identity verification, live kernel state reads,
/// and grace-period sleeps. Production code uses `OsProcessControl`; tests use an
/// in-memory adapter.
pub trait ProcessOs {
    fn pid_matches(&self, pid: u32, expected_create_time: i64) -> bool;
    fn live_state(&self, pid: u32) -> Option<(char, u32)>;
    fn comm_of(&self, pid: u32) -> Option<String>;
    fn terminate(&self, pid: u32) -> KillOutcome;
    fn kill(&self, pid: u32) -> KillOutcome;
    fn nudge_parent(&self, ppid: u32) -> KillOutcome;
    fn sleep(&self, dur: Duration);
}

#[derive(Default, Clone, Copy)]
pub struct OsProcessControl;

impl ProcessOs for OsProcessControl {
    fn pid_matches(&self, pid: u32, expected_create_time: i64) -> bool {
        procs::pid_matches(pid, expected_create_time)
    }

    fn live_state(&self, pid: u32) -> Option<(char, u32)> {
        procs::live_state(pid)
    }

    fn comm_of(&self, pid: u32) -> Option<String> {
        procs::comm_of(pid)
    }

    fn terminate(&self, pid: u32) -> KillOutcome {
        procs::terminate(pid)
    }

    fn kill(&self, pid: u32) -> KillOutcome {
        procs::kill(pid)
    }

    fn nudge_parent(&self, ppid: u32) -> KillOutcome {
        procs::nudge_parent(ppid)
    }

    fn sleep(&self, dur: Duration) {
        std::thread::sleep(dur);
    }
}

// ---------- feedback & reports ----------

/// Result of a user-facing termination or zombie-reaping action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionFeedback {
    pub message: String,
    pub is_error: bool,
    pub refresh_snapshot: bool,
    pub select_pid: Option<u32>,
}

impl ActionFeedback {
    fn ok(message: String, refresh_snapshot: bool) -> Self {
        Self {
            message,
            is_error: false,
            refresh_snapshot,
            select_pid: None,
        }
    }

    fn err(message: String, refresh_snapshot: bool) -> Self {
        Self {
            message,
            is_error: true,
            refresh_snapshot,
            select_pid: None,
        }
    }
}

/// Structured outcome of a batch termination run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KillReport {
    pub terminated: usize,
    pub already_gone: usize,
    pub reaped_zombies: usize,
    pub skipped_locked: usize,
    pub freed_bytes: u64,
    pub held_zombies: Vec<(u32, String, u32)>,
    pub errors: Vec<String>,
}

/// A live zombie process and its actionable parent (when the parent is alive, > PID 1,
/// and not protected by `ProtectionPolicy`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZombieEntry {
    pub pid: u32,
    pub name: String,
    pub parent: Option<(u32, String)>,
}

// ---------- name & zombie inspection ----------

/// Best human-readable name for a PID: snapshot identity -> live kernel comm -> historical
/// seen name -> `"PID <n>"`.
pub fn name_for<'a>(
    os: &dyn ProcessOs,
    pid: u32,
    lookup_proc: &dyn Fn(u32) -> Option<&'a ProcInfo>,
    seen_names: &HashMap<u32, String>,
) -> String {
    if let Some(p) = lookup_proc(pid) {
        return identity::of(p).label;
    }
    if let Some(n) = os.comm_of(pid) {
        return n;
    }
    seen_names
        .get(&pid)
        .cloned()
        .unwrap_or_else(|| format!("PID {pid}"))
}

/// Live parent holding a zombie `(name, ppid)`, or `None` when the zombie exited or was
/// reparented to init (`ppid <= 1`). Reads live kernel state so reparenting is reflected.
pub fn zombie_holder<'a>(
    os: &dyn ProcessOs,
    pid: u32,
    sampled_ppid: u32,
    lookup_proc: &dyn Fn(u32) -> Option<&'a ProcInfo>,
    seen_names: &HashMap<u32, String>,
) -> Option<(String, u32)> {
    let ppid = match os.live_state(pid) {
        Some(('Z', ppid)) => ppid,
        _ => return None,
    };
    let ppid = if ppid != 0 { ppid } else { sampled_ppid };
    if ppid <= 1 {
        return None;
    }
    Some((name_for(os, ppid, lookup_proc, seen_names), ppid))
}

/// Live zombies from a snapshot, resolving each zombie's real current parent via `os`
/// (falling back to the sampled parent when live state is unavailable) and respecting
/// `ProtectionPolicy`.
pub fn list_zombies(
    os: &dyn ProcessOs,
    procs: &[ProcInfo],
    policy: &ProtectionPolicy<'_>,
) -> Vec<ZombieEntry> {
    let by_pid: HashMap<u32, &ProcInfo> = procs.iter().map(|p| (p.pid, p)).collect();
    procs
        .iter()
        .filter(|p| p.kernel_state == Some('Z') && p.pid > 2)
        .filter_map(|p| {
            let live_ppid = match os.live_state(p.pid) {
                Some(('Z', ppid)) => Some(ppid),
                Some(_) => return None, // no longer a zombie
                None => {
                    // On non-Linux (no live_state), fall back to snapshot ppid.
                    #[cfg(target_os = "linux")]
                    {
                        return None;
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        Some(if p.ppid != 0 { p.ppid } else { p.raw_ppid })
                    }
                }
            };
            let sampled_ppid = if p.ppid != 0 { p.ppid } else { p.raw_ppid };
            let ppid = match live_ppid {
                Some(0) | None => sampled_ppid,
                Some(n) => n,
            };
            let parent = if ppid <= 1 {
                None
            } else if let Some(pp) = by_pid.get(&ppid) {
                (!policy.is_locked(pp)).then(|| (pp.pid, identity::of(pp).label))
            } else {
                let comm = os.comm_of(ppid).unwrap_or_else(|| format!("PID {ppid}"));
                (!policy.is_locked_name(&comm.to_lowercase(), ppid)).then_some((ppid, comm))
            };
            Some(ZombieEntry {
                pid: p.pid,
                name: p.name.clone(),
                parent,
            })
        })
        .collect()
}

// ---------- termination & zombie reaping ----------

/// Terminate a single process (or its subtree when `tree == true`), routing zombies to
/// `reap_zombie` and enforcing `ProtectionPolicy`.
#[allow(clippy::too_many_arguments)]
pub fn kill_single_or_tree<'a>(
    os: &dyn ProcessOs,
    policy: &ProtectionPolicy<'_>,
    pid: u32,
    tree: bool,
    descendants: &[u32],
    lookup_proc: &dyn Fn(u32) -> Option<&'a ProcInfo>,
    mem_of: &dyn Fn(&ProcInfo) -> u64,
    seen_names: &HashMap<u32, String>,
    locale: Locale,
) -> ActionFeedback {
    let Some(p) = lookup_proc(pid) else {
        return ActionFeedback::ok(
            format!(
                "PID {pid} {}",
                locale.text("já tinha saído", "had already exited")
            ),
            true,
        );
    };
    if policy.is_locked(p) {
        return ActionFeedback::err(
            format!(
                "{} {}",
                identity::of(p).label,
                locale.text("está protegido (lock)", "is protected (lock)")
            ),
            false,
        );
    }
    if p.kernel_state == Some('Z') {
        return reap_zombie(os, policy, p, tree, lookup_proc, mem_of, seen_names, locale);
    }
    let mut targets = vec![p];
    if tree {
        for &d in descendants {
            if let Some(c) = lookup_proc(d) {
                targets.push(c);
            }
        }
    }
    let report = execute_kill(os, policy, &targets, mem_of);
    let (msg, warn) = format_kill_report(os, &report, lookup_proc, seen_names, locale);
    ActionFeedback {
        message: msg,
        is_error: warn,
        refresh_snapshot: true,
        select_pid: None,
    }
}

/// Terminate all unlocked members of an app group.
#[allow(clippy::too_many_arguments)]
pub fn kill_app_group<'a>(
    os: &dyn ProcessOs,
    policy: &ProtectionPolicy<'_>,
    group_name: &str,
    pids: &[u32],
    lookup_proc: &dyn Fn(u32) -> Option<&'a ProcInfo>,
    mem_of: &dyn Fn(&ProcInfo) -> u64,
    seen_names: &HashMap<u32, String>,
    locale: Locale,
) -> ActionFeedback {
    let count = pids.len();
    let targets: Vec<&ProcInfo> = pids.iter().filter_map(|&pid| lookup_proc(pid)).collect();
    if targets.iter().all(|p| policy.is_locked(p)) {
        let msg = if locale == Locale::Portuguese {
            format!("{group_name}: todos os {count} processos estão protegidos (lock)")
        } else {
            format!("{group_name}: all {count} processes are protected (lock)")
        };
        return ActionFeedback::err(msg, false);
    }
    let report = execute_kill(os, policy, &targets, mem_of);
    let (msg, warn) = format_kill_report(os, &report, lookup_proc, seen_names, locale);
    ActionFeedback {
        message: msg,
        is_error: warn,
        refresh_snapshot: true,
        select_pid: None,
    }
}

/// Terminate a batch of PIDs (from addons or bulk purge), enforcing `ProtectionPolicy` on
/// every entry.
pub fn kill_batch<'a>(
    os: &dyn ProcessOs,
    policy: &ProtectionPolicy<'_>,
    pids: &[u32],
    lookup_proc: &dyn Fn(u32) -> Option<&'a ProcInfo>,
    mem_of: &dyn Fn(&ProcInfo) -> u64,
    seen_names: &HashMap<u32, String>,
    locale: Locale,
) -> ActionFeedback {
    let targets: Vec<&ProcInfo> = pids.iter().filter_map(|&pid| lookup_proc(pid)).collect();
    if targets.is_empty() {
        return ActionFeedback::ok(
            locale
                .text(
                    "esses processos já tinham saído",
                    "those processes had already exited",
                )
                .into(),
            true,
        );
    }
    let report = execute_kill(os, policy, &targets, mem_of);
    let (msg, warn) = format_kill_report(os, &report, lookup_proc, seen_names, locale);
    ActionFeedback {
        message: msg,
        is_error: warn,
        refresh_snapshot: true,
        select_pid: None,
    }
}

/// Reap a zombie by nudging its parent with `SIGCHLD`, or terminate its parent when
/// `kill_parent` is true (always verifying `ProtectionPolicy`).
#[allow(clippy::too_many_arguments)]
pub fn reap_zombie<'a>(
    os: &dyn ProcessOs,
    policy: &ProtectionPolicy<'_>,
    p: &ProcInfo,
    kill_parent: bool,
    lookup_proc: &dyn Fn(u32) -> Option<&'a ProcInfo>,
    mem_of: &dyn Fn(&ProcInfo) -> u64,
    seen_names: &HashMap<u32, String>,
    locale: Locale,
) -> ActionFeedback {
    let label = identity::of(p).label;
    let sampled_ppid = if p.ppid != 0 { p.ppid } else { p.raw_ppid };
    let Some((pname_base, ppid)) = zombie_holder(os, p.pid, sampled_ppid, lookup_proc, seen_names)
    else {
        let msg = if locale == Locale::Portuguese {
            format!(
                "{label} ({}) é zumbi e o pai já saiu: o init recolhe sozinho em instantes",
                p.pid
            )
        } else {
            format!(
                "{label} ({}) is a zombie and its parent exited: init will reap it shortly",
                p.pid
            )
        };
        return ActionFeedback::ok(msg, true);
    };
    let pname = format!("{pname_base} ({ppid})");
    if kill_parent {
        if let Some(parent) = lookup_proc(ppid) {
            if ProtectionPolicy::is_critical(&parent.name_lower, parent.pid) {
                let msg = if locale == Locale::Portuguese {
                    format!("{label} é zumbi segurado por {pname}, que é crítico do sistema: não dá para finalizar. Não ocupa memória")
                } else {
                    format!("{label} is a zombie held by {pname}, which is system-critical and cannot be terminated. It uses no memory")
                };
                return ActionFeedback::err(msg, false);
            }
            if policy.is_locked(parent) {
                let msg = if locale == Locale::Portuguese {
                    format!("{label} é zumbi segurado por {pname}, que está protegido (lock). Não ocupa memória; desproteja o pai para finalizar")
                } else {
                    format!("{label} is a zombie held by {pname}, which is protected (lock). It uses no memory; unlock the parent to terminate it")
                };
                return ActionFeedback::err(msg, false);
            }
            let report = execute_kill(os, policy, &[parent], mem_of);
            let (msg, warn) = format_kill_report(os, &report, lookup_proc, seen_names, locale);
            return ActionFeedback {
                message: msg,
                is_error: warn,
                refresh_snapshot: true,
                select_pid: None,
            };
        }
        // Parent exists in the kernel but has not appeared in a snapshot yet: still enforce
        // critical / lock protection using its live kernel comm!
        let comm_lower = os
            .comm_of(ppid)
            .unwrap_or_else(|| pname_base.clone())
            .to_lowercase();
        if ProtectionPolicy::is_critical(&comm_lower, ppid) {
            let msg = if locale == Locale::Portuguese {
                format!("{label} é zumbi segurado por {pname}, que é crítico do sistema: não dá para finalizar. Não ocupa memória")
            } else {
                format!("{label} is a zombie held by {pname}, which is system-critical and cannot be terminated. It uses no memory")
            };
            return ActionFeedback::err(msg, false);
        }
        if policy.is_locked_name(&comm_lower, ppid) {
            let msg = if locale == Locale::Portuguese {
                format!("{label} é zumbi segurado por {pname}, que está protegido (lock). Não ocupa memória; desproteja o pai para finalizar")
            } else {
                format!("{label} is a zombie held by {pname}, which is protected (lock). It uses no memory; unlock the parent to terminate it")
            };
            return ActionFeedback::err(msg, false);
        }
        return match os.terminate(ppid) {
            KillOutcome::Signaled | KillOutcome::AlreadyGone => {
                let msg = if locale == Locale::Portuguese {
                    format!("pai {pname} finalizado; o zumbi {label} some em instantes")
                } else {
                    format!("parent {pname} terminated; zombie {label} will disappear shortly")
                };
                ActionFeedback::ok(msg, true)
            }
            KillOutcome::Denied => {
                let msg = if locale == Locale::Portuguese {
                    format!("sem permissão para finalizar o pai {pname}")
                } else {
                    format!("permission denied while terminating parent {pname}")
                };
                ActionFeedback::err(msg, true)
            }
            other => {
                let msg = if locale == Locale::Portuguese {
                    format!("falha ao finalizar o pai {pname}: {other:?}")
                } else {
                    format!("failed to terminate parent {pname}: {other:?}")
                };
                ActionFeedback::err(msg, true)
            }
        };
    }

    match os.nudge_parent(ppid) {
        KillOutcome::Signaled => {}
        KillOutcome::Denied => {
            let msg = if locale == Locale::Portuguese {
                format!("{label} é zumbi; sem permissão para sinalizar o pai {pname}. Não ocupa memória")
            } else {
                format!("{label} is a zombie; permission denied while signaling parent {pname}. It uses no memory")
            };
            return ActionFeedback::err(msg, false);
        }
        _ => {
            let msg = if locale == Locale::Portuguese {
                format!("{label} é zumbi e o pai {pname} já saiu: o init recolhe em instantes")
            } else {
                format!("{label} is a zombie and parent {pname} exited: init will reap it shortly")
            };
            return ActionFeedback::ok(msg, true);
        }
    }
    os.sleep(TERM_GRACE);
    let still = matches!(os.live_state(p.pid), Some(('Z', _)));
    if still {
        let msg = if locale == Locale::Portuguese {
            format!("{label} ({}) já morreu e não ocupa memória. A linha fica porque {pname} não recolheu: some quando ele recolher ou for finalizado (Shift+✖ ou o botão no painel)", p.pid)
        } else {
            format!("{label} ({}) is already dead and uses no memory. Its row remains because {pname} has not reaped it; it disappears when the parent reaps it or is terminated (Shift+✖ or the button in the details panel)", p.pid)
        };
        ActionFeedback {
            message: msg,
            is_error: true,
            refresh_snapshot: true,
            select_pid: Some(p.pid),
        }
    } else {
        let msg = if locale == Locale::Portuguese {
            format!("zumbi {label} ({}) recolhido por {pname}", p.pid)
        } else {
            format!("zombie {label} ({}) reaped by {pname}", p.pid)
        };
        ActionFeedback::ok(msg, true)
    }
}

/// Core identity-checked termination pipeline:
/// 1. Filters every target through `ProtectionPolicy`.
/// 2. Verifies `(pid, create_time)` via `os.pid_matches` before signaling.
/// 3. Routes already-zombie targets directly to zombie settlement.
/// 4. Sends `SIGTERM`, waits `TERM_GRACE`, re-verifies `(pid, create_time)`, escalates to `SIGKILL`.
/// 5. Polls zombie settlement and nudges each non-init parent once with `SIGCHLD`.
pub fn execute_kill(
    os: &dyn ProcessOs,
    policy: &ProtectionPolicy<'_>,
    targets: &[&ProcInfo],
    mem_of: &dyn Fn(&ProcInfo) -> u64,
) -> KillReport {
    let mut report = KillReport::default();
    let mut pending: Vec<(u32, i64, String, u64)> = Vec::new();
    let mut zombies: Vec<(u32, String, u32)> = Vec::new();

    for &p in targets {
        if policy.is_locked(p) {
            report.skipped_locked += 1;
            continue;
        }
        let label = identity::of(p).label;
        let ram = mem_of(p);
        if !os.pid_matches(p.pid, p.create_time) {
            report.already_gone += 1;
            continue;
        }
        if let Some(('Z', ppid)) = os.live_state(p.pid) {
            zombies.push((p.pid, label, ppid));
            continue;
        }
        match os.terminate(p.pid) {
            KillOutcome::Signaled => pending.push((p.pid, p.create_time, label, ram)),
            KillOutcome::AlreadyGone => report.already_gone += 1,
            other => report.errors.push(format_outcome_err(&label, p.pid, other)),
        }
    }

    if !pending.is_empty() {
        os.sleep(TERM_GRACE);
    }

    let mut killed: Vec<(u32, String, u32)> = Vec::new();
    for (pid, created, label, ram) in pending {
        if !os.pid_matches(pid, created) {
            report.terminated += 1;
            report.freed_bytes += ram;
            continue;
        }
        match os.kill(pid) {
            KillOutcome::Signaled | KillOutcome::AlreadyGone => {
                report.terminated += 1;
                report.freed_bytes += ram;
                killed.push((pid, label, 0));
            }
            other => report.errors.push(format_outcome_err(&label, pid, other)),
        }
    }

    killed.extend(zombies.iter().cloned());
    report.held_zombies = settle_zombies(os, &killed);
    report.reaped_zombies = zombies
        .iter()
        .filter(|(pid, _, _)| !report.held_zombies.iter().any(|h| h.0 == *pid))
        .count();
    report
}

fn format_outcome_err(name: &str, pid: u32, outcome: KillOutcome) -> String {
    match outcome {
        KillOutcome::Denied => format!("{name} ({pid}): DENIED"),
        KillOutcome::Invalid => format!("{name} ({pid}): INVALID"),
        KillOutcome::Failed(e) => format!("{name} ({pid}): {e}"),
        KillOutcome::Signaled | KillOutcome::AlreadyGone => String::new(),
    }
}

fn localize_err(raw: &str, english: bool) -> String {
    if let Some(prefix) = raw.strip_suffix(": DENIED") {
        if english {
            format!("{prefix}: access denied")
        } else {
            format!("{prefix}: acesso negado")
        }
    } else if let Some(prefix) = raw.strip_suffix(": INVALID") {
        if english {
            format!("{prefix}: invalid PID")
        } else {
            format!("{prefix}: PID inválido")
        }
    } else {
        raw.to_string()
    }
}

fn settle_zombies(os: &dyn ProcessOs, killed: &[(u32, String, u32)]) -> Vec<(u32, String, u32)> {
    if killed.is_empty() {
        return Vec::new();
    }
    let mut nudged: HashSet<u32> = HashSet::new();
    let mut held = Vec::new();
    for step in 0..=SETTLE_POLLS {
        held.clear();
        let mut settling = false;
        for (pid, name, sampled_ppid) in killed {
            match os.live_state(*pid) {
                None => {}
                Some(('Z', ppid)) => {
                    let ppid = if ppid != 0 { ppid } else { *sampled_ppid };
                    if ppid > 1 && nudged.insert(ppid) {
                        let _ = os.nudge_parent(ppid);
                    }
                    if ppid > 1 {
                        held.push((*pid, name.clone(), ppid));
                    }
                    settling = true;
                }
                Some(_) => settling = true,
            }
        }
        if !settling || step == SETTLE_POLLS {
            break;
        }
        os.sleep(SETTLE_STEP);
    }
    held
}

pub fn format_kill_report<'a>(
    os: &dyn ProcessOs,
    report: &KillReport,
    lookup_proc: &dyn Fn(u32) -> Option<&'a ProcInfo>,
    seen_names: &HashMap<u32, String>,
    locale: Locale,
) -> (String, bool) {
    let english = locale == Locale::English;
    let poupados = if report.skipped_locked > 0 {
        match (english, report.skipped_locked) {
            (true, 1) => ", 1 protected process skipped".to_string(),
            (true, n) => format!(", {n} protected processes skipped"),
            (false, 1) => ", 1 protegido poupado".to_string(),
            (false, n) => format!(", {n} protegidos poupados"),
        }
    } else {
        String::new()
    };
    let mut parts = Vec::new();
    if report.terminated > 0 {
        parts.push(if english {
            format!(
                "{} terminated, ~{} freed",
                report.terminated,
                fmt_bytes(report.freed_bytes, locale)
            )
        } else {
            format!(
                "{} finalizado(s), ~{} liberados",
                report.terminated,
                fmt_bytes(report.freed_bytes, locale)
            )
        });
    }
    if report.already_gone > 0 {
        parts.push(if english {
            format!("{} had already exited", report.already_gone)
        } else {
            format!("{} já tinham saído", report.already_gone)
        });
    }
    if report.reaped_zombies > 0 {
        parts.push(if english {
            format!("{} zombie(s) reaped by the parent", report.reaped_zombies)
        } else {
            format!("{} zumbi(s) recolhido(s) pelo pai", report.reaped_zombies)
        });
    }
    if parts.is_empty() && report.errors.is_empty() && report.held_zombies.is_empty() {
        parts.push(
            locale
                .text("nada a encerrar", "nothing to terminate")
                .into(),
        );
    }
    let mut msg = parts.join(", ");
    let mut warn = false;
    if !report.held_zombies.is_empty() {
        warn = true;
        if !msg.is_empty() {
            msg.push_str("; ");
        }
        msg.push_str(&held_zombies_note(
            os,
            &report.held_zombies,
            lookup_proc,
            seen_names,
            locale,
        ));
    }
    if !report.errors.is_empty() {
        warn = true;
        if !msg.is_empty() {
            msg.push_str("; ");
        }
        msg.push_str(&format!(
            "{} {}: {}",
            report.errors.len(),
            locale.text("falha(s)", "failure(s)"),
            localize_err(&report.errors[0], english)
        ));
        if report.errors.len() > 1 {
            msg.push_str(&format!(" (+{})", report.errors.len() - 1));
        }
    }
    msg.push_str(&poupados);
    (msg, warn)
}

fn held_zombies_note<'a>(
    os: &dyn ProcessOs,
    held: &[(u32, String, u32)],
    lookup_proc: &dyn Fn(u32) -> Option<&'a ProcInfo>,
    seen_names: &HashMap<u32, String>,
    locale: Locale,
) -> String {
    let english = locale == Locale::English;
    type HeldZombie = (u32, String, u32);
    let mut by_parent: Vec<(u32, Vec<&HeldZombie>)> = Vec::new();
    for h in held {
        match by_parent.iter_mut().find(|(pp, _)| *pp == h.2) {
            Some((_, list)) => list.push(h),
            None => by_parent.push((h.2, vec![h])),
        }
    }
    let mut parts = Vec::new();
    for (ppid, list) in by_parent {
        let pname = name_for(os, ppid, lookup_proc, seen_names);
        let who = if list.len() == 1 {
            format!("{} ({})", list[0].1, list[0].0)
        } else if english {
            format!("{} processes ({})", list.len(), list[0].1)
        } else {
            format!("{} processos ({})", list.len(), list[0].1)
        };
        parts.push(if english {
            format!("{who} exited but remained a zombie: {pname} ({ppid}) did not reap it")
        } else {
            format!("{who} morreu mas ficou como zumbi: {pname} ({ppid}) não recolheu")
        });
    }
    if english {
        format!("{}. Zombies use no memory; they disappear when the parent reaps them or is terminated (select the row: the details panel has the button)", parts.join("; "))
    } else {
        format!("{}. Zumbi não ocupa memória; some quando o pai recolher ou for finalizado (selecione a linha: o painel tem o botão)", parts.join("; "))
    }
}

// ---------- Gerenciador graceful -> forced close tracker ----------

struct ClosingEntry {
    name: String,
    identities: Vec<(u32, i64)>,
    at: Instant,
}

/// Tracks graceful-close requests (`Gerenciador`) across samples until members exit or
/// the grace window expires and Force Quit is offered.
#[derive(Default)]
pub struct CloseTracker {
    closing: HashMap<String, ClosingEntry>,
}

impl CloseTracker {
    pub fn is_closing(&self, key: &str) -> bool {
        self.closing.contains_key(key)
    }

    pub fn is_late(&self, key: &str, now: Instant) -> bool {
        self.closing
            .get(key)
            .is_some_and(|c| now.saturating_duration_since(c.at) >= CLOSE_GRACE)
    }

    pub fn has_active_grace(&self, now: Instant) -> bool {
        self.closing
            .values()
            .any(|c| now.saturating_duration_since(c.at) < CLOSE_GRACE + Duration::from_millis(200))
    }

    /// Remove and return entries whose processes have all exited the current snapshot.
    pub fn poll_finished(
        &mut self,
        procs: &[ProcInfo],
        idx: &HashMap<u32, usize>,
    ) -> Vec<(String, String)> {
        let mut done = Vec::new();
        for (key, c) in &self.closing {
            let still_alive = c.identities.iter().any(|(pid, created)| {
                idx.get(pid)
                    .is_some_and(|&i| procs[i].create_time == *created)
            });
            if !still_alive {
                done.push((key.clone(), c.name.clone()));
            }
        }
        for (key, _) in &done {
            self.closing.remove(key);
        }
        done
    }

    /// Politely close an app entry: closes windows when present, or sends `SIGTERM` to
    /// identity-matched, unlocked processes. Returns an optional `(message, is_error)` toast
    /// and whether a fresh sample should be forced.
    #[allow(clippy::too_many_arguments)]
    pub fn close_entry<'a>(
        &mut self,
        os: &dyn ProcessOs,
        policy: &ProtectionPolicy<'_>,
        key: &str,
        name: &str,
        protected: bool,
        identities: &[(u32, i64)],
        windows: &[(String, u32)],
        lookup_proc: &dyn Fn(u32) -> Option<&'a ProcInfo>,
        mut close_window: impl FnMut(&str) -> Result<(), String>,
        now: Instant,
        locale: Locale,
    ) -> (Option<(String, bool)>, bool) {
        if protected {
            let msg = if locale == Locale::Portuguese {
                format!("{name} é protegido: o RamDog não fecha")
            } else {
                format!("{name} is protected: RamDog will not close it")
            };
            return (Some((msg, true)), false);
        }
        let mut errs = Vec::new();
        let mut last_win_err = None;
        if windows.is_empty() {
            for &(pid, created) in identities {
                let Some(p) = lookup_proc(pid) else { continue };
                if p.create_time != created || !os.pid_matches(pid, created) || policy.is_locked(p)
                {
                    continue;
                }
                if let KillOutcome::Denied | KillOutcome::Failed(_) = os.terminate(pid) {
                    errs.push(pid);
                }
            }
        } else {
            for (addr, pid) in windows {
                if let Err(err) = close_window(addr) {
                    errs.push(*pid);
                    last_win_err = Some(err);
                }
            }
        }
        self.closing.insert(
            key.to_string(),
            ClosingEntry {
                name: name.to_string(),
                identities: identities.to_vec(),
                at: now,
            },
        );
        let toast = if let Some(err) = last_win_err {
            Some((err, true))
        } else if !errs.is_empty() && windows.is_empty() {
            let msg = if locale == Locale::Portuguese {
                format!("{name}: sem permissão para {}", plural_pt(errs.len()))
            } else {
                format!("{name}: no permission for {}", plural_en(errs.len()))
            };
            Some((msg, true))
        } else {
            None
        };
        (toast, true)
    }

    /// Force-quit (`SIGKILL`) all identity-matched, unlocked processes in an entry.
    #[allow(clippy::too_many_arguments)]
    pub fn force_entry<'a>(
        &mut self,
        os: &dyn ProcessOs,
        policy: &ProtectionPolicy<'_>,
        key: &str,
        name: &str,
        identities: &[(u32, i64)],
        lookup_proc: &dyn Fn(u32) -> Option<&'a ProcInfo>,
        now: Instant,
        locale: Locale,
    ) -> (String, bool) {
        let (mut killed, mut skipped, mut denied) = (0, 0, 0);
        for &(pid, created) in identities {
            let Some(p) = lookup_proc(pid) else { continue };
            if p.create_time != created || !os.pid_matches(pid, created) {
                continue;
            }
            if policy.is_locked(p) {
                skipped += 1;
                continue;
            }
            match os.kill(pid) {
                KillOutcome::Signaled | KillOutcome::AlreadyGone => killed += 1,
                _ => denied += 1,
            }
        }
        self.closing.insert(
            key.to_string(),
            ClosingEntry {
                name: name.to_string(),
                identities: identities.to_vec(),
                at: now.checked_sub(CLOSE_GRACE).unwrap_or(now),
            },
        );
        let mut msg = if locale == Locale::Portuguese {
            format!(
                "{name}: {} à força",
                if killed == 1 {
                    "1 processo fechado".to_string()
                } else {
                    format!("{killed} processos fechados")
                }
            )
        } else {
            format!("{name}: force-quit {}", plural_en(killed))
        };
        if skipped > 0 {
            msg.push_str(&if locale == Locale::Portuguese {
                format!(", {skipped} protegido(s) poupado(s)")
            } else {
                format!(", {skipped} protected skipped")
            });
        }
        if denied > 0 {
            msg.push_str(&if locale == Locale::Portuguese {
                format!(", {denied} sem permissão")
            } else {
                format!(", {denied} denied")
            });
        }
        (msg, denied > 0)
    }
}

fn plural_pt(n: usize) -> String {
    if n == 1 {
        "1 processo".into()
    } else {
        format!("{n} processos")
    }
}

fn plural_en(n: usize) -> String {
    if n == 1 {
        "1 process".into()
    } else {
        format!("{n} processes")
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::kit::MB;

    #[derive(Clone, Debug)]
    struct FakeProc {
        create_time: i64,
        comm: String,
        state: char,
        ppid: u32,
        /// Behavior on SIGTERM: None = exit immediately, Some(outcome) = stay alive with outcome.
        on_term: Option<KillOutcome>,
        /// Behavior on SIGKILL: None = exit immediately, Some(('Z', outcome)) = become zombie.
        on_kill: KillBehavior,
        /// Whether SIGCHLD on this parent reaps its zombies.
        reaps_on_sigchld: bool,
    }

    #[derive(Clone, Debug)]
    enum KillBehavior {
        Exit,
        BecomeZombie,
    }

    #[derive(Default)]
    struct FakeOs {
        procs: RefCell<HashMap<u32, FakeProc>>,
        terms: RefCell<Vec<u32>>,
        kills: RefCell<Vec<u32>>,
        nudges: RefCell<Vec<u32>>,
        sleeps: RefCell<Vec<Duration>>,
    }

    impl FakeOs {
        fn add(&self, pid: u32, create_time: i64, comm: &str) {
            self.procs.borrow_mut().insert(
                pid,
                FakeProc {
                    create_time,
                    comm: comm.into(),
                    state: 'S',
                    ppid: 1,
                    on_term: None,
                    on_kill: KillBehavior::Exit,
                    reaps_on_sigchld: true,
                },
            );
        }

        fn add_custom(&self, pid: u32, fp: FakeProc) {
            self.procs.borrow_mut().insert(pid, fp);
        }
    }

    impl ProcessOs for FakeOs {
        fn pid_matches(&self, pid: u32, expected_create_time: i64) -> bool {
            self.procs
                .borrow()
                .get(&pid)
                .is_some_and(|p| expected_create_time == 0 || p.create_time == expected_create_time)
        }

        fn live_state(&self, pid: u32) -> Option<(char, u32)> {
            self.procs.borrow().get(&pid).map(|p| (p.state, p.ppid))
        }

        fn comm_of(&self, pid: u32) -> Option<String> {
            self.procs.borrow().get(&pid).map(|p| p.comm.clone())
        }

        fn terminate(&self, pid: u32) -> KillOutcome {
            self.terms.borrow_mut().push(pid);
            let mut map = self.procs.borrow_mut();
            let Some(p) = map.get(&pid).cloned() else {
                return KillOutcome::AlreadyGone;
            };
            match p.on_term {
                None => {
                    map.remove(&pid);
                    KillOutcome::Signaled
                }
                Some(outcome) => outcome,
            }
        }

        fn kill(&self, pid: u32) -> KillOutcome {
            self.kills.borrow_mut().push(pid);
            let mut map = self.procs.borrow_mut();
            let Some(p) = map.get_mut(&pid) else {
                return KillOutcome::AlreadyGone;
            };
            match p.on_kill.clone() {
                KillBehavior::Exit => {
                    map.remove(&pid);
                    KillOutcome::Signaled
                }
                KillBehavior::BecomeZombie => {
                    p.state = 'Z';
                    KillOutcome::Signaled
                }
            }
        }

        fn nudge_parent(&self, ppid: u32) -> KillOutcome {
            self.nudges.borrow_mut().push(ppid);
            let mut map = self.procs.borrow_mut();
            let Some(parent) = map.get(&ppid).cloned() else {
                return KillOutcome::AlreadyGone;
            };
            if parent.reaps_on_sigchld {
                map.retain(|_, p| !(p.state == 'Z' && p.ppid == ppid));
            }
            KillOutcome::Signaled
        }

        fn sleep(&self, dur: Duration) {
            self.sleeps.borrow_mut().push(dur);
        }
    }

    fn pinfo(pid: u32, name: &str, create_time: i64, ram_mb: u64) -> ProcInfo {
        ProcInfo {
            pid,
            name: name.into(),
            name_lower: name.to_lowercase(),
            exe_path: format!("/usr/bin/{name}"),
            create_time,
            private_ws: ram_mb * MB,
            ..ProcInfo::default()
        }
    }

    #[test]
    fn protection_policy_enforces_critical_locked_self_and_session_plumbing() {
        let locked = BTreeSet::from(["postgres".to_string()]);
        let policy = ProtectionPolicy::with_self_pid(&locked, 500);

        assert!(policy.is_locked(&pinfo(1, "systemd", 1, 10)));
        assert!(policy.is_locked(&pinfo(100, "hyprland", 1, 10)));
        assert!(policy.is_locked(&pinfo(200, "postgres", 1, 10)));
        assert!(policy.is_locked(&pinfo(500, "ramdog", 1, 10)));
        assert!(!policy.is_locked(&pinfo(300, "worker", 1, 10)));

        for plumbing in [
            "pipewire",
            "wireplumber",
            "waybar",
            "walker",
            "mako",
            "xdg-desktop-portal",
            "gnome-keyring-daemon",
            "fcitx5",
        ] {
            assert!(
                ProtectionPolicy::is_session_plumbing(&pinfo(400, plumbing, 1, 10)),
                "{plumbing} should be session plumbing"
            );
        }
        assert!(ProtectionPolicy::is_auto_kill_protected_name("ramdog"));
        assert!(!ProtectionPolicy::is_auto_kill_protected_name("python3"));
    }

    #[test]
    fn execute_kill_skips_locked_and_aborts_on_recycled_pid() {
        let os = FakeOs::default();
        os.add(10, 1000, "worker");
        os.add(20, 9999, "unrelated_new_proc"); // recycled PID! snapshot had create_time=2000
        os.add(30, 3000, "postgres");

        let locked = BTreeSet::from(["postgres".to_string()]);
        let policy = ProtectionPolicy::with_self_pid(&locked, 999);
        let p10 = pinfo(10, "worker", 1000, 50);
        let p20 = pinfo(20, "old_worker", 2000, 80);
        let p30 = pinfo(30, "postgres", 3000, 200);

        let report = execute_kill(&os, &policy, &[&p10, &p20, &p30], &|p| p.private_ws);
        assert_eq!(report.terminated, 1);
        assert_eq!(report.already_gone, 1);
        assert_eq!(report.skipped_locked, 1);
        assert_eq!(report.freed_bytes, 50 * MB);
        // Only PID 10 was ever signaled — recycled PID 20 and locked PID 30 were untouched!
        assert_eq!(*os.terms.borrow(), vec![10]);
        assert!(os.kills.borrow().is_empty());
        assert!(os.live_state(20).is_some());
        assert!(os.live_state(30).is_some());
    }

    #[test]
    fn stubborn_process_escalates_from_sigterm_to_sigkill_and_surfaces_denied() {
        let os = FakeOs::default();
        os.add_custom(
            10,
            FakeProc {
                create_time: 1000,
                comm: "stubborn".into(),
                state: 'S',
                ppid: 1,
                on_term: Some(KillOutcome::Signaled), // ignores SIGTERM
                on_kill: KillBehavior::Exit,
                reaps_on_sigchld: false,
            },
        );
        os.add_custom(
            11,
            FakeProc {
                create_time: 1100,
                comm: "root_daemon".into(),
                state: 'S',
                ppid: 1,
                on_term: Some(KillOutcome::Denied),
                on_kill: KillBehavior::Exit,
                reaps_on_sigchld: false,
            },
        );

        let locked = BTreeSet::new();
        let policy = ProtectionPolicy::with_self_pid(&locked, 999);
        let p10 = pinfo(10, "stubborn", 1000, 120);
        let p11 = pinfo(11, "root_daemon", 1100, 40);

        let report = execute_kill(&os, &policy, &[&p10, &p11], &|p| p.private_ws);
        assert_eq!(report.terminated, 1);
        assert_eq!(report.freed_bytes, 120 * MB);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(*os.terms.borrow(), vec![10, 11]);
        assert_eq!(*os.kills.borrow(), vec![10]);
        assert_eq!(*os.sleeps.borrow(), vec![TERM_GRACE]);

        let (msg, warn) =
            format_kill_report(&os, &report, &|_| None, &HashMap::new(), Locale::English);
        assert!(warn);
        assert!(msg.contains("1 terminated"));
        assert!(msg.contains("access denied"));
    }

    #[test]
    fn zombie_settlement_nudges_parent_once_and_reports_unreaped_holder() {
        let os = FakeOs::default();
        // Parent 50 reaps on SIGCHLD; Parent 60 ignores SIGCHLD.
        os.add_custom(
            50,
            FakeProc {
                create_time: 500,
                comm: "good_parent".into(),
                state: 'S',
                ppid: 1,
                on_term: None,
                on_kill: KillBehavior::Exit,
                reaps_on_sigchld: true,
            },
        );
        os.add_custom(
            60,
            FakeProc {
                create_time: 600,
                comm: "bad_parent".into(),
                state: 'S',
                ppid: 1,
                on_term: None,
                on_kill: KillBehavior::Exit,
                reaps_on_sigchld: false,
            },
        );
        os.add_custom(
            51,
            FakeProc {
                create_time: 510,
                comm: "reaped_child".into(),
                state: 'Z',
                ppid: 50,
                on_term: None,
                on_kill: KillBehavior::Exit,
                reaps_on_sigchld: false,
            },
        );
        os.add_custom(
            61,
            FakeProc {
                create_time: 610,
                comm: "stuck_child".into(),
                state: 'S',
                ppid: 60,
                on_term: Some(KillOutcome::Signaled),
                on_kill: KillBehavior::BecomeZombie,
                reaps_on_sigchld: false,
            },
        );

        let locked = BTreeSet::new();
        let policy = ProtectionPolicy::with_self_pid(&locked, 999);
        let p51 = pinfo(51, "reaped_child", 510, 0);
        let p61 = pinfo(61, "stuck_child", 610, 10);

        let report = execute_kill(&os, &policy, &[&p51, &p61], &|p| p.private_ws);
        assert_eq!(report.terminated, 1);
        assert_eq!(report.reaped_zombies, 1);
        assert_eq!(report.held_zombies, vec![(61, "stuck_child".into(), 60)]);
        // Each parent was nudged exactly once despite multiple settlement polls.
        assert_eq!(*os.nudges.borrow(), vec![60, 50]);

        let (msg, warn) =
            format_kill_report(&os, &report, &|_| None, &HashMap::new(), Locale::English);
        assert!(warn);
        assert!(msg.contains("1 zombie(s) reaped"));
        assert!(msg.contains("bad_parent (60) did not reap it"));
    }

    #[test]
    fn reap_zombie_refuses_to_kill_critical_or_locked_parent_even_if_missing_from_snapshot() {
        let os = FakeOs::default();
        os.add(100, 10, "hyprland");
        os.add_custom(
            101,
            FakeProc {
                create_time: 11,
                comm: "defunct".into(),
                state: 'Z',
                ppid: 100,
                on_term: None,
                on_kill: KillBehavior::Exit,
                reaps_on_sigchld: false,
            },
        );
        let locked = BTreeSet::new();
        let policy = ProtectionPolicy::with_self_pid(&locked, 999);
        let mut z = pinfo(101, "defunct", 11, 0);
        z.kernel_state = Some('Z');
        z.raw_ppid = 100;

        // Parent 100 is absent from snapshot lookup, yet ProtectionPolicy still blocks killing hyprland!
        let fb = reap_zombie(
            &os,
            &policy,
            &z,
            true,
            &|_| None,
            &|p| p.private_ws,
            &HashMap::new(),
            Locale::English,
        );
        assert!(fb.is_error);
        assert!(fb.message.contains("system-critical"));
        assert!(os.terms.borrow().is_empty());
    }

    #[test]
    fn list_zombies_resolves_reparented_live_parent_and_respects_lock() {
        let os = FakeOs::default();
        os.add(200, 20, "new_subreaper");
        os.add_custom(
            201,
            FakeProc {
                create_time: 21,
                comm: "zchild".into(),
                state: 'Z',
                ppid: 200, // reparented from stale raw_ppid=150!
                on_term: None,
                on_kill: KillBehavior::Exit,
                reaps_on_sigchld: false,
            },
        );
        let mut z = pinfo(201, "zchild", 21, 0);
        z.kernel_state = Some('Z');
        z.raw_ppid = 150;
        let subreaper = pinfo(200, "new_subreaper", 20, 10);

        let empty = BTreeSet::new();
        let entries = list_zombies(
            &os,
            &[subreaper.clone(), z.clone()],
            &ProtectionPolicy::with_self_pid(&empty, 999),
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].parent, Some((200, "new_subreaper".into())));

        let locked = BTreeSet::from(["new_subreaper".to_string()]);
        let entries = list_zombies(
            &os,
            &[subreaper, z],
            &ProtectionPolicy::with_self_pid(&locked, 999),
        );
        assert_eq!(entries[0].parent, None);
    }

    #[test]
    fn close_tracker_graceful_to_forced_respects_protection_and_recycled_pids() {
        let os = FakeOs::default();
        os.add_custom(
            10,
            FakeProc {
                create_time: 100,
                comm: "app".into(),
                state: 'S',
                ppid: 1,
                on_term: Some(KillOutcome::Signaled), // refuses polite SIGTERM
                on_kill: KillBehavior::Exit,
                reaps_on_sigchld: false,
            },
        );
        os.add(11, 999, "recycled"); // snapshot had create_time=200

        let p10 = pinfo(10, "app", 100, 50);
        let p11 = pinfo(11, "old_helper", 200, 10);
        let p12 = pinfo(12, "locked_helper", 300, 10);
        os.add(12, 300, "locked_helper");
        let map: HashMap<u32, &ProcInfo> = [(10, &p10), (11, &p11), (12, &p12)].into();

        let locked = BTreeSet::from(["locked_helper".to_string()]);
        let policy = ProtectionPolicy::with_self_pid(&locked, 999);
        let mut tracker = CloseTracker::default();
        let t0 = Instant::now();

        let (toast, forced_sample) = tracker.close_entry(
            &os,
            &policy,
            "app:10",
            "App",
            false,
            &[(10, 100), (11, 200), (12, 300)],
            &[],
            &|pid| map.get(&pid).copied(),
            |_| Ok(()),
            t0,
            Locale::English,
        );
        assert!(toast.is_none());
        assert!(forced_sample);
        assert!(tracker.is_closing("app:10"));
        assert!(!tracker.is_late("app:10", t0 + Duration::from_secs(2)));
        assert!(tracker.is_late("app:10", t0 + CLOSE_GRACE));
        // Only PID 10 got SIGTERM; PID 11 was recycled and PID 12 was locked!
        assert_eq!(*os.terms.borrow(), vec![10]);

        // Escalate to Force Quit: kills 10, skips locked 12, ignores recycled 11.
        let (msg, err) = tracker.force_entry(
            &os,
            &policy,
            "app:10",
            "App",
            &[(10, 100), (11, 200), (12, 300)],
            &|pid| map.get(&pid).copied(),
            t0 + CLOSE_GRACE,
            Locale::English,
        );
        assert!(!err);
        assert!(msg.contains("force-quit 1 process"));
        assert!(msg.contains("1 protected skipped"));
        assert_eq!(*os.kills.borrow(), vec![10]);

        // Once PID 10 exits from the snapshot (only locked PID 12 gone too when checked empty), poll finishes.
        let finished = tracker.poll_finished(&[], &HashMap::new());
        assert_eq!(finished, vec![("app:10".into(), "App".into())]);
        assert!(!tracker.is_closing("app:10"));
    }
}
