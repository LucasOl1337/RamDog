//! Thermal addon: hardware sensor cards, SuperIO/hwmon fan controls, STABILIZE curve,
//! and the mini-HUD fan strip.
//!
//! All hardware reads and writes happen in the platform helper (`hwtemp` / `fans_linux`);
//! this module owns only UI state (local slider edit grace, optimistic STABILIZE toggle
//! confirmation) and presentation.

use std::collections::HashMap;
use std::time::Instant;

use egui::{Align, Color32, Layout, RichText, Stroke, Vec2};

use crate::config::Locale;
use crate::hwtemp::{FanRow, HwCmd, HwTemp, SensorRow};
use crate::kit::{
    ACCENT, ACCENT_BG, BG, LINE, MUTED, SURFACE, THERM_STAB_BG, THERM_STAB_FG, THERM_WARN_BG,
    THERM_WARN_FG,
};

/// Temperature reading for a top-level meter card.
pub enum Temp {
    /// Meter has no temperature sensor (disk).
    None,
    C(u32),
    Missing(String),
}

pub fn load_color(frac: f32) -> Color32 {
    if frac > 0.9 {
        Color32::from_rgb(222, 92, 84)
    } else if frac > 0.75 {
        Color32::from_rgb(226, 166, 72)
    } else {
        Color32::from_rgb(92, 178, 122)
    }
}

pub fn temp_color(c: u32) -> Color32 {
    if c >= 85 {
        Color32::from_rgb(222, 92, 84)
    } else if c >= 70 {
        Color32::from_rgb(226, 166, 72)
    } else {
        Color32::from_rgb(92, 178, 122)
    }
}

pub fn cpu_temp(hw: &HwTemp, is_admin: bool, locale: Locale) -> Temp {
    match hw.cpu_temp {
        Some(t) => Temp::C(t.round() as u32),
        None if cfg!(target_os = "macos") => Temp::Missing(
            locale
                .text(
                    "Temperatura de CPU no macOS ainda não está ligada.",
                    "CPU temperature on macOS is not wired up yet.",
                )
                .into(),
        ),
        None if cfg!(target_os = "linux") => Temp::Missing(
            locale
                .text(
                    "Sem sensor de CPU em /sys/class/hwmon (coretemp, k10temp ou zenpower).",
                    "No CPU sensor in /sys/class/hwmon (coretemp, k10temp, or zenpower).",
                )
                .into(),
        ),
        None if !is_admin => Temp::Missing(
            locale
                .text(
                    "Temperatura de CPU precisa de admin: o sensor Tctl só responde por driver de hardware. Volte ao modo completo e use ⬆ Admin.",
                    "CPU temperature requires admin rights: the Tctl sensor is exposed by a hardware driver. Return to full view and use ⬆ Admin.",
                )
                .into(),
        ),
        None => Temp::Missing(
            locale
                .text(
                    "Temperatura indisponível: hwtemp.exe não está ao lado do ramdog.exe, ou a placa-mãe não tem sensor suportado.",
                    "Temperature unavailable: hwtemp.exe is not beside ramdog.exe, or the motherboard has no supported sensor.",
                )
                .into(),
        ),
    }
}

pub fn ram_temp(hw: &HwTemp, is_admin: bool, locale: Locale) -> Temp {
    match hw.ram_max() {
        Some(t) => Temp::C(t.round() as u32),
        None if cfg!(target_os = "linux") => Temp::Missing(
            locale
                .text(
                    "Nenhum pente expõe sensor no hwmon (spd5118/jc42). Sem isso o RamDog não inventa °C.",
                    "No memory module exposes a sensor in hwmon (spd5118/jc42). RamDog will not invent a temperature.",
                )
                .into(),
        ),
        None if cfg!(target_os = "macos") => Temp::Missing(
            locale
                .text(
                    "Temperatura de RAM no macOS ainda não está ligada.",
                    "RAM temperature on macOS is not wired up yet.",
                )
                .into(),
        ),
        None if !is_admin => Temp::Missing(
            locale
                .text(
                    "Temperatura dos pentes precisa de admin (leitura SMBus).",
                    "Memory temperature requires admin rights (SMBus reading).",
                )
                .into(),
        ),
        None => Temp::Missing(
            locale
                .text(
                    "Nenhum pente desta máquina expõe sensor de temperatura.",
                    "No memory module on this machine exposes a temperature sensor.",
                )
                .into(),
        ),
    }
}

pub fn sensor_label(name: &str, locale: Locale) -> &str {
    match name {
        "Temperature" => locale.text("Temperatura", "Temperature"),
        "Load" => locale.text("Utilização", "Load"),
        other => other,
    }
}

/// Stateful Thermal addon owning slider edit hysteresis and optimistic STABILIZE state.
#[derive(Default)]
pub struct Thermal {
    /// Local slider value per fan + last edit timestamp (held ~2.5 s so the slider does
    /// not snap back before the helper applies and reports the new PWM).
    edit: HashMap<String, (f32, Instant)>,
    /// Optimistic STABILIZE state while waiting up to 3 s for hardware helper confirmation.
    stab_pending: Option<(bool, Instant)>,
}

impl Thermal {
    pub fn new() -> Self {
        Self::default()
    }

    /// Effective STABILIZE state from the UI's perspective: pending user click while
    /// confirmation is in flight (<= 3 s), otherwise the helper-reported state.
    pub fn stab_on(&mut self, hw: &HwTemp, now: Instant) -> bool {
        let reported = hw.stab.on;
        match self.stab_pending {
            Some((want, at))
                if reported != want && now.saturating_duration_since(at).as_secs_f32() <= 3.0 =>
            {
                want
            }
            Some(_) => {
                self.stab_pending = None;
                reported
            }
            None => reported,
        }
    }

    /// Toggle the STABILIZE curve via `cmd`. Returns `true` when a command was sent and
    /// the caller should force an immediate sample refresh.
    pub fn toggle_stab(&mut self, hw: &HwTemp, cmd: Option<&HwCmd>, now: Instant) -> bool {
        let want = !self.stab_on(hw, now);
        if let Some(c) = cmd {
            c.send(if want { "stab on" } else { "stab off" });
            self.edit.clear();
            self.stab_pending = Some((want, now));
            return true;
        }
        false
    }

    /// Mini-HUD fan strip: one-click STABILIZE button + compact spinning RPM readout.
    /// Returns `true` if a hardware command was sent and a sample refresh should be forced.
    pub fn ui_mini_fans(
        &mut self,
        ui: &mut egui::Ui,
        hw: &HwTemp,
        cmd: Option<&HwCmd>,
        locale: Locale,
    ) -> bool {
        let now = Instant::now();
        let held = hw.stab.held;
        let stab_on = self.stab_on(hw, now);
        let has_fans = !hw.fans.is_empty();
        let (label, bg, fg) = if !has_fans {
            (
                locale.text("ESTABILIZAR", "STABILIZE").to_owned(),
                SURFACE,
                MUTED,
            )
        } else if !stab_on {
            (
                locale.text("ESTABILIZAR", "STABILIZE").to_owned(),
                ACCENT_BG,
                ACCENT,
            )
        } else if held > 50.5 {
            (format!("FANS {held:.0}%"), THERM_WARN_BG, THERM_WARN_FG)
        } else {
            ("FANS 50%".to_owned(), THERM_STAB_BG, THERM_STAB_FG)
        };
        let tip = if !has_fans && cfg!(target_os = "linux") {
            locale.text(
                "Abra Temperatura → Sensores e ventoinhas e ative o controle de ventoinhas.",
                "Open Temperature → Sensors & fans and enable fan control.",
            )
        } else if !has_fans {
            locale.text(
                "Controle de fans indisponível: precisa de admin e do hwtemp.exe ao lado do ramdog.exe.",
                "Fan control is unavailable: it needs admin rights and hwtemp.exe beside ramdog.exe.",
            )
        } else if stab_on {
            locale.text(
                "Curva do TempHUD ligada. Clique para devolver os fans à BIOS.",
                "TempHUD curve is enabled. Click to return fans to BIOS.",
            )
        } else {
            locale.text(
                "Trava os fans SuperIO em 50% e sobe em rampa a partir de 80°C (100% aos 92°C). Clicar de novo devolve à BIOS.",
                "Locks SuperIO fans at 50% and ramps from 80°C (100% at 92°C). Click again to return to BIOS.",
            )
        };
        let mut force_sample = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 7.0;
            let btn = egui::Button::new(RichText::new(label).strong().size(11.0).color(fg))
                .fill(bg)
                .stroke(Stroke::new(1.0_f32, fg.gamma_multiply(0.6)))
                .corner_radius(4.0)
                .min_size(Vec2::new(108.0, 20.0));
            if ui.add_enabled(has_fans, btn).on_hover_text(tip).clicked() {
                force_sample = self.toggle_stab(hw, cmd, now);
            }
            let spinning: Vec<&FanRow> = hw
                .fans
                .iter()
                .filter(|f| f.rpm.unwrap_or(0.0) > 0.0)
                .collect();
            if spinning.is_empty() {
                if has_fans {
                    ui.label(
                        RichText::new(locale.text("fans parados", "fans idle"))
                            .color(MUTED)
                            .size(10.5),
                    );
                }
                return;
            }
            let shown: Vec<String> = spinning
                .iter()
                .take(4)
                .map(|f| format!("{:.0}", f.rpm.unwrap_or(0.0)))
                .collect();
            let mut detail = String::new();
            for f in &spinning {
                let pct = f
                    .pct
                    .map(|p| format!("{p:.0}%"))
                    .unwrap_or_else(|| "–".into());
                let mode = if f.guard {
                    locale.text(" (proteção)", " (protected)")
                } else if f.auto {
                    " (BIOS)"
                } else {
                    ""
                };
                detail.push_str(&format!(
                    "{}  {}  {:.0} rpm{}\n",
                    f.name,
                    pct,
                    f.rpm.unwrap_or(0.0),
                    mode
                ));
            }
            ui.label(
                RichText::new(format!("{} rpm", shown.join(" · ")))
                    .color(MUTED)
                    .size(10.5),
            )
            .on_hover_text(detail.trim_end().to_string());
        });
        force_sample
    }

    /// Full Thermal addon view: sensor cards + STABILIZE curve + per-fan sliders.
    /// Returns `true` if a hardware command was sent and a sample refresh should be forced.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        hw: &HwTemp,
        cmd: Option<&HwCmd>,
        is_admin: bool,
        locale: Locale,
    ) -> bool {
        let mut force_sample = false;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(8.0);
                if hw.sensors.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        ui.label(
                            RichText::new(
                                locale.text("Sem leitura de sensores", "No sensor readings"),
                            )
                            .strong()
                            .size(15.0),
                        );
                        let why = if cfg!(target_os = "macos") {
                            locale.text(
                                "Sensores e ventoinhas ainda não estão ligados no macOS.",
                                "Sensors & fans are not connected on macOS yet.",
                            )
                        } else if cfg!(target_os = "linux") {
                            locale.text(
                                "Nenhum sensor em /sys/class/hwmon. Sem coretemp/k10temp/zenpower o kernel não expôs temperatura.",
                                "No sensor under /sys/class/hwmon. Without coretemp/k10temp/zenpower, the kernel exposed no temperature.",
                            )
                        } else if !cfg!(windows) {
                            locale.text(
                                "Sensores e ventoinhas dependem do helper hwtemp.exe (LibreHardwareMonitorLib), que não está ao lado do RamDog.",
                                "Sensors & fans need the hwtemp.exe helper (LibreHardwareMonitorLib) next to RamDog.",
                            )
                        } else if cmd.is_none() {
                            locale.text(
                                "hwtemp.exe não foi achado ao lado do ramdog.exe — reinstale com o helper junto.",
                                "hwtemp.exe was not found beside ramdog.exe — reinstall with the helper included.",
                            )
                        } else {
                            locale.text(
                                "O helper subiu mas ainda não reportou. Se persistir: .NET 8 Desktop Runtime ausente, ou placa-mãe sem Super I/O suportado pela LibreHardwareMonitor.",
                                "The helper started but has not reported yet. If it persists: missing .NET 8 Desktop Runtime, or a motherboard without LibreHardwareMonitor-supported Super I/O.",
                            )
                        };
                        ui.label(RichText::new(why).color(MUTED));
                    });
                    return;
                }

                #[cfg(target_os = "linux")]
                {
                    if let Some(error) = &hw.control_error {
                        let display_error = match error.as_str() {
                            "O helper precisa de autenticação administrativa" => locale.text(
                                "O helper precisa de autenticação administrativa",
                                "The fan helper requires administrator authentication",
                            ),
                            "Processo pai indisponível" => locale.text(
                                "Processo pai indisponível",
                                "Parent process unavailable",
                            ),
                            "Driver sem controles PWM graváveis" => locale.text(
                                "Driver sem controles PWM graváveis",
                                "The driver exposes no writable PWM controls",
                            ),
                            "Fan desconhecido" => locale.text("Fan desconhecido", "Unknown fan"),
                            "Comando incompleto" => {
                                locale.text("Comando incompleto", "Incomplete command")
                            }
                            "A faixa manual é 30–100%" => {
                                locale.text("A faixa manual é 30–100%", "Manual range is 30–100%")
                            }
                            "Comando desconhecido" => {
                                locale.text("Comando desconhecido", "Unknown command")
                            }
                            _ => error.as_str(),
                        };
                        ui.colored_label(Color32::LIGHT_RED, display_error);
                    }
                    if !hw.control_ready {
                        if crate::fans_linux::supported() {
                            crate::kit::toolbar(ui, |ui| {
                                if ui
                                    .add(crate::kit::primary(locale.text(
                                        "Ativar controle de ventoinhas",
                                        "Enable fan control",
                                    )))
                                    .on_hover_text(locale.text(
                                        "Usa sudo autorizado ou pede senha (pkexec)",
                                        "Uses authorized sudo or requests password (pkexec)",
                                    ))
                                    .clicked()
                                {
                                    crate::fans_linux::enable();
                                }
                                ui.label(crate::kit::muted(locale.text(
                                    "Um helper separado restaura o controle anterior quando o RamDog fecha. Faixa manual: 30–100%.",
                                    "A separate helper restores the previous control state when RamDog closes. Manual range: 30–100%.",
                                )));
                            });
                        } else {
                            crate::kit::intro(
                                ui,
                                locale.text(
                                    "Rotações disponíveis abaixo. O driver atual não oferece controles PWM graváveis.",
                                    "Read-only fan speeds are shown below. The current driver exposes no writable PWM controls.",
                                ),
                            );
                        }
                    }
                }

                // Sensor cards grouped by hardware in helper-reported order.
                let mut groups: Vec<(&str, Vec<&SensorRow>)> = Vec::new();
                for s in &hw.sensors {
                    match groups.iter_mut().find(|(h, _)| *h == s.hw) {
                        Some((_, rows)) => rows.push(s),
                        None => groups.push((s.hw.as_str(), vec![s])),
                    }
                }
                let ncols = groups.len().clamp(1, 4);
                for chunk in groups.chunks(ncols) {
                    ui.columns(ncols, |cols| {
                        for (col, (hw_name, rows)) in cols.iter_mut().zip(chunk.iter()) {
                            thermal_card(col, hw_name, rows, locale);
                        }
                    });
                    ui.add_space(10.0);
                }

                // Fan control console.
                if !hw.fans.is_empty() {
                    let now = Instant::now();
                    let stab = hw.stab;
                    let stab_on = self.stab_on(hw, now);
                    let cpu = hw.cpu_temp.unwrap_or(0.0);
                    egui::Frame::new()
                        .fill(BG)
                        .corner_radius(crate::kit::ROW_R)
                        .inner_margin(egui::Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(locale.text("CONTROLE DE FANS", "FAN CONTROL"))
                                        .strong()
                                        .color(ACCENT)
                                        .size(11.0),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(locale.text(
                                            "arraste ou digite % · Auto = BIOS · proteção no modo manual: ≥80°C força 100%, solta abaixo de 72°C",
                                            "drag or type % · Auto = BIOS · manual protection: ≥80°C forces 100%, releases below 72°C",
                                        ))
                                        .color(MUTED)
                                        .size(11.0),
                                    );
                                });
                            });
                            ui.add_space(8.0);
                            ui.horizontal_top(|ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(286.0);
                                    let (label, bg, fg) = if !stab_on {
                                        (
                                            locale
                                                .text(
                                                    "ESTABILIZAR  ·  fans conectados em 50%",
                                                    "STABILIZE  ·  connected fans at 50%",
                                                )
                                                .to_owned(),
                                            ACCENT_BG,
                                            ACCENT,
                                        )
                                    } else if stab.held > 50.5 {
                                        let tag = if cpu >= 95.0 {
                                            locale.text("teto térmico", "thermal ceiling")
                                        } else {
                                            locale.text("rampa linear", "linear ramp")
                                        };
                                        (
                                            format!(
                                                "{} {:.0}%  ·  CPU {cpu:.0}°C ({tag})",
                                                locale.text("FANS EM", "FANS AT"),
                                                stab.held
                                            ),
                                            THERM_WARN_BG,
                                            THERM_WARN_FG,
                                        )
                                    } else {
                                        (
                                            format!(
                                                "{} 50%  ·  CPU {cpu:.0}°C",
                                                locale.text("FANS TRAVADOS EM", "FANS LOCKED AT")
                                            ),
                                            THERM_STAB_BG,
                                            THERM_STAB_FG,
                                        )
                                    };
                                    let btn = egui::Button::new(
                                        RichText::new(label).strong().size(13.5).color(fg),
                                    )
                                    .fill(bg)
                                    .stroke(Stroke::new(1.0_f32, fg.gamma_multiply(0.7)))
                                    .corner_radius(6.0)
                                    .min_size(Vec2::new(ui.available_width(), 34.0));
                                    let resp = ui.add(btn).on_hover_text(locale.text(
                                        "Liga/desliga a curva do TempHUD. Só fans conectados (CPU e gabinete) entram na estabilização; bombas e headers sem RPM ficam na BIOS. Clicar de novo (ou fechar o app) devolve os fans controlados à BIOS.",
                                        "Toggles the TempHUD curve. Only connected CPU/case fans are stabilized; pumps and headers with no RPM stay on BIOS control. Closing the app restores the controlled fans to BIOS.",
                                    ));
                                    if resp.clicked() {
                                        force_sample = self.toggle_stab(hw, cmd, now);
                                    }
                                    ui.add_space(4.0);
                                    thermal_curve(ui);
                                    ui.add_space(2.0);
                                    ui.label(
                                        RichText::new(locale.text(
                                            "50% até 80°C, rampa linear até 100% aos 92°C, teto imediato a 95°C. Sobe/desce no máx. 3%/s. Soltar devolve tudo à BIOS.",
                                            "50% to 80°C, linear ramp to 100% at 92°C, immediate ceiling at 95°C. Changes by at most 3%/s. Releasing returns control to BIOS.",
                                        ))
                                        .color(MUTED)
                                        .size(11.0),
                                    );
                                });
                                ui.add_space(8.0);
                                ui.separator();
                                ui.add_space(4.0);
                                ui.vertical(|ui| {
                                    ui.columns(2, |cols| {
                                        for (i, f) in hw.fans.iter().enumerate() {
                                            let col = &mut cols[i % 2];
                                            col.horizontal(|ui| {
                                                let absent = f.rpm.unwrap_or(0.0) <= 0.0;
                                                if absent {
                                                    ui.set_opacity(0.45);
                                                } else if stab_on {
                                                    ui.set_opacity(0.7);
                                                }
                                                ui.scope(|ui| {
                                                    ui.set_width(96.0);
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(
                                                                f.name.replace("System ", "Sys "),
                                                            )
                                                            .size(12.0),
                                                        )
                                                        .truncate(),
                                                    );
                                                });
                                                let helper_pct = f.pct.unwrap_or(50.0);
                                                let editing = self
                                                    .edit
                                                    .get(&f.name)
                                                    .is_some_and(|(_, t)| {
                                                        now.saturating_duration_since(*t)
                                                            .as_secs_f32()
                                                            < 2.5
                                                    });
                                                let mut v = if editing {
                                                    self.edit[&f.name].0
                                                } else {
                                                    helper_pct
                                                };
                                                let fill = if stab_on {
                                                    Color32::from_rgb(30, 74, 60)
                                                } else if f.guard {
                                                    Color32::from_rgb(255, 138, 101)
                                                } else if !f.auto {
                                                    ACCENT
                                                } else {
                                                    Color32::from_rgb(58, 85, 124)
                                                };
                                                ui.visuals_mut().selection.bg_fill = fill;
                                                ui.spacing_mut().slider_width =
                                                    (ui.available_width() - 180.0).max(60.0);
                                                let range = if cfg!(target_os = "linux") {
                                                    30.0..=100.0
                                                } else {
                                                    0.0..=100.0
                                                };
                                                let sl = ui.add_enabled(
                                                    !stab_on,
                                                    egui::Slider::new(&mut v, range.clone())
                                                        .show_value(false)
                                                        .trailing_fill(true),
                                                );
                                                let dv = ui.add_enabled(
                                                    !stab_on,
                                                    egui::DragValue::new(&mut v)
                                                        .range(range)
                                                        .max_decimals(0)
                                                        .suffix("%"),
                                                );
                                                if sl.changed() || dv.changed() {
                                                    self.edit.insert(f.name.clone(), (v, now));
                                                }
                                                let commit = sl.drag_stopped()
                                                    || dv.drag_stopped()
                                                    || ((sl.changed() || dv.changed())
                                                        && !sl.dragged()
                                                        && !dv.dragged());
                                                if commit {
                                                    if let Some(c) = cmd {
                                                        c.send(&format!("set {v:.0} {}", f.name));
                                                    }
                                                }
                                                let rpm_color =
                                                    if f.guard { THERM_WARN_FG } else { MUTED };
                                                let rpm_text = f
                                                    .rpm
                                                    .map(|r| format!("{r:>5.0} RPM"))
                                                    .unwrap_or_else(|| "    – RPM".into());
                                                let r = ui.label(num(rpm_text).color(rpm_color));
                                                if f.guard {
                                                    r.on_hover_text(locale.text(
                                                        "Proteção térmica: CPU ≥80°C — 100% forçado sobre o % manual até esfriar (72°C).",
                                                        "Thermal protection: CPU ≥80°C — forces 100% over the manual percentage until it cools below 72°C.",
                                                    ));
                                                }
                                                let mut auto = f.auto;
                                                if ui
                                                    .add_enabled(
                                                        !stab_on,
                                                        egui::Checkbox::new(&mut auto, "Auto"),
                                                    )
                                                    .changed()
                                                {
                                                    if let Some(c) = cmd {
                                                        if auto {
                                                            c.send(&format!("auto {}", f.name));
                                                            self.edit.remove(&f.name);
                                                        } else {
                                                            c.send(&format!(
                                                                "set {v:.0} {}",
                                                                f.name
                                                            ));
                                                            self.edit
                                                                .insert(f.name.clone(), (v, now));
                                                        }
                                                    }
                                                }
                                            });
                                        }
                                    });
                                });
                            });
                        });
                } else if cfg!(windows) {
                    ui.add_space(14.0);
                    let why = if is_admin {
                        locale.text(
                            "Sem controles de fan: a placa-mãe não expôs Super I/O suportado pela LibreHardwareMonitor.",
                            "No fan controls: the motherboard exposed no LibreHardwareMonitor-supported Super I/O.",
                        )
                    } else {
                        locale.text(
                            "Sem controles de fan: rode elevado (botão \"Reabrir como admin\" no topo) — o driver de sensores não sobe sem isso.",
                            "No fan controls: run elevated (use \"Reopen as admin\" at the top) — the sensor driver needs it.",
                        )
                    };
                    ui.label(RichText::new(why).color(MUTED));
                } else if cfg!(target_os = "linux") {
                    ui.add_space(14.0);
                    ui.label(
                        RichText::new(locale.text(
                            "Sensores e RPM são lidos pelo hwmon. Ative o controle acima para ajustar PWM ou usar ESTABILIZAR; ao fechar, o helper restaura o estado anterior.",
                            "Sensors and RPM are read from hwmon. Enable the control above to adjust PWM or use STABILIZE; the helper restores the previous state when the app closes.",
                        ))
                        .color(MUTED),
                    );
                }
            });
        force_sample
    }
}

fn num(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).monospace().size(12.5)
}

fn thermal_card(ui: &mut egui::Ui, hw_name: &str, rows: &[&SensorRow], locale: Locale) {
    egui::Frame::new()
        .fill(BG)
        .corner_radius(crate::kit::ROW_R)
        .inner_margin(egui::Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 3.0;
            let display_hw = match hw_name {
                "Placa-mãe" => locale.text("Placa-mãe", "Motherboard"),
                "Disco" => locale.text("Disco", "Disk"),
                _ => hw_name,
            };
            ui.label(RichText::new(display_hw).strong().color(ACCENT).size(11.0));
            let hero = rows
                .iter()
                .filter(|s| s.kind == "temp")
                .max_by(|a, b| a.value.total_cmp(&b.value))
                .copied();
            if let Some(h) = hero {
                let n_temps = rows.iter().filter(|s| s.kind == "temp").count();
                ui.label(
                    num(format!("{:.1} °C", h.value))
                        .size(24.0)
                        .strong()
                        .color(temp_color(h.value.round() as u32)),
                );
                let sub = if n_temps > 1 {
                    format!(
                        "{} · {}",
                        sensor_label(&h.name, locale),
                        locale.text("sensor mais quente", "hottest sensor")
                    )
                } else {
                    sensor_label(&h.name, locale).to_string()
                };
                ui.label(RichText::new(sub).color(MUTED).size(11.0));
                ui.add_space(3.0);
            }
            for s in rows {
                if hero.is_some_and(|h| h.name == s.name && h.kind == s.kind) {
                    continue;
                }
                let (text, color) = match s.kind.as_str() {
                    "temp" => (
                        format!("{:>5.1} °C", s.value),
                        temp_color(s.value.round() as u32),
                    ),
                    "rpm" => (format!("{:>5.0} RPM", s.value), MUTED),
                    _ => (
                        format!("{:>5.1} %", s.value),
                        load_color(s.value / 100.0),
                    ),
                };
                let is_load = !matches!(s.kind.as_str(), "temp" | "rpm");
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let avail = ui.available_width();
                    ui.scope(|ui| {
                        ui.set_width((avail - 148.0).max(40.0));
                        ui.add(
                            egui::Label::new(
                                RichText::new(sensor_label(&s.name, locale))
                                    .color(MUTED)
                                    .size(12.0),
                            )
                            .truncate(),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(num(text).color(color));
                        if is_load {
                            ui.add_space(8.0);
                            thermal_minibar(ui, s.value / 100.0, color);
                        }
                    });
                });
            }
        });
}

fn thermal_minibar(ui: &mut egui::Ui, frac: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(52.0, 5.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 2.0, Color32::from_rgb(30, 34, 41));
    let mut fill = rect;
    fill.set_width(rect.width() * frac.clamp(0.0, 1.0));
    p.rect_filled(fill, 2.0, color);
}

fn thermal_curve(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(272.0, 96.0), egui::Sense::hover());
    let p = ui.painter();
    let x0 = rect.left() + 30.0;
    let x1 = rect.right() - 8.0;
    let y100 = rect.top() + 14.0;
    let y50 = rect.top() + 54.0;
    let yax = rect.top() + 68.0;
    let x80 = x0 + (x1 - x0) * 0.55;
    let x92 = x0 + (x1 - x0) * 0.82;
    p.line_segment(
        [egui::pos2(x0, rect.top() + 6.0), egui::pos2(x0, yax)],
        Stroke::new(1.0_f32, LINE),
    );
    p.line_segment(
        [egui::pos2(x0, yax), egui::pos2(x1, yax)],
        Stroke::new(1.0_f32, LINE),
    );
    p.line_segment(
        [egui::pos2(x0, y50), egui::pos2(x80, y50)],
        Stroke::new(2.0_f32, ACCENT),
    );
    p.line_segment(
        [egui::pos2(x80, y50), egui::pos2(x92, y100)],
        Stroke::new(2.0_f32, ACCENT),
    );
    p.line_segment(
        [egui::pos2(x92, y100), egui::pos2(x1, y100)],
        Stroke::new(2.0_f32, ACCENT),
    );
    p.circle_filled(egui::pos2(x80, y50), 3.0, ACCENT);
    p.circle_filled(egui::pos2(x92, y100), 3.0, Color32::from_rgb(226, 166, 72));
    let font = egui::FontId::monospace(9.5);
    p.text(
        egui::pos2(x0 - 4.0, y50),
        egui::Align2::RIGHT_CENTER,
        "50%",
        font.clone(),
        MUTED,
    );
    p.text(
        egui::pos2(x0 - 4.0, y100),
        egui::Align2::RIGHT_CENTER,
        "100%",
        font.clone(),
        MUTED,
    );
    p.text(
        egui::pos2(x80, yax + 4.0),
        egui::Align2::CENTER_TOP,
        "80°C",
        font.clone(),
        MUTED,
    );
    p.text(
        egui::pos2(x92, yax + 4.0),
        egui::Align2::CENTER_TOP,
        "92°C",
        font,
        MUTED,
    );
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn stab_pending_holds_optimistic_state_until_confirmed_or_timeout() {
        let mut thermal = Thermal::new();
        let mut hw = HwTemp::default();
        let t0 = Instant::now();

        // Initially matches reported false.
        assert!(!thermal.stab_on(&hw, t0));

        // Simulate optimistic toggle to true.
        thermal.stab_pending = Some((true, t0));
        assert!(thermal.stab_on(&hw, t0 + Duration::from_secs(1)));

        // Still pending until 3s elapse.
        assert!(!thermal.stab_on(&hw, t0 + Duration::from_secs(4)));
        assert!(thermal.stab_pending.is_none());

        // When hardware confirms, pending clears cleanly.
        thermal.stab_pending = Some((true, t0));
        hw.stab.on = true;
        assert!(thermal.stab_on(&hw, t0 + Duration::from_millis(200)));
        assert!(thermal.stab_pending.is_none());
    }

    #[test]
    fn cpu_fan_rpm_reads_from_hwtemp_fans_or_sensors_without_sysfs() {
        let mut hw = HwTemp::default();
        hw.sensors.push(SensorRow {
            hw: "Placa-mãe".into(),
            name: "CPU Fan".into(),
            kind: "rpm".into(),
            value: 1120.4,
        });
        assert_eq!(hw.cpu_fan_rpm(), Some(1120));

        // Explicit fan control row takes precedence when present.
        hw.fans.push(FanRow {
            name: "CPU Fan".into(),
            pct: Some(50.0),
            rpm: Some(1450.0),
            auto: false,
            guard: false,
        });
        assert_eq!(hw.cpu_fan_rpm(), Some(1450));
    }
}
