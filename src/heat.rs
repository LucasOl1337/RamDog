//! Cross-platform CPU heat tracker ("Calor / What's heating"):
//! identifies long-running or recently spinning CPU hogs, separates detached/service/in-use
//! processes via `ProcessGraph`, tracks sliding-window recent CPU via `Marks`, handles
//! auto-kill deduplication, and isolates host power/clock/service controls behind
//! `HeatPlatform`.

#[cfg(target_os = "linux")]
#[path = "heat_linux.rs"]
mod platform;

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant, SystemTime};

use egui::{Align, Color32, Layout, RichText};

use crate::config::Locale;
use crate::hwtemp::HwTemp;
use crate::identity::Kind;
use crate::kit::{fmt_age, AddonAction, MUTED};
use crate::process_control::ProtectionPolicy;
use crate::process_graph::{Lineage, Owner, ProcessGraph};
use crate::procs::ProcInfo;

/// Lifetime average threshold: >= 0.25 core after 30 min alive.
const LIFE_AGE: u64 = 30 * 60;
const LIFE_CORES: f64 = 0.25;
/// Recent window threshold: >= 0.5 core sustained over 10 min.
const RECENT_SPAN: u64 = 10 * 60;
const RECENT_CORES: f64 = 0.5;
const MARK_EVERY: Duration = Duration::from_secs(15);
const SCAN_EVERY: Duration = Duration::from_secs(5);
/// Auto-kill threshold: detached >= 2 h old, >= 0.8 core lifetime avg, still spinning.
const AUTO_AGE: u64 = 2 * 3600;
const AUTO_CORES: f64 = 0.8;
const LOG_MAX: usize = 50;

/// Host-level thermal/frequency/quiet-mode telemetry reported by `HeatPlatform`.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct HostStatus {
    pub quiet_supported: bool,
    pub teto: Option<bool>,
    pub calma: Option<bool>,
    pub cap_khz: Option<u64>,
    pub alvo: Option<u32>,
    pub pwm: Option<u32>,
    pub clock_khz: Option<u64>,
    pub max_khz: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RaplReading {
    EnergyUj(u64),
    Denied,
    #[allow(dead_code)]
    Unsupported,
}

/// Narrow OS seam for `Heat`: host power/clock telemetry and service controls.
pub trait HeatPlatform {
    fn poll_status(&mut self) -> HostStatus;
    fn refresh_status_now(&mut self);
    fn read_rapl_energy(&mut self) -> RaplReading;
    fn poll_actions(&mut self) -> Vec<AddonAction>;
    fn busy(&self) -> bool;
    fn toggle_quiet_mode(&mut self, on: bool, locale: Locale);
    fn stop_service(&mut self, unit: String, user: bool, locale: Locale);
    fn log_auto_kill(&self, line: &str);
}

#[cfg(not(target_os = "linux"))]
#[derive(Default)]
pub struct DefaultPlatform;

#[cfg(not(target_os = "linux"))]
impl HeatPlatform for DefaultPlatform {
    fn poll_status(&mut self) -> HostStatus {
        HostStatus::default()
    }
    fn refresh_status_now(&mut self) {}
    fn read_rapl_energy(&mut self) -> RaplReading {
        RaplReading::Unsupported
    }
    fn poll_actions(&mut self) -> Vec<AddonAction> {
        Vec::new()
    }
    fn busy(&self) -> bool {
        false
    }
    fn toggle_quiet_mode(&mut self, _on: bool, _locale: Locale) {}
    fn stop_service(&mut self, _unit: String, _user: bool, _locale: Locale) {}
    fn log_auto_kill(&self, _line: &str) {}
}

#[cfg(target_os = "linux")]
type ActivePlatform = platform::LinuxHeat;
#[cfg(not(target_os = "linux"))]
type ActivePlatform = DefaultPlatform;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    /// Opener exited: safe to terminate with its subtree.
    Detached,
    /// Main process of a service unit: stop and mask instead of killing.
    Service,
    /// Has a window, agent session, live terminal opener, or protected session plumbing.
    InUse,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub pid: u32,
    pub label: String,
    pub cmdline: String,
    pub class: Class,
    pub unit: Option<String>,
    pub user_unit: bool,
    pub opener: Option<String>,
    pub session: bool,
    pub age: u64,
    pub life: f64,
    pub recent: Option<(f64, u64)>,
    pub window: bool,
    pub kill: Vec<u32>,
    name: String,
}

impl Row {
    fn hot(&self) -> f64 {
        self.recent.map_or(self.life, |(r, _)| r.max(self.life))
    }
}

pub fn class_of(l: &Lineage, name: &str) -> Class {
    let desk = matches!(l.kind, Kind::Game | Kind::Emulator);
    match &l.owner {
        Owner::Service { .. } if !l.window => Class::Service,
        Owner::Detached
            if !l.window
                && !l.agent_cli
                && !desk
                && !ProtectionPolicy::is_auto_kill_protected_name(name) =>
        {
            Class::Detached
        }
        _ => Class::InUse,
    }
}

/// Pure classification and ranking of hot processes for a snapshot.
pub fn build_rows(
    procs: &[ProcInfo],
    lin: &[Lineage],
    rate: &dyn Fn(u32) -> Option<(f64, u64)>,
    now_ft: i64,
) -> Vec<Row> {
    let by_pid: HashMap<u32, &ProcInfo> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut rows: Vec<Row> = lin
        .iter()
        .filter_map(|l| {
            if l.owner == Owner::Protected {
                return None;
            }
            let rp = by_pid.get(&l.pid)?;
            let age = ((now_ft - l.create_time).max(0) / 10_000_000) as u64;
            let life = l.cpu_secs / age.max(1) as f64;
            let recent = rate(l.pid).map(|(_, span)| {
                let sum: f64 = l
                    .members
                    .iter()
                    .filter_map(|&m| rate(m))
                    .map(|(r, _)| r)
                    .sum();
                (sum, span)
            });
            let lifelong = age >= LIFE_AGE && life >= LIFE_CORES;
            let burning = recent.is_some_and(|(r, s)| s >= RECENT_SPAN && r >= RECENT_CORES);
            if !lifelong && !burning {
                return None;
            }
            let name = sweep_name(rp);
            let class = class_of(l, &name);
            Some(Row {
                pid: l.pid,
                label: l.label.clone(),
                cmdline: rp.cmdline.clone(),
                class,
                unit: match &l.owner {
                    Owner::Service { unit, .. } => Some(unit.clone()),
                    _ => None,
                },
                user_unit: rp.launcher.user_unit,
                opener: match &l.owner {
                    Owner::Owned(o) => o.clone(),
                    _ => None,
                },
                session: l.owner == Owner::Session,
                age,
                life,
                recent,
                window: l.window,
                kill: l.kill.clone(),
                name,
            })
        })
        .collect();
    rows.sort_by(|a, b| b.hot().total_cmp(&a.hot()));
    rows
}

fn sweep_name(p: &ProcInfo) -> String {
    let n = p.exe_path.rsplit(['/', '\\']).next().unwrap_or("");
    if n.is_empty() { &p.name_lower } else { n }.to_lowercase()
}

/// Targets eligible for automatic termination: detached, old, high lifetime average,
/// still spinning recently, without a window, and outside protected session plumbing.
pub fn auto_targets<'a>(rows: &'a [Row], me: u32) -> Vec<&'a Row> {
    rows.iter()
        .filter(|r| {
            r.class == Class::Detached
                && r.age >= AUTO_AGE
                && r.life >= AUTO_CORES
                && r.recent
                    .is_some_and(|(c, s)| s >= RECENT_SPAN && c >= RECENT_CORES)
                && !r.window
                && !ProtectionPolicy::is_auto_kill_protected_name(&r.name)
                && !r.kill.contains(&me)
        })
        .collect()
}

struct Marks {
    created: i64,
    marks: VecDeque<(Instant, f64)>,
}

/// Deep cross-platform heat tracker parameterized by `HeatPlatform`.
pub struct HeatTracker<P: HeatPlatform> {
    platform: P,
    marks: HashMap<u32, Marks>,
    rows: Vec<Row>,
    scanned: Option<Instant>,
    born: Instant,
    status: HostStatus,
    rapl: Option<(Instant, u64)>,
    rapl_denied: bool,
    watts: Option<f64>,
    /// Action awaiting confirmation: row PID, or 0 for "kill all left behind".
    confirm: Option<u32>,
    /// Already auto-killed `(pid, create_time)` pairs so we do not double-kill while dying.
    auto_done: HashSet<(u32, i64)>,
    log: VecDeque<(SystemTime, String)>,
}

/// Production `Heat` addon encapsulating the active OS `HeatPlatform` adapter.
pub struct Heat(HeatTracker<ActivePlatform>);

impl Heat {
    pub fn new() -> Self {
        #[cfg(target_os = "linux")]
        let platform = platform::LinuxHeat::new();
        #[cfg(not(target_os = "linux"))]
        let platform = DefaultPlatform;
        Self(HeatTracker::with_platform(platform, Instant::now()))
    }

    pub fn observe(
        &mut self,
        graph: &ProcessGraph<'_>,
        auto: bool,
        locale: Locale,
    ) -> Vec<AddonAction> {
        self.0.observe(graph, auto, locale)
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        locale: Locale,
        hw: &HwTemp,
        auto: &mut bool,
    ) -> Vec<AddonAction> {
        self.0.ui(ui, locale, hw, auto)
    }
}

impl Default for Heat {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: HeatPlatform> HeatTracker<P> {
    pub fn with_platform(platform: P, born: Instant) -> Self {
        Self {
            platform,
            marks: HashMap::new(),
            rows: Vec::new(),
            scanned: None,
            born,
            status: HostStatus::default(),
            rapl: None,
            rapl_denied: false,
            watts: None,
            confirm: None,
            auto_done: HashSet::new(),
            log: VecDeque::new(),
        }
    }

    pub fn observe(
        &mut self,
        graph: &ProcessGraph<'_>,
        auto: bool,
        locale: Locale,
    ) -> Vec<AddonAction> {
        self.observe_at(
            Instant::now(),
            crate::procs::now_filetime(),
            graph,
            auto,
            std::process::id(),
            locale,
        )
    }

    /// Deterministic observation step with explicit monotonic `now`, FILETIME `now_ft`,
    /// and self PID `me`.
    pub fn observe_at(
        &mut self,
        now: Instant,
        now_ft: i64,
        graph: &ProcessGraph<'_>,
        auto: bool,
        me: u32,
        locale: Locale,
    ) -> Vec<AddonAction> {
        let procs = graph.procs();
        let mut out = self.platform.poll_actions();
        if !out.is_empty() {
            self.platform.refresh_status_now();
        }
        self.status = self.platform.poll_status();
        if self
            .scanned
            .is_some_and(|t| now.saturating_duration_since(t) < SCAN_EVERY)
        {
            return out;
        }
        self.scanned = Some(now);
        self.update_rapl(now);

        let live: HashSet<u32> = procs.iter().map(|p| p.pid).collect();
        self.marks.retain(|pid, _| live.contains(pid));
        for p in procs {
            let m = self.marks.entry(p.pid).or_insert(Marks {
                created: p.create_time,
                marks: VecDeque::new(),
            });
            if m.created != p.create_time {
                m.created = p.create_time;
                m.marks.clear();
            }
            if m.marks
                .back()
                .is_none_or(|(t, _)| now.saturating_duration_since(*t) >= MARK_EVERY)
            {
                m.marks.push_back((now, p.cpu_secs));
            }
            while m.marks.len() >= 2
                && now.saturating_duration_since(m.marks[1].0) >= Duration::from_secs(RECENT_SPAN)
            {
                m.marks.pop_front();
            }
        }
        let cpu: HashMap<u32, f64> = procs.iter().map(|p| (p.pid, p.cpu_secs)).collect();
        let marks = &self.marks;
        let rate = |pid: u32| -> Option<(f64, u64)> {
            let (t, c) = *marks.get(&pid)?.marks.front()?;
            let span = now.saturating_duration_since(t).as_secs_f64();
            if span < 1.0 {
                return None;
            }
            Some((((cpu.get(&pid)? - c) / span).max(0.0), span as u64))
        };
        let lin = graph.lineage();
        self.rows = build_rows(procs, &lin, &rate, now_ft);

        let alive: HashSet<(u32, i64)> = procs.iter().map(|p| (p.pid, p.create_time)).collect();
        self.auto_done.retain(|k| alive.contains(k));
        if auto && now.saturating_duration_since(self.born) >= Duration::from_secs(RECENT_SPAN) {
            let created: HashMap<u32, i64> = procs.iter().map(|p| (p.pid, p.create_time)).collect();
            let mut kill = Vec::new();
            let mut lines = Vec::new();
            for r in auto_targets(&self.rows, me) {
                let key = (r.pid, created.get(&r.pid).copied().unwrap_or_default());
                if !self.auto_done.insert(key) {
                    continue;
                }
                kill.extend(r.kill.iter().copied());
                lines.push(match locale {
                    Locale::English => format!(
                        "killed {} (PID {}): {:.1} core avg over {}, no owner",
                        r.label,
                        r.pid,
                        r.life,
                        fmt_age(r.age)
                    ),
                    _ => format!(
                        "matou {} (PID {}): {} núcleo de média em {}, sem dono",
                        r.label,
                        r.pid,
                        cores(r.life, locale),
                        fmt_age(r.age)
                    ),
                });
                self.platform.log_auto_kill(&format!(
                    "calor: matou largado {} pid={} cores={:.2} age={}s cmd={}",
                    r.label,
                    r.pid,
                    r.life,
                    r.age,
                    r.cmdline.chars().take(200).collect::<String>()
                ));
            }
            for l in lines {
                self.log.push_front((SystemTime::now(), l));
            }
            self.log.truncate(LOG_MAX);
            if !kill.is_empty() {
                out.push(AddonAction::Kill(kill));
            }
        }
        out
    }

    #[cfg(test)]
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    #[cfg(test)]
    pub fn watts(&self) -> Option<f64> {
        self.watts
    }

    fn update_rapl(&mut self, now: Instant) {
        if self.rapl_denied {
            return;
        }
        match self.platform.read_rapl_energy() {
            RaplReading::EnergyUj(e) => {
                if let Some((t, prev)) = self.rapl {
                    let dt = now.saturating_duration_since(t).as_secs_f64();
                    if e >= prev && dt > 0.5 {
                        self.watts = Some((e - prev) as f64 / 1e6 / dt);
                    }
                }
                self.rapl = Some((now, e));
            }
            RaplReading::Denied => {
                self.rapl_denied = true;
            }
            RaplReading::Unsupported => {}
        }
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        locale: Locale,
        hw: &HwTemp,
        auto: &mut bool,
    ) -> Vec<AddonAction> {
        let mut out = self.platform.poll_actions();
        if !out.is_empty() {
            self.platform.refresh_status_now();
        }
        let en = locale == Locale::English;
        crate::kit::intro(ui, locale.text(
            "Quem está esquentando o PC agora e quem gira há horas sem ninguém usando. Largado é o que ficou pendurado no systemd depois que o terminal ou agente que abriu saiu: pode matar sem dó.",
            "What is heating the PC right now and what has been spinning for hours with nobody using it. Left behind means it was left hanging on systemd after the terminal or agent that started it exited: safe to kill.",
        ));
        ui.add_space(6.0);
        self.header(ui, locale, hw);
        ui.add_space(8.0);

        let detached: Vec<u32> = self
            .rows
            .iter()
            .filter(|r| r.class == Class::Detached)
            .flat_map(|r| r.kill.iter().copied())
            .collect();
        let n_detached = self
            .rows
            .iter()
            .filter(|r| r.class == Class::Detached)
            .count();
        crate::kit::toolbar(ui, |ui| {
            if ui
                .checkbox(auto, locale.text("Matar largados sozinho", "Kill left-behind ones automatically"))
                .on_hover_text(locale.text(
                    "Largado com 2 h ou mais de vida, 0,8 núcleo de média e ainda girando, sem janela e fora da sessão (Hyprland, barra, áudio, o próprio RamDog). Cada morte fica registrada aqui embaixo e no log.",
                    "Left-behind process at least 2 h old, averaging 0.8 core and still spinning, with no window and outside the session (Hyprland, bar, audio, RamDog itself). Every kill is listed below and in the log.",
                ))
                .changed()
            {
                out.push(AddonAction::Toast(
                    if *auto {
                        locale.text("Largados quentes morrem sozinhos a partir de agora", "Hot left-behind processes will be killed automatically")
                    } else {
                        locale.text("Morte automática desligada", "Automatic kill turned off")
                    }
                    .into(),
                    false,
                ));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.confirm == Some(0) && !detached.is_empty() {
                    if ui
                        .add(crate::kit::button(locale.text("Cancelar", "Cancel")))
                        .clicked()
                    {
                        self.confirm = None;
                    }
                    let label = if en {
                        format!("Confirm: kill {n_detached} left behind")
                    } else {
                        format!("Confirmar: matar {n_detached} largado(s)")
                    };
                    if ui.add(crate::kit::danger(&label)).clicked() {
                        out.push(AddonAction::Kill(detached.clone()));
                        self.confirm = None;
                    }
                } else {
                    let label = if en {
                        format!("Kill all left behind ({n_detached})")
                    } else {
                        format!("Matar todos os largados ({n_detached})")
                    };
                    if ui
                        .add_enabled(!detached.is_empty(), crate::kit::primary(&label))
                        .clicked()
                    {
                        self.confirm = Some(0);
                    }
                }
            });
        });
        ui.add_space(6.0);

        if self.born.elapsed() < SCAN_EVERY + Duration::from_secs(1) && self.rows.is_empty() {
            ui.label(crate::kit::muted(
                locale.text("lendo processos…", "reading processes…"),
            ));
            ui.ctx().request_repaint_after(Duration::from_secs(1));
            return out;
        }

        let rows = self.rows.clone();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for class in [Class::Detached, Class::Service, Class::InUse] {
                    let group: Vec<&Row> = rows.iter().filter(|r| r.class == class).collect();
                    let (title, color, hint) = match class {
                        Class::Detached => (
                            locale.text("Largado", "Left behind"),
                            Color32::from_rgb(230, 120, 120),
                            locale.text("Quem abriu já saiu. Matar leva o processo e o que roda embaixo dele.", "Whoever started it is gone. Killing takes the process and everything below it."),
                        ),
                        Class::Service => (
                            locale.text("Serviço", "Service"),
                            Color32::from_rgb(230, 170, 90),
                            locale.text("Processo principal de uma unit do systemd. Matar não adianta (ele volta): parar e mascarar.", "Main process of a systemd unit. Killing does not help (it comes back): stop and mask."),
                        ),
                        Class::InUse => (
                            locale.text("Em uso", "In use"),
                            Color32::from_rgb(120, 200, 140),
                            locale.text("Tem janela, é sessão de agente ou quem abriu ainda está vivo. Matar pede confirmação.", "Has a window, is an agent session, or its opener is still alive. Killing asks for confirmation."),
                        ),
                    };
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{title} · {}", group.len()))
                                .strong()
                                .color(color),
                        );
                        ui.label(crate::kit::muted(hint));
                    });
                    ui.add_space(4.0);
                    if group.is_empty() {
                        ui.label(crate::kit::muted(
                            locale.text("nada aqui agora", "nothing here right now"),
                        ));
                    }
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for r in group {
                        self.row(ui, r, locale, &mut out);
                    }
                    ui.add_space(10.0);
                }

                if !self.log.is_empty() {
                    ui.label(
                        RichText::new(locale.text("Mortos sozinhos", "Killed automatically"))
                            .strong(),
                    );
                    ui.add_space(4.0);
                    for (when, line) in &self.log {
                        let ago = when.elapsed().map(|d| d.as_secs()).unwrap_or(0);
                        ui.label(crate::kit::muted(&if en {
                            format!("{} ago · {line}", fmt_age(ago))
                        } else {
                            format!("há {} · {line}", fmt_age(ago))
                        }));
                    }
                }
            });
        out
    }

    fn row(&mut self, ui: &mut egui::Ui, r: &Row, locale: Locale, out: &mut Vec<AddonAction>) {
        let en = locale == Locale::English;
        crate::kit::row(ui, |ui| {
            ui.horizontal(|ui| {
                let recent = match r.recent {
                    Some((c, s)) if s >= 60 => {
                        if en {
                            format!("{} core last {}", cores(c, locale), fmt_age(s))
                        } else {
                            format!("{} núcleo nos últimos {}", cores(c, locale), fmt_age(s))
                        }
                    }
                    _ => locale.text("medindo o recente…", "measuring recent…").into(),
                };
                let whose = match (r.class, &r.unit, &r.opener) {
                    (Class::Service, Some(u), _) => u.clone(),
                    (_, _, Some(o)) if en => format!("opened by {o}"),
                    (_, _, Some(o)) => format!("aberto por {o}"),
                    (Class::Detached, _, _) => locale.text("sem dono acima", "no owner above").into(),
                    _ if r.session => locale.text("aberto pela sessão", "opened by the session").into(),
                    _ if r.window => locale.text("com janela", "has a window").into(),
                    _ => String::new(),
                };
                let sub = if en {
                    format!("PID {} · {} old · {whose}", r.pid, fmt_age(r.age))
                } else {
                    format!("PID {} · {} de vida · {whose}", r.pid, fmt_age(r.age))
                };
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.add(egui::Label::new(RichText::new(&r.label).size(13.0)).truncate())
                        .on_hover_text(&r.cmdline);
                    ui.add(egui::Label::new(crate::kit::muted(&sub)).truncate())
                        .on_hover_text(&r.cmdline);
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let confirming = self.confirm == Some(r.pid);
                    match r.class {
                        Class::Detached => {
                            if ui
                                .add(crate::kit::danger(locale.text("Matar", "Kill")))
                                .clicked()
                            {
                                out.push(AddonAction::Kill(r.kill.clone()));
                            }
                        }
                        Class::Service | Class::InUse if confirming => {
                            if ui
                                .add(crate::kit::button(locale.text("Cancelar", "Cancel")))
                                .clicked()
                            {
                                self.confirm = None;
                            }
                            let label = if r.class == Class::Service {
                                locale.text("Confirmar: parar e mascarar", "Confirm: stop and mask")
                            } else {
                                locale.text("Confirmar: matar", "Confirm: kill")
                            };
                            if ui.add(crate::kit::danger(label)).clicked() {
                                self.confirm = None;
                                match &r.unit {
                                    Some(u) if r.class == Class::Service => {
                                        self.platform.stop_service(u.clone(), r.user_unit, locale)
                                    }
                                    _ => out.push(AddonAction::Kill(r.kill.clone())),
                                }
                            }
                        }
                        Class::Service => {
                            if ui
                                .add(crate::kit::button(
                                    locale.text("Parar e mascarar", "Stop and mask"),
                                ))
                                .on_hover_text(locale.text(
                                    "systemctl stop + mask: não sobe de novo nem no próximo boot. Unit de sistema usa sudo -n.",
                                    "systemctl stop + mask: it will not start again, not even on the next boot. System units use sudo -n.",
                                ))
                                .clicked()
                            {
                                self.confirm = Some(r.pid);
                            }
                        }
                        Class::InUse => {
                            if ui
                                .add(crate::kit::button(locale.text("Matar…", "Kill…")))
                                .clicked()
                            {
                                self.confirm = Some(r.pid);
                            }
                        }
                    }
                    ui.add_space(6.0);
                    let color = heat_color(r.hot());
                    crate::kit::badge(ui, &recent, color);
                    crate::kit::badge(
                        ui,
                        &if en {
                            format!("{} core avg", cores(r.life, locale))
                        } else {
                            format!("{} núcleo de média", cores(r.life, locale))
                        },
                        heat_color(r.life),
                    );
                });
            });
        });
    }

    fn header(&mut self, ui: &mut egui::Ui, locale: Locale, hw: &HwTemp) {
        let en = locale == Locale::English;
        let s = self.status.clone();
        let fan_rpm = hw.cpu_fan_rpm();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let temp = hw.cpu_temp.filter(|t| *t > 0.0);
            crate::kit::badge(
                ui,
                &temp.map_or("CPU – °C".into(), |t| format!("CPU {t:.0} °C")),
                temp.map_or(MUTED, |t| {
                    if t >= 85.0 {
                        Color32::from_rgb(230, 100, 100)
                    } else if t >= 75.0 {
                        Color32::from_rgb(230, 170, 90)
                    } else {
                        Color32::from_rgb(120, 200, 140)
                    }
                }),
            )
            .on_hover_text("Tctl (k10temp)");
            crate::kit::badge(
                ui,
                &fan_rpm.map_or(
                    locale.text("ventoinha – rpm", "fan – rpm").into(),
                    |r| format!("{} {r} rpm", locale.text("ventoinha", "fan")),
                ),
                MUTED,
            );
            match self.watts {
                Some(w) => {
                    crate::kit::badge(ui, &format!("{w:.0} W"), MUTED)
                        .on_hover_text(locale.text("Pacote da CPU (RAPL)", "CPU package (RAPL)"));
                }
                None if self.rapl_denied => {
                    crate::kit::badge(ui, "– W", MUTED).on_hover_text(locale.text(
                        "A potência do pacote (RAPL) só é legível como root nesta máquina.",
                        "Package power (RAPL) is only readable as root on this machine.",
                    ));
                }
                None => {}
            }
            if let Some(k) = s.clock_khz {
                crate::kit::badge(
                    ui,
                    &if en {
                        format!("avg clock {}", ghz(k, locale))
                    } else {
                        format!("clock médio {}", ghz(k, locale))
                    },
                    MUTED,
                );
            }
        });
        if !s.quiet_supported {
            return;
        }
        ui.add_space(6.0);
        let on = s.teto == Some(true) && s.calma == Some(true);
        let any = s.teto == Some(true) || s.calma == Some(true);
        crate::kit::row(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    let teto = match (s.teto, s.cap_khz) {
                        (Some(true), Some(k)) => {
                            let max = s.max_khz.map(|m| ghz(m, locale)).unwrap_or_default();
                            let alvo = s
                                .alvo
                                .map(|a| format!(" · {} {a} °C", locale.text("alvo", "target")))
                                .unwrap_or_default();
                            if en {
                                format!("CPU cap: on · {} of {max}{alvo}", ghz(k, locale))
                            } else {
                                format!("Teto da CPU: ligado · {} de {max}{alvo}", ghz(k, locale))
                            }
                        }
                        (Some(true), None) => {
                            locale.text("Teto da CPU: ligado", "CPU cap: on").into()
                        }
                        _ => locale
                            .text("Teto da CPU: desligado (boost cheio)", "CPU cap: off (full boost)")
                            .into(),
                    };
                    let calma = match (s.calma, s.pwm) {
                        (Some(true), Some(p)) => {
                            let pct = p as f64 * 100.0 / 255.0;
                            if en {
                                format!("Quiet fan: on · PWM {pct:.0}%")
                            } else {
                                format!("Ventoinha calma: ligada · PWM {pct:.0}%")
                            }
                        }
                        (Some(true), None) => {
                            locale.text("Ventoinha calma: ligada", "Quiet fan: on").into()
                        }
                        _ => locale
                            .text(
                                "Ventoinha calma: desligada (curva da BIOS)",
                                "Quiet fan: off (BIOS curve)",
                            )
                            .into(),
                    };
                    ui.label(RichText::new(teto).size(12.5));
                    ui.label(RichText::new(calma).size(12.5));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !self.platform.busy() {
                        let (label, btn) = if on {
                            (
                                locale.text("Modo silencioso: ligado", "Quiet mode: on"),
                                crate::kit::primary as fn(&str) -> egui::Button<'static>,
                            )
                        } else {
                            (
                                locale.text("Modo silencioso: desligado", "Quiet mode: off"),
                                crate::kit::button as fn(&str) -> egui::Button<'static>,
                            )
                        };
                        if ui
                            .add(btn(label))
                            .on_hover_text(locale.text(
                                "Liga ou desliga cpu-teto e ventoinha-calma juntos (sudo -n systemctl enable/disable --now).",
                                "Turns cpu-teto and ventoinha-calma on or off together (sudo -n systemctl enable/disable --now).",
                            ))
                            .clicked()
                        {
                            self.platform.toggle_quiet_mode(!any, locale);
                        }
                    } else {
                        ui.spinner();
                        ui.ctx().request_repaint_after(Duration::from_millis(200));
                    }
                });
            });
            if s.calma == Some(true) && hw.stab.on {
                ui.colored_label(
                    Color32::from_rgb(230, 170, 90),
                    locale.text(
                        "O ESTABILIZAR de Sensores e ventoinhas também está mexendo nas ventoinhas: os dois brigam pelo mesmo PWM. Desligue um deles.",
                        "STABILIZE in Sensors & fans is also driving the fans: both fight over the same PWM. Turn one of them off.",
                    ),
                );
            }
        });
        ui.ctx().request_repaint_after(Duration::from_secs(2));
    }
}

fn cores(c: f64, locale: Locale) -> String {
    let s = format!("{c:.1}");
    if locale == Locale::English {
        s
    } else {
        s.replace('.', ",")
    }
}

fn ghz(khz: u64, locale: Locale) -> String {
    cores(khz as f64 / 1e6, locale) + " GHz"
}

fn heat_color(c: f64) -> Color32 {
    if c >= 0.8 {
        Color32::from_rgb(230, 100, 100)
    } else if c >= 0.4 {
        Color32::from_rgb(230, 170, 90)
    } else {
        MUTED
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::categories::Category;
    use crate::procs::Launcher;

    #[derive(Default)]
    struct FakePlatform {
        status: HostStatus,
        rapl: VecDeque<RaplReading>,
    }

    impl HeatPlatform for FakePlatform {
        fn poll_status(&mut self) -> HostStatus {
            self.status.clone()
        }
        fn refresh_status_now(&mut self) {}
        fn read_rapl_energy(&mut self) -> RaplReading {
            self.rapl.pop_front().unwrap_or(RaplReading::Unsupported)
        }
        fn poll_actions(&mut self) -> Vec<AddonAction> {
            Vec::new()
        }
        fn busy(&self) -> bool {
            false
        }
        fn toggle_quiet_mode(&mut self, _on: bool, _locale: Locale) {}
        fn stop_service(&mut self, _unit: String, _user: bool, _locale: Locale) {}
        fn log_auto_kill(&self, _line: &str) {}
    }

    fn proc(pid: u32, ppid: u32, name: &str) -> ProcInfo {
        ProcInfo {
            pid,
            ppid,
            raw_ppid: ppid,
            name: name.into(),
            name_lower: name.to_lowercase(),
            exe_path: format!("/usr/bin/{name}"),
            cmdline: name.into(),
            create_time: pid as i64,
            ..Default::default()
        }
    }

    /// 10 h old, 9.5 h CPU.
    fn burning(pid: u32, ppid: u32, name: &str) -> ProcInfo {
        let mut p = proc(pid, ppid, name);
        p.create_time = -10 * 3600 * 10_000_000;
        p.cpu_secs = 9.5 * 3600.0;
        p
    }

    fn rows(procs: &[ProcInfo], rate: &dyn Fn(u32) -> Option<(f64, u64)>) -> Vec<Row> {
        let lin = crate::process_graph::lineage(procs, &|p| p.pid == 1, &|_| Category::Other);
        build_rows(procs, &lin, rate, 0)
    }

    #[test]
    fn script_behind_two_shells_is_left_behind_and_auto_killable() {
        let mut py = burning(53, 52, "python3");
        py.cmdline =
            "python3 -c import glob; glob.glob('**/bench_fila*.py', recursive=True)".into();
        let procs = [
            proc(1, 0, "systemd"),
            proc(5, 1, "systemd"),
            proc(50, 5, "bash"),
            proc(52, 50, "bash"),
            py,
        ];
        let rows = rows(&procs, &|pid| {
            Some((if pid == 53 { 1.0 } else { 0.0 }, 900))
        });
        let r = rows.iter().find(|r| r.pid == 53).unwrap();
        assert_eq!(r.class, Class::Detached);
        assert_eq!(auto_targets(&rows, 9999).len(), 1);
        assert!(
            auto_targets(&rows, 53).is_empty(),
            "never auto-kills RamDog itself"
        );
    }

    #[test]
    fn service_main_is_service_and_script_left_in_its_cgroup_is_left_behind() {
        let mut main = burning(40, 5, "localsearch-3");
        main.create_time -= 10_000_000;
        main.launcher.unit = Some("localsearch-3.service".into());
        let mut py = burning(41, 5, "python3");
        py.launcher.unit = Some("localsearch-3.service".into());
        let procs = [proc(1, 0, "systemd"), proc(5, 1, "systemd"), main, py];
        let rows = rows(&procs, &|_| None);
        let main = rows.iter().find(|r| r.pid == 40).unwrap();
        assert_eq!(main.class, Class::Service);
        assert_eq!(main.unit.as_deref(), Some("localsearch-3.service"));
        assert_eq!(
            rows.iter().find(|r| r.pid == 41).unwrap().class,
            Class::Detached
        );
        assert!(
            auto_targets(&rows, 9999).is_empty(),
            "without measured recent CPU, nothing is auto-killed"
        );
    }

    #[test]
    fn under_a_live_terminal_or_with_a_window_is_in_use() {
        let mut term = proc(10, 1, "foot");
        term.has_window = true;
        let mut game = burning(20, 5, "wow");
        game.has_window = true;
        let mut agent = burning(30, 5, "claude");
        agent.launcher = Launcher {
            agent: Some("Claude Code".into()),
            ..Default::default()
        };
        let procs = [
            proc(1, 0, "systemd"),
            proc(5, 1, "systemd"),
            term,
            proc(11, 10, "bash"),
            burning(12, 11, "cargo"),
            game,
            agent,
            burning(60, 5, "hyprland"),
        ];
        let rows = rows(&procs, &|_| Some((1.0, 900)));
        for pid in [12, 20, 30, 60] {
            let r = rows.iter().find(|r| r.pid == pid).unwrap();
            assert_eq!(r.class, Class::InUse, "{} should be in use", r.label);
        }
        assert!(auto_targets(&rows, 9999).is_empty());
    }

    #[test]
    fn quiet_process_does_not_show_up() {
        let mut calm = proc(70, 5, "python3");
        calm.create_time = -10 * 3600 * 10_000_000;
        calm.cpu_secs = 120.0;
        let procs = [proc(1, 0, "systemd"), proc(5, 1, "systemd"), calm];
        assert!(rows(&procs, &|_| Some((0.0, 900))).is_empty());
        let mut hot = proc(80, 5, "node");
        hot.create_time = -15 * 60 * 10_000_000;
        hot.cpu_secs = 60.0;
        let procs = [proc(1, 0, "systemd"), proc(5, 1, "systemd"), hot];
        let rows = rows(&procs, &|_| Some((0.9, 700)));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].class, Class::Detached);
    }

    #[test]
    fn observe_at_tracks_sliding_window_rapl_watts_pid_reuse_and_auto_kill_dedup() {
        let mut plat = FakePlatform::default();
        // 100 J over 10 s -> 10 W
        plat.rapl
            .push_back(RaplReading::EnergyUj(1_000_000_000));
        plat.rapl
            .push_back(RaplReading::EnergyUj(1_100_000_000));
        plat.rapl.push_back(RaplReading::Denied);

        let t0 = Instant::now();
        let mut heat = HeatTracker::with_platform(plat, t0);
        let now_ft = 0i64;

        let make_procs = |cpu_secs: f64, created: i64| {
            let mut py = burning(53, 5, "python3");
            py.create_time = created;
            py.cpu_secs = cpu_secs;
            vec![proc(1, 0, "systemd"), proc(5, 1, "systemd"), py]
        };

        // Tick 0 at t0: records baseline mark (cpu=34200s) and first RAPL reading.
        let p0 = make_procs(9.5 * 3600.0, -10 * 3600 * 10_000_000);
        let g0 = ProcessGraph::build(&p0, &|p| p.pid == 1, &|_| Category::Other);
        let a0 = heat.observe_at(t0, now_ft, &g0, true, 9999, Locale::English);
        assert!(a0.is_empty(), "cannot auto-kill before RECENT_SPAN elapsed");
        assert!(heat.watts().is_none());

        // Tick 1 at t0 + 10s: RAPL delta yields 10 W.
        let p1 = make_procs(9.5 * 3600.0 + 10.0, -10 * 3600 * 10_000_000);
        let g1 = ProcessGraph::build(&p1, &|p| p.pid == 1, &|_| Category::Other);
        let a1 = heat.observe_at(
            t0 + Duration::from_secs(10),
            now_ft,
            &g1,
            true,
            9999,
            Locale::English,
        );
        assert!(a1.is_empty());
        assert!((heat.watts().unwrap() - 10.0).abs() < 1e-3);

        // Tick 2 at t0 + 620s (past RECENT_SPAN=600s): 1.0 core sustained -> auto-kills ONCE!
        let p2 = make_procs(9.5 * 3600.0 + 620.0, -10 * 3600 * 10_000_000);
        let g2 = ProcessGraph::build(&p2, &|p| p.pid == 1, &|_| Category::Other);
        let a2 = heat.observe_at(
            t0 + Duration::from_secs(620),
            now_ft,
            &g2,
            true,
            9999,
            Locale::English,
        );
        assert_eq!(a2.len(), 1);
        assert!(matches!(&a2[0], AddonAction::Kill(pids) if pids == &vec![53]));
        assert!(heat.rapl_denied);

        // Tick 3 at t0 + 630s: still alive while dying -> auto_done prevents duplicate kill!
        let p3 = make_procs(9.5 * 3600.0 + 630.0, -10 * 3600 * 10_000_000);
        let g3 = ProcessGraph::build(&p3, &|p| p.pid == 1, &|_| Category::Other);
        let a3 = heat.observe_at(
            t0 + Duration::from_secs(630),
            now_ft,
            &g3,
            true,
            9999,
            Locale::English,
        );
        assert!(a3.is_empty(), "auto_done must prevent duplicate kill");

        // Tick 4 at t0 + 640s: PID 53 recycled with a new create_time -> marks reset (recent=None)!
        let p4 = make_procs(9.5 * 3600.0, -9 * 3600 * 10_000_000);
        let g4 = ProcessGraph::build(&p4, &|p| p.pid == 1, &|_| Category::Other);
        let a4 = heat.observe_at(
            t0 + Duration::from_secs(640),
            now_ft,
            &g4,
            true,
            9999,
            Locale::English,
        );
        assert!(a4.is_empty());
        assert_eq!(heat.rows()[0].recent, None);
    }
}
