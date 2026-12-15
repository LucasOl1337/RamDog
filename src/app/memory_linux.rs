//! Linux RAM accounting and drill-down. Physical totals and file inventory are
//! deliberately separate: a mapped tmpfs page also contributes to process PSS.

mod files;

use egui::{Align, Color32, Layout, RichText, Sense, Ui, Vec2};
use egui_extras::{Column, TableBuilder, TableRow};

use super::table::{MemBreakdown, ProcessTable, Row, SysRow};
use super::{num, App};
use crate::config::{Locale, MemMetric, ViewMode};
use crate::identity;
use crate::kit::{
    self, fmt_age, fmt_bytes, fmt_gb, fmt_num, ACCENT_FG, GB, MUTED, PANEL, SURFACE, SURFACE_HI,
    TEXT,
};

const FILE_COLOR: Color32 = Color32::from_rgb(232, 185, 93);
const ACTIVE: Color32 = Color32::from_rgb(107, 208, 151);
const SECONDARY: Color32 = Color32::from_rgb(179, 185, 196);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    Processes,
    Files,
    Zram,
    Kernel,
    Difference,
}

impl Page {
    const ALL: [Self; 5] = [
        Self::Processes,
        Self::Files,
        Self::Zram,
        Self::Kernel,
        Self::Difference,
    ];

    fn for_row(row: SysRow) -> Self {
        match row {
            SysRow::RamFiles => Self::Files,
            SysRow::ZramSwap => Self::Zram,
            SysRow::LinuxKernel | SysRow::PagedPool | SysRow::NonPagedPool => Self::Kernel,
            SysRow::SharedAndCache => Self::Difference,
        }
    }

    fn label(self, l: Locale, compact: bool) -> &'static str {
        match self {
            Self::Processes => l.text("Processos (PSS)", "Processes (PSS)"),
            Self::Files if compact => l.text("Arquivos em RAM", "Files in RAM"),
            Self::Files => l.text(
                "Arquivos e memória compartilhada",
                "Files and shared memory",
            ),
            Self::Zram => "zram",
            Self::Kernel => "Kernel",
            Self::Difference => l.text("Diferença", "Difference"),
        }
    }

    fn color(self) -> Color32 {
        match self {
            Self::Processes => ACCENT_FG,
            Self::Files => FILE_COLOR,
            Self::Zram => Color32::from_rgb(198, 151, 239),
            Self::Kernel => Color32::from_rgb(232, 143, 103),
            Self::Difference => SECONDARY,
        }
    }

    fn hint(self, l: Locale) -> &'static str {
        match self {
            Self::Processes => l.text("Ver a RAM de cada processo (PSS) e os PIDs sem leitura", "See RAM by process (PSS) and missing readings"),
            Self::Files => l.text("Arquivos e memória compartilhada fora do PSS. Veja as pastas e os processos que as usam.", "Files and shared memory outside PSS. See folders and processes using them."),
            Self::Zram => l.text("Comparar o swap lógico e a RAM física do zram", "Compare logical swap with physical zram usage"),
            Self::Kernel => l.text("Ver os contadores do kernel", "See kernel counters"),
            Self::Difference => l.text("Conferir a conta com o total do Linux", "Reconcile with the Linux total"),
        }
    }
}

fn hundredths(bytes: u64) -> i128 {
    (bytes as i128 * 100 + GB as i128 / 2) / GB as i128
}

/// Keep measured rows identical to their own details. As with raw bytes, the
/// reconciliation is computed last, here in visible hundredths of a GiB.
fn rounded(b: MemBreakdown) -> [i128; 5] {
    let [processes, files, zram, kernel] =
        [b.processes, b.ram_files, b.zram_swap, b.linux_kernel].map(hundredths);
    let difference = hundredths(b.used) - processes - files - zram - kernel;
    [processes, files, zram, kernel, difference]
}

fn gib(hundredths: i128, l: Locale) -> String {
    format!("{} GiB", fmt_num(hundredths as f64 / 100.0, 2, l))
}

fn signed(bytes: i128, l: Locale) -> String {
    let sign = if bytes < 0 { "−" } else { "" };
    format!("{sign}{}", fmt_bytes(bytes.unsigned_abs() as u64, l))
}

#[derive(Default)]
pub(super) struct Explorer {
    pub page: Option<Page>,
    pub expanded: bool,
    files: files::Browser,
    show_missing: bool,
}

impl Explorer {
    pub fn tick(&mut self, ctx: &egui::Context, table: &ProcessTable, refresh: bool) {
        self.files.tick(
            ctx,
            table,
            self.expanded,
            self.page == Some(Page::Files),
            refresh,
        );
    }

    pub fn add_previews(&self, rows: &mut Vec<Row>) {
        if self.expanded {
            self.files.add_previews(rows);
        }
    }

    pub fn file_preview(&mut self, row: &mut TableRow<'_, '_>, index: Option<usize>, l: Locale) {
        if self.files.preview_row(row, index, l) {
            self.page = Some(Page::Files);
        }
    }

    /// A shared, clickable legend. The bar measures in-use RAM, not total capacity.
    pub fn strip(&mut self, ui: &mut Ui, b: MemBreakdown, l: Locale, inside: bool) {
        if !b.kernel_ok || b.used == 0 {
            return;
        }
        let values = rounded(b);
        let wide = ui.available_width() >= 1050.0;
        let w = ui.available_width();
        let total_w = (w * 0.155).clamp(103.0, 178.0);
        let gap = 4.0;
        let card_w = (w - total_w - gap * 5.0) / 5.0;
        let height = if ui.ctx().screen_rect().height() < 560.0 {
            40.0
        } else if inside {
            56.0
        } else {
            46.0
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for index in 0usize..6 {
                let page = index.checked_sub(1).map(|i| Page::ALL[i]);
                let (label, value, color) = match page {
                    None => (
                        l.text("RAM em uso", "RAM in use"),
                        gib(values.iter().sum(), l),
                        TEXT,
                    ),
                    Some(Page::Processes) if b.pending > 0 => (
                        l.text("Lendo PSS…", "Reading PSS…"),
                        gib(values[0], l),
                        ACCENT_FG,
                    ),
                    Some(Page::Files) if b.unsplit_pss > 0 => (
                        Page::Files.label(l, card_w < 235.0),
                        format!("≥ {}", gib(values[1], l)),
                        FILE_COLOR,
                    ),
                    Some(p) => (
                        p.label(l, card_w < 235.0),
                        gib(values[index - 1], l),
                        p.color(),
                    ),
                };
                let width = if page.is_none() { total_w } else { card_w };
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
                let selected = inside && page.is_some() && page == self.page;
                let bg = if selected {
                    color.gamma_multiply(0.17)
                } else if resp.hovered() {
                    SURFACE_HI
                } else {
                    SURFACE
                };
                let paint = ui.painter();
                paint.rect_filled(rect, 7.0, bg);
                let x = rect.left() + 10.0;
                let y = rect.center().y;
                paint.text(
                    egui::pos2(x, y - 8.5),
                    egui::Align2::LEFT_CENTER,
                    label,
                    egui::FontId::proportional(if wide { 12.0 } else { 11.5 }),
                    color,
                );
                paint.text(
                    egui::pos2(x, y + 8.5),
                    egui::Align2::LEFT_CENTER,
                    value,
                    egui::FontId::monospace(if inside { 15.0 } else { 13.0 }),
                    TEXT,
                );
                if width > 95.0 {
                    let x = rect.right() - 10.0;
                    paint.line_segment(
                        [egui::pos2(x - 2.0, y - 3.0), egui::pos2(x + 1.0, y)],
                        egui::Stroke::new(1.3_f32, if resp.hovered() { color } else { MUTED }),
                    );
                    paint.line_segment(
                        [egui::pos2(x + 1.0, y), egui::pos2(x - 2.0, y + 3.0)],
                        egui::Stroke::new(1.3_f32, if resp.hovered() { color } else { MUTED }),
                    );
                }
                if selected {
                    paint.hline(
                        rect.x_range().shrink(5.0),
                        rect.bottom() - 1.0,
                        egui::Stroke::new(2.0_f32, color),
                    );
                }
                if resp.clicked() {
                    self.show_missing = false;
                    self.page = Some(page.unwrap_or(Page::Difference));
                }
                let hint = page.unwrap_or(Page::Difference).hint(l);
                let response = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                if page == Some(Page::Processes) {
                    response.on_hover_text(format!(
                        "{hint}\n{} {} · {} {}",
                        b.unread,
                        l.text("sem leitura", "unread"),
                        b.pending,
                        l.text("na fila", "pending")
                    ));
                } else {
                    response.on_hover_text(hint);
                }
            }
        });
        let (bar, _) =
            ui.allocate_exact_size(Vec2::new(w, if inside { 8.0 } else { 5.0 }), Sense::hover());
        let positive: i128 = values.iter().map(|n| (*n).max(0)).sum();
        let mut x = bar.left();
        for (page, value) in Page::ALL.into_iter().zip(values) {
            if value <= 0 {
                continue;
            }
            let end = x + bar.width() * (value as f32 / positive as f32);
            let rect = egui::Rect::from_x_y_ranges(x..=end, bar.y_range());
            ui.painter().rect_filled(rect, 1.0, page.color());
            x = end;
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    ShowPid(u32),
    IdleApps,
    Pss,
}

fn value_row(ui: &mut Ui, name: &str, value: &str, note: &str, color: Color32) {
    egui::Frame::new()
        .fill(SURFACE)
        .corner_radius(7.0)
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new(name).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(num(value).strong().color(color));
                });
            });
            ui.label(RichText::new(note).color(SECONDARY).size(12.0));
        });
}

fn kernel_rows(ui: &mut Ui, table: &ProcessTable, l: Locale) {
    let k = table.linux_mem();
    ui.label(SysRow::LinuxKernel.tip_for(l));
    ui.add_space(6.0);
    for (label, bytes, fields) in [
        (
            l.text("Slab não recuperável", "Unreclaimable slab"),
            k.slab,
            "SUnreclaim",
        ),
        (
            l.text("Tabelas de páginas", "Page tables"),
            k.page_tables,
            "PageTables + SecPageTables",
        ),
        (
            l.text("Pilhas do kernel", "Kernel stacks"),
            k.stacks,
            "KernelStack",
        ),
        (l.text("Dados por CPU", "Per-CPU data"), k.percpu, "Percpu"),
    ] {
        value_row(
            ui,
            label,
            &fmt_bytes(bytes, l),
            fields,
            Page::Kernel.color(),
        );
    }
    ui.weak(l.text(
        "Fonte · /proc/meminfo. VmallocUsed pode incluir pilhas já contadas.",
        "Source · /proc/meminfo. VmallocUsed can include stacks already counted.",
    ));
}

fn difference_rows(ui: &mut Ui, table: &ProcessTable, l: Locale) -> bool {
    let b = table.derived().breakdown;
    let mem = table.mem();
    let k = table.linux_mem();
    let mut other = b.difference();
    let readings = || table.procs().iter().filter_map(|p| p.linux_memory);
    ui.label(SysRow::SharedAndCache.tip_for(l));
    ui.add_space(6.0);
    let total = hundredths(mem.total_phys);
    let used = hundredths(b.used);
    let delta = rounded(b)[4];
    let heading = format!(
        "{} − {} = {}",
        gib(total, l),
        gib(total - used, l),
        gib(used, l)
    );
    value_row(ui, l.text("Total − disponível = em uso", "Total − available = in use"), &heading,
        l.text("MemAvailable estima quanto o Linux ainda consegue fornecer, incluindo cache recuperável.", "MemAvailable estimates how much Linux can still provide, including reclaimable cache."), TEXT);
    value_row(
        ui,
        l.text(
            "Uso do Linux − parcelas medidas",
            "Linux usage − measured parts",
        ),
        &gib(delta, l),
        &format!(
            "{} − {} · {}",
            gib(used, l),
            gib(used - delta, l),
            l.text(
                "inclui o arredondamento da faixa",
                "includes rounding in the breakdown"
            )
        ),
        Page::Difference.color(),
    );
    ui.add_space(5.0);
    let unread = table.derived().breakdown.unread;
    let show_missing = ui
        .horizontal(|ui| {
            ui.label(
                RichText::new(l.text("De onde vem a diferença", "What makes up the difference"))
                    .strong(),
            );
            unread > 0
                && ui
                    .add(kit::button(&format!(
                        "{} ({unread})",
                        l.text("Ver PIDs sem PSS", "View PIDs without PSS")
                    )))
                    .clicked()
        })
        .inner;
    if let (Some(anon), Some(pss_anon)) = (k.anon, readings().map(|m| m.anon).sum::<Option<u64>>())
    {
        let delta = anon as i128 - pss_anon as i128;
        other -= delta;
        value_row(ui,l.text("Memória anônima fora das leituras de PSS", "Anonymous memory outside PSS readings"), &signed(delta,l),
            l.text("AnonPages − soma de Pss_Anon. Inclui processos sem leitura e variações entre amostras.", "AnonPages − sum of Pss_Anon. Includes unreadable processes and timing differences."), ACCENT_FG);
    }
    if let Some(file) = readings().map(|m| m.file).sum::<Option<u64>>() {
        let cache = mem.cached_phys as i128 - mem.shmem_phys as i128
            + mem.buffers_phys as i128
            + mem.reclaimable_phys as i128;
        let reclaim = mem.avail_phys as i128 - mem.free_phys as i128;
        let adjustment = cache - reclaim - file as i128;
        other -= adjustment;
        value_row(
            ui,
            l.text(
                "Ajuste de cache e disponibilidade",
                "Cache and availability adjustment",
            ),
            &signed(adjustment, l),
            &format!(
                "{} {} − {} {} − {} {}",
                signed(cache, l),
                l.text("de cache sem Shmem", "cache excluding Shmem"),
                signed(reclaim, l),
                l.text("disponíveis além da RAM livre", "available beyond free RAM"),
                fmt_bytes(file, l),
                l.text(
                    "já nos processos (Pss_File).",
                    "already in processes (Pss_File)."
                )
            ),
            FILE_COLOR,
        );
    }
    value_row(ui,l.text("Sem atribuição direta", "Not directly attributed"),&signed(other,l),
        l.text("Saldo após os ajustes. Pode incluir drivers, outros contadores do kernel e leituras incompletas. Não é uma estimativa do que pode ser liberado.", "Balance after adjustments. May include drivers, other kernel counters and missing readings. It does not estimate how much can be freed."), SECONDARY);
    show_missing
}

fn missing_pss(p: &crate::procs::ProcInfo) -> bool {
    p.working_set > 0 && p.linux_memory.is_none()
}

impl Explorer {
    fn processes(
        &mut self,
        ui: &mut Ui,
        table: &ProcessTable,
        swap: bool,
        l: Locale,
    ) -> Option<Action> {
        let mut action = None;
        let unread = table.derived().breakdown.unread;
        if swap {
            let k = table.linux_mem();
            let mem = table.mem();
            ui.label(format!(
                "{} {} / {}   ·   {} {}   ·   {} {}",
                l.text("Swap em uso", "Swap in use"),
                fmt_bytes(mem.swap_used, l),
                fmt_bytes(mem.swap_total, l),
                l.text("Dados no zram antes da compressão", "Original zram data"),
                fmt_bytes(k.zram_orig, l),
                l.text("RAM física", "Physical RAM"),
                fmt_bytes(k.zram_used, l)
            ));
            ui.label(RichText::new(l.text("Swap mostra o tamanho lógico por PID (SwapPss ou ~Swap). O zram pode guardar também arquivos. O Linux não informa o custo comprimido de cada PID.", "Swap shows logical size per PID (SwapPss or ~Swap). zram can also store files. Linux does not report compressed cost per PID.")).color(SECONDARY));
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.label(l.text(
                    "PSS divide cada página entre os processos que a usam.",
                    "PSS splits each page among the processes using it.",
                ));
                ui.checkbox(
                    &mut self.show_missing,
                    format!("{} ({unread})", l.text("Sem leitura", "Missing readings")),
                );
                if ui
                    .add(kit::button(
                        l.text("Revisar apps parados", "Review idle apps"),
                    ))
                    .clicked()
                {
                    action = Some(Action::IdleApps);
                }
            });
            let text = if self.show_missing {
                l.text("Estes PIDs têm RAM residente, mas a leitura de PSS falhou ou está na fila. O RSS pode repetir páginas e não entra na soma.", "These PIDs have resident RAM but their PSS reading failed or is pending. RSS can duplicate pages and is excluded from the sum.")
            } else {
                l.text("Anônima, arquivos mapeados e compartilhada formam o PSS. A seleção de um PID abre a ficha dele na lista.", "Anonymous, mapped file and shared memory make up PSS. Select a PID to see its details in the list.")
            };
            ui.label(RichText::new(text).color(SECONDARY).size(12.0));
        }
        let show_missing = self.show_missing && !swap;
        let get = |p: &crate::procs::ProcInfo| -> Option<u64> {
            if show_missing {
                return missing_pss(p).then_some(p.working_set);
            }
            let m = p.linux_memory?;
            if swap {
                m.swap_pss.or(Some(m.swap))
            } else {
                Some(m.pss)
            }
        };
        let mut rows: Vec<_> = table
            .procs()
            .iter()
            .filter_map(|p| Some((p, get(p)?)))
            .filter(|(_, bytes)| *bytes > 0)
            .collect();
        rows.sort_by_key(|(p, bytes)| (std::cmp::Reverse(*bytes), p.pid));
        ui.add_space(5.0);
        if rows.is_empty() {
            ui.weak(l.text(
                "Nenhum processo com essa leitura.",
                "No processes with this reading.",
            ));
            return action;
        }
        let headers = if swap {
            ["Swap", "PSS", "USS", "RSS"]
        } else if show_missing {
            [
                "RSS",
                l.text("Privado ≈", "Private ≈"),
                "CPU",
                l.text("Leitura PSS", "PSS status"),
            ]
        } else {
            [
                "PSS",
                l.text("Anônima", "Anonymous"),
                l.text("Mapeada", "File-backed"),
                l.text("Compartilhada", "Shared"),
            ]
        };
        ui.push_id((swap, show_missing), |ui| {
            TableBuilder::new(ui)
                .striped(true)
                .cell_layout(Layout::left_to_right(Align::Center))
                .column(Column::remainder().at_least(180.0).clip(true))
                .column(Column::exact(80.0))
                .columns(Column::exact(115.0), 4)
                .min_scrolled_height(0.0)
                .header(27.0, |mut row| {
                    row.col(|ui| {
                        ui.weak(l.text("Processo", "Process"));
                    });
                    row.col(|ui| {
                        ui.weak("PID");
                    });
                    for header in headers {
                        row.col(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.weak(header);
                            });
                        });
                    }
                })
                .body(|body| {
                    body.rows(29.0, rows.len(), |mut row| {
                        let (p, bytes) = rows[row.index()];
                        row.col(|ui| {
                            let name = identity::of(p).label;
                            if ui
                                .add(
                                    egui::Label::new(RichText::new(name).color(ACCENT_FG))
                                        .truncate()
                                        .sense(Sense::click()),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                action = Some(Action::ShowPid(p.pid));
                            }
                        });
                        row.col(|ui| {
                            ui.label(num(p.pid.to_string()).color(SECONDARY));
                        });
                        let m = p.linux_memory.unwrap_or_default();
                        let cells = if show_missing {
                            let status = if p.linux_pss_pending {
                                l.text("Na fila", "Pending")
                            } else {
                                l.text("Indisponível", "Unavailable")
                            };
                            [
                                fmt_bytes(bytes, l),
                                fmt_bytes(p.private_ws, l),
                                kit::fmt_pct(p.cpu_pct, l),
                                status.into(),
                            ]
                        } else if swap {
                            let prefix = if m.swap_pss.is_none() { "~" } else { "" };
                            [
                                format!("{prefix}{}", fmt_bytes(bytes, l)),
                                fmt_bytes(m.pss, l),
                                fmt_bytes(m.uss, l),
                                fmt_bytes(p.working_set, l),
                            ]
                        } else {
                            [Some(bytes), m.anon, m.file, m.shmem]
                                .map(|v| v.map(|n| fmt_bytes(n, l)).unwrap_or_else(|| "—".into()))
                        };
                        for (i, text) in cells.into_iter().enumerate() {
                            row.col(|ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(num(text).color(if i == 0 {
                                        TEXT
                                    } else {
                                        SECONDARY
                                    }));
                                });
                            });
                        }
                    })
                });
        });
        action
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        table: &ProcessTable,
        metric: MemMetric,
        l: Locale,
    ) -> Option<Action> {
        self.page?;
        let mut close = false;
        let mut action = None;
        let b = table.derived().breakdown;
        let mem = table.mem();
        let compact = ctx.screen_rect().height() < 560.0;
        let response = egui::Modal::new("ram_details".into())
            .backdrop_color(Color32::from_black_alpha(170))
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(PANEL)
                    .inner_margin(if compact { 10 } else { 18 })
                    .corner_radius(14),
            )
            .show(ctx, |ui| {
                if compact {
                    ui.spacing_mut().item_spacing.y = 2.0;
                }
                let size = (ctx.screen_rect().size()
                    - Vec2::splat(if compact { 36.0 } else { 68.0 }))
                .min(Vec2::new(1160.0, 790.0));
                ui.set_width(size.x);
                ui.set_min_height(size.y);
                ui.set_max_height(size.y);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(l.text("Uso da RAM", "RAM usage"))
                            .strong()
                            .size(19.0),
                    );
                    ui.label(
                        RichText::new(format!(
                            "{} {}   ·   {} {}",
                            gib(hundredths(mem.total_phys), l),
                            l.text("no total", "total"),
                            gib(hundredths(mem.total_phys) - hundredths(b.used), l),
                            l.text("disponíveis", "available")
                        ))
                        .color(SECONDARY),
                    );
                    if metric != MemMetric::Proportional
                        && ui
                            .add(kit::button(l.text("Usar PSS na lista", "Use PSS in list")))
                            .clicked()
                    {
                        action = Some(Action::Pss);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        close = ui.add(kit::button(l.text("Fechar", "Close"))).clicked();
                    });
                });
                ui.add_space(if compact { 2.0 } else { 7.0 });
                self.strip(ui, b, l, true);
                ui.add_space(if compact { 2.0 } else { 8.0 });
                let page = self.page.unwrap();
                match page {
                    Page::Files => self.files.show(ui, table, l),
                    Page::Processes | Page::Zram => {
                        if let Some(a) = self.processes(ui, table, page == Page::Zram, l) {
                            action = Some(a);
                        }
                    }
                    Page::Kernel | Page::Difference => {
                        egui::ScrollArea::vertical()
                            .id_salt(("ram_page", page as u8))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if page == Page::Kernel {
                                    kernel_rows(ui, table, l);
                                } else if difference_rows(ui, table, l) {
                                    self.show_missing = true;
                                    self.page = Some(Page::Processes);
                                }
                            });
                    }
                }
            });
        if close || response.should_close() || action.is_some() {
            self.page = None;
        }
        action
    }
}

impl App {
    pub(super) fn system_row(&mut self, row: &mut TableRow<'_, '_>, kind: SysRow, bytes: u64) {
        let l = self.cfg.locale;
        let page = Page::for_row(kind);
        let files = page == Page::Files;
        let expanded = files && self.memory.expanded;
        let color = page.color();
        let hint = if expanded {
            l.text("Recolher pastas", "Collapse folders")
        } else if files {
            l.text(
                "Expandir pastas por RAM residente",
                "Expand folders by resident RAM",
            )
        } else {
            page.hint(l)
        };
        let mut inspect = false;
        row.col(|ui| {
            Self::row_line(ui, self.table_rect.map(|rect| rect.x_range()));
            ui.add_space(4.0);
            ui.label(
                RichText::new(if expanded { "▼" } else { "▶" })
                    .color(color)
                    .size(12.0),
            );
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                let name = if files && ui.available_width() < 285.0 {
                    Page::Files.label(l, true)
                } else {
                    kind.label_for(l)
                };
                ui.add(egui::Label::new(RichText::new(name).color(color).size(13.0)).truncate());
                ui.add(
                    egui::Label::new(RichText::new(hint).size(11.5).color(SECONDARY)).truncate(),
                );
            });
        });
        row.col(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(2.0);
                let b = self.breakdown();
                let label = if page == Page::Difference {
                    gib(rounded(b)[4], l)
                } else {
                    super::aggregate_memory_text(bytes, !files || b.unsplit_pss == 0, l)
                };
                ui.label(num(label).color(color).strong());
            });
        });
        for _ in 0..5 {
            row.col(|_| {});
        }
        row.col(|ui| {
            if files {
                if let Some((dir, allocated)) = self.table.linux_mem().tmpfs.first() {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "{dir} · {} {}",
                                fmt_bytes(*allocated, l),
                                l.text(
                                    "alocados, inclusive fora da RAM",
                                    "allocated, including data outside RAM"
                                )
                            ))
                            .small()
                            .weak(),
                        )
                        .truncate(),
                    );
                }
            } else {
                ui.add(egui::Label::new(RichText::new(kind.tip_for(l)).small().weak()).truncate());
            }
        });
        row.col(|ui| {
            inspect = ui
                .small_button(if files && ui.available_width() >= 58.0 {
                    l.text("Pastas", "Files")
                } else {
                    l.text("Ver", "View")
                })
                .clicked();
        });
        let response = row
            .response()
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(self.table.sys_row_tip(kind, l));
        if inspect || response.clicked() {
            self.selected = None;
            self.selected_keep = None;
            if files && !inspect {
                self.memory.expanded = !expanded;
            } else {
                self.memory.page = Some(page);
            }
        }
    }

    pub(super) fn ui_memory(&mut self, ctx: &egui::Context) {
        match self
            .memory
            .show(ctx, &self.table, self.cfg.mem_metric, self.cfg.locale)
        {
            Some(Action::ShowPid(pid)) => {
                self.go_view(ViewMode::List);
                self.select_pid(pid);
            }
            Some(Action::IdleApps) => self.go_view(ViewMode::Sweep),
            Some(Action::Pss) => {
                self.cfg.mem_metric = MemMetric::Proportional;
                self.table.set_metric(self.cfg.mem_metric);
                self.cfg_dirty = true;
            }
            None => {}
        }
    }

    pub(super) fn linux_accounting(&mut self, ui: &mut Ui) {
        let l = self.cfg.locale;
        let b = self.breakdown();
        let metric = self.cfg.mem_metric;
        let in_pss = metric == MemMetric::Proportional;
        let label = if in_pss {
            format!(
                "{} {} · {} {}",
                l.text("RAM", "RAM"),
                fmt_gb(b.used, l),
                fmt_gb(self.table.mem().avail_phys, l),
                l.text("disponíveis", "available")
            )
        } else {
            format!(
                "{} {} · {}",
                metric.label_for(l),
                fmt_gb(self.table.derived().metric_total, l),
                l.text("Ver conta em PSS", "View PSS breakdown")
            )
        };
        let max = (ui.available_width() - 128.0).max(90.0);
        ui.scope(|ui| {
            ui.set_max_width(max);
            if ui
                .add(
                    egui::Label::new(RichText::new(label).size(11.5).color(if in_pss {
                        SECONDARY
                    } else {
                        FILE_COLOR
                    }))
                    .sense(Sense::click())
                    .truncate(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(format!(
                    "{}\n{}",
                    self.linux_memory_summary(),
                    metric.tip_for(l)
                ))
                .clicked()
            {
                self.memory.page = Some(Page::Difference);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displayed_gib_reconcile_with_the_total_even_for_negative_adjustments() {
        for used in [0, GB / 110, 60 * GB, 43 * GB + GB / 22] {
            let b = MemBreakdown {
                processes: 19 * GB + GB / 160,
                ram_files: 13 * GB + GB / 160,
                linux_kernel: 2 * GB + GB / 160,
                zram_swap: 3 * GB + GB / 160,
                used,
                ..Default::default()
            };
            let values = rounded(b);
            assert_eq!(values.iter().sum::<i128>(), hundredths(used));
            assert_eq!(values[1], 1301);
            assert_eq!(values[4] < 0, b.difference() < 0);
        }
        assert_eq!(gib(4160, Locale::Portuguese), "41,60 GiB");
        assert_eq!(gib(-317, Locale::English), "-3.17 GiB");
    }
}
