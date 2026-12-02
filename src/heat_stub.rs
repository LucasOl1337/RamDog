//! Calor fora do Linux: a visão existe, mas explica que ainda não chegou.
use crate::config::Locale;
use crate::hwtemp::HwTemp;
use crate::kit::AddonAction;
use crate::process_graph::ProcessGraph;

#[derive(Default)]
pub struct Heat;

impl Heat {
    pub fn new() -> Self {
        Self
    }
    pub fn observe(
        &mut self,
        _graph: &ProcessGraph<'_>,
        _auto: bool,
        _locale: Locale,
    ) -> Vec<AddonAction> {
        Vec::new()
    }
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        locale: Locale,
        _hw: &HwTemp,
        _auto: &mut bool,
    ) -> Vec<AddonAction> {
        ui.label(locale.text(
            "Quem esquenta ainda é só Linux: CPU por processo, largados e o modo silencioso.",
            "What's heating is currently Linux-only: per-process CPU, left-behind processes, and quiet mode.",
        ));
        Vec::new()
    }
}
