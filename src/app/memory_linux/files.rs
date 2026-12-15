//! On-demand browsing of named tmpfs files. Totals here are a different
//! view of the same pages, never additional components of physical RAM.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::*;
use crate::linux::Job;
use crate::tmpfs_linux::{self, Entry, Inventory, Sizes};

const PREVIEW_ROWS: usize = 6;
const LARGE_FILE: u64 = 100 * kit::MB;
const MAX_PARENTS: usize = 8;

fn resident(s: Sizes, l: Locale) -> String {
    if s.partial() && s.resident == 0 {
        return "—".into();
    }
    let prefix = if s.partial() { "≥ " } else { "" };
    format!("{prefix}{}", fmt_bytes(s.resident, l))
}

fn activity(e: &Entry, inv: &Inventory, l: Locale) -> (String, Color32) {
    if let Some((pid, name)) = e.users.first_key_value() {
        let more = if e.users.len() > 1 {
            format!(" +{}", e.users.len() - 1)
        } else {
            String::new()
        };
        return (
            format!("{} · {name} {pid}{more}", l.text("Em uso", "Open")),
            ACTIVE,
        );
    }
    if e.size.partial() || inv.checked == 0 {
        return (l.text("Leitura parcial", "Partial read").into(), FILE_COLOR);
    }
    if !inv.review(e) {
        return (l.text("Mudança recente", "Recent change").into(), SECONDARY);
    }
    (
        l.text("Sem uso detectado", "No use detected").into(),
        FILE_COLOR,
    )
}

fn user_tip(e: &Entry, l: Locale) -> String {
    if e.users.is_empty() {
        l.text("Nenhuma referência visível em arquivos abertos, mapeamentos, executável ou pasta de trabalho. Um aplicativo pode voltar a usar este caminho.", "No visible reference in open files, mappings, executable or working directory. An app may use the path again.").into()
    } else {
        e.users
            .iter()
            .map(|(pid, name)| format!("{name} · PID {pid}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Default)]
struct FolderView {
    // Inodes prevent re-applying a flag to an unrelated file at the same path.
    marked: HashMap<PathBuf, u64>,
    query: String,
    review_only: bool,
    large_only: bool,
    by_allocated: bool,
}

impl FolderView {
    fn marked(&self, entry: &Entry) -> bool {
        self.marked.get(&entry.path) == Some(&entry.inode)
    }

    fn mark(&mut self, entry: &Entry, checked: bool) {
        if checked {
            self.marked.insert(entry.path.clone(), entry.inode);
        } else {
            self.marked.remove(&entry.path);
        }
    }

    fn reconcile(&mut self, inv: &Inventory) {
        self.marked = inv
            .entries
            .iter()
            .filter(|e| self.marked(e) && (!self.review_only || inv.review(e)))
            .map(|e| (e.path.clone(), e.inode))
            .collect();
    }

    fn filtered<'a>(&self, inv: &'a Inventory) -> Vec<&'a Entry> {
        let query = self.query.trim().to_lowercase();
        let mut rows = inv
            .entries
            .iter()
            .filter(|e| {
                (!self.review_only || inv.review(e))
                    && (!self.large_only || e.size.allocated >= LARGE_FILE)
                    && (query.is_empty()
                        || e.path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_lowercase()
                            .contains(&query)
                        || e.users.iter().any(|(pid, name)| {
                            name.to_lowercase().contains(&query) || pid.to_string() == query
                        }))
            })
            .collect::<Vec<_>>();
        if self.by_allocated {
            rows.sort_by_key(|e| std::cmp::Reverse(e.size.allocated));
        }
        rows
    }
}

#[derive(Default)]
pub(super) struct Browser {
    root: PathBuf,
    scan: Job<Inventory>,
    view: FolderView,
    parents: Vec<(Inventory, FolderView)>,
    copied: bool,
    visible: bool,
    expanded: bool,
}

impl Browser {
    fn preview(&self) -> &Inventory {
        self.parents
            .first()
            .map_or(&self.scan.value, |(inv, _)| inv)
    }

    fn stale(&self) -> bool {
        self.scan
            .value
            .finished
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
    }

    /// Keep the root and a short stack of ancestors. Restoring a fresh parent
    /// must not start a new walk of hundreds of thousands of files.
    fn navigate(&mut self, root: &Path, folder: &Path) -> bool {
        if self.root != root {
            self.parents.clear();
            self.root = root.to_owned();
        } else if self.scan.value.folder == folder {
            return true;
        } else if let Some(i) = self
            .parents
            .iter()
            .position(|(inv, _)| inv.folder == folder)
        {
            (self.scan.value, self.view) = self.parents.remove(i);
            self.parents.truncate(i);
            return self.stale();
        } else if folder.starts_with(&self.scan.value.folder) && self.scan.value.finished.is_some()
        {
            if self.parents.len() >= MAX_PARENTS {
                self.parents.remove(1);
            }
            self.parents.push((
                std::mem::take(&mut self.scan.value),
                std::mem::take(&mut self.view),
            ));
        } else {
            self.parents
                .retain(|(inv, _)| folder.starts_with(&inv.folder));
        }
        self.view = FolderView::default();
        self.scan.value = Inventory {
            folder: folder.into(),
            ..Default::default()
        };
        true
    }

    fn start(&mut self, root: PathBuf, folder: PathBuf) {
        if self.scan.busy() {
            return;
        }
        self.copied = false;
        self.scan.error = None;
        if !self.navigate(&root, &folder) {
            return;
        }
        self.scan.start(move || {
            // On Linux nice applies to this worker thread only.
            unsafe {
                libc::nice(10);
            }
            tmpfs_linux::scan(&root, &folder).map_err(|e| format!("{} · {e}", folder.display()))
        });
    }

    pub(super) fn tick(
        &mut self,
        ctx: &egui::Context,
        table: &ProcessTable,
        expanded: bool,
        visible: bool,
        refresh: bool,
    ) {
        if self.scan.poll() {
            self.view.reconcile(&self.scan.value);
        }
        if self.scan.busy() {
            // A continuously animated spinner can cost more CPU than the walk.
            ctx.request_repaint_after(Duration::from_millis(350));
            return;
        }
        let opening = (visible && !self.visible) || (expanded && !self.expanded);
        self.visible = visible;
        self.expanded = expanded;
        if !expanded && !visible {
            return;
        }
        let roots = &table.linux_mem().tmpfs;
        if !roots.iter().any(|(p, _)| Path::new(p) == self.root) {
            if let Some((dir, _)) = roots.first() {
                self.start(dir.into(), dir.into());
            }
        } else if !visible && self.scan.value.folder != self.root {
            self.start(self.root.clone(), self.root.clone());
        } else if refresh || (opening && self.stale()) {
            self.start(self.root.clone(), self.scan.value.folder.clone());
        }
    }

    pub(super) fn add_previews(&self, rows: &mut Vec<Row>) {
        let Some(i) = rows.iter().position(|r| {
            matches!(
                r,
                Row::System {
                    kind: SysRow::RamFiles,
                    ..
                }
            )
        }) else {
            return;
        };
        let n = self.preview().entries.len().min(PREVIEW_ROWS);
        let children = (0..n)
            .map(|j| Row::FilePreview(Some(j)))
            .chain([Row::FilePreview(None)]);
        rows.splice(i + 1..i + 1, children);
    }

    pub(super) fn preview_row(
        &mut self,
        row: &mut TableRow<'_, '_>,
        index: Option<usize>,
        l: Locale,
    ) -> bool {
        let inv = self.preview();
        let file = index.and_then(|i| inv.entries.get(i));
        let mut jump = None;
        row.col(|ui| {
            ui.add_space(28.0);
            if let Some(e) = file {
                let (text, color) = activity(e, inv, l);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.add(
                        egui::Label::new(RichText::new(e.path.to_string_lossy()).size(12.5))
                            .truncate(),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "{} {} · {text}",
                                fmt_bytes(e.size.allocated, l),
                                l.text("alocados", "allocated")
                            ))
                            .color(color)
                            .size(11.5),
                        )
                        .truncate(),
                    );
                });
            } else if self.scan.busy() {
                ui.colored_label(FILE_COLOR, l.text("Medindo arquivos…", "Measuring files…"));
            } else {
                let msg = if self.scan.error.is_some() {
                    l.text("Leitura incompleta · abrir", "Partial scan · open")
                } else {
                    l.text(
                        "Ver tudo e marcar para revisão",
                        "See all and flag for review",
                    )
                };
                ui.add(egui::Label::new(RichText::new(msg).color(ACCENT_FG)).truncate());
            }
        });
        row.col(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(2.0);
                if let Some(e) = file {
                    ui.label(num(resident(e.size, l)).color(FILE_COLOR));
                }
            });
        });
        for _ in 0..4 {
            row.col(|_| {});
        }
        row.col(|ui| {
            if let Some(e) = file {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(fmt_age(e.age(inv.at))).color(SECONDARY))
                        .on_hover_text(l.text(
                            "Última alteração na varredura",
                            "Last modified at scan time",
                        ));
                });
            }
        });
        row.col(|ui| {
            let text = match file {
                Some(e) if !e.users.is_empty() => user_tip(e, l).replace('\n', " · "),
                Some(_) => l
                    .text("Sem referência aberta visível", "No visible open reference")
                    .into(),
                None => l
                    .text(
                        "Detalhes dos arquivos · não somar à linha principal",
                        "File details · do not add to parent",
                    )
                    .into(),
            };
            ui.add(egui::Label::new(RichText::new(text).weak().small()).truncate());
        });
        row.col(|_| {});
        let resp = row
            .response()
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let clicked = resp.clicked();
        if clicked {
            if let Some(e) = file.filter(|e| e.is_dir) {
                jump = Some(e.path.clone());
            }
        }
        if let Some(e) = file {
            resp.on_hover_text(format!(
                "{}\n{}\n{}",
                e.path.display(),
                user_tip(e, l),
                l.text(
                    "RAM residente deste caminho. Pode incluir páginas mapeadas nos processos.",
                    "Resident RAM at this path. May include pages mapped by processes."
                )
            ));
        }
        if let Some(path) = jump {
            self.start(self.root.clone(), path);
        }
        clicked
    }

    pub(super) fn show(&mut self, ui: &mut Ui, table: &ProcessTable, l: Locale) {
        let compact = ui.ctx().screen_rect().height() < 560.0;
        let kernel = table.linux_mem();
        let b = table.derived().breakdown;
        let mut next = None;
        let busy = self.scan.busy();
        let inv = &self.scan.value;
        let folder = &inv.folder;
        let round_shmem = hundredths(kernel.shmem);
        let round_unmapped = hundredths(b.ram_files);
        let overlap = hundredths(b.pss_shmem);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "{} {}",
                    gib(round_shmem, l),
                    l.text("compartilhados no Linux", "Linux shared memory")
                ))
                .color(SECONDARY),
            );
            ui.label(
                RichText::new(format!(
                    "− {} {}",
                    gib(
                        if b.unsplit_pss == 0 && kernel.shmem >= b.pss_shmem {
                            round_shmem - round_unmapped
                        } else {
                            overlap
                        },
                        l
                    ),
                    l.text("já nos processos", "already in processes")
                ))
                .color(ACCENT_FG),
            );
            if b.unsplit_pss > 0 {
                ui.label(
                    RichText::new(format!(
                        "· {} {}",
                        fmt_bytes(b.unsplit_pss, l),
                        l.text("sem separação no PSS", "without PSS split")
                    ))
                    .color(FILE_COLOR),
                );
            }
            ui.label(
                RichText::new(format!(
                    "{} {} {}",
                    if b.unsplit_pss > 0 {
                        "≥"
                    } else if kernel.shmem < b.pss_shmem {
                        "≈"
                    } else {
                        "="
                    },
                    gib(round_unmapped, l),
                    l.text("fora do PSS", "outside PSS")
                ))
                .color(FILE_COLOR),
            );
        });
        if !compact {
            ui.label(RichText::new(l.text(
            "As pastas abaixo podem incluir páginas já nos processos. O total compartilhado também inclui memfd e arquivos removidos ainda abertos.",
            "Folders below can include pages already in processes. Shared memory also includes memfd and unlinked files still open."
        )).color(MUTED).size(12.0));
            ui.add_space(5.0);
        }
        if kernel.tmpfs.is_empty() {
            ui.label(l.text(
                "Nenhuma montagem tmpfs de usuário encontrada.",
                "No user tmpfs mount found.",
            ));
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!busy, |ui| {
                for (root, used) in &kernel.tmpfs {
                    let active = self.root == Path::new(root);
                    if ui
                        .selectable_label(active, root)
                        .on_hover_text(format!(
                            "{} {}",
                            fmt_bytes(*used, l),
                            l.text("alocados na montagem", "allocated on mount")
                        ))
                        .clicked()
                    {
                        next = Some((PathBuf::from(root), PathBuf::from(root)));
                    }
                }
                ui.separator();
                if ui
                    .add_enabled(*folder != self.root, kit::button(l.text("Subir", "Up")))
                    .clicked()
                {
                    if let Some(parent) = folder.parent() {
                        next = Some((self.root.clone(), parent.to_owned()));
                    }
                }
                if ui
                    .add(kit::button(l.text("Atualizar", "Refresh")))
                    .on_hover_text("F5")
                    .clicked()
                {
                    next = Some((self.root.clone(), folder.clone()));
                }
            });
            if busy {
                ui.colored_label(FILE_COLOR, l.text("Medindo arquivos…", "Measuring files…"));
            } else if let Some(then) = inv.finished {
                ui.label(
                    RichText::new(format!(
                        "{} {} · {} {} · {} {}",
                        l.text("Leitura há", "Scan age"),
                        fmt_age(then.elapsed().as_secs()),
                        fmt_num(inv.total.files as f64, 0, l),
                        l.text("arquivos", "files"),
                        inv.checked,
                        l.text("PIDs lidos", "PIDs checked")
                    ))
                    .size(11.5)
                    .color(SECONDARY),
                )
                .on_hover_text(format!(
                    "{} {}",
                    inv.partial_processes,
                    l.text(
                        "processos com acesso parcial ou indisponível",
                        "processes partially or entirely inaccessible"
                    )
                ));
            }
        });
        if let Some(error) = self.scan.error.as_deref() {
            ui.colored_label(
                FILE_COLOR,
                format!("{} · {error}", l.text("Falha na leitura", "Scan failed")),
            );
        }
        if inv.finished.is_none() {
            if let Some((root, folder)) = next {
                self.start(root, folder);
            }
            return;
        }
        ui.horizontal(|ui| {
            let space = (ui.available_width() - 320.0).max(100.0);
            ui.allocate_ui_with_layout(
                Vec2::new(space, 18.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(folder.display().to_string())
                                .monospace()
                                .color(FILE_COLOR),
                        )
                        .truncate(),
                    )
                    .on_hover_text(folder.display().to_string());
                },
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (what, alloc) = (l.text("na RAM", "in RAM"), l.text("alocados", "allocated"));
                ui.label(format!(
                    "{} {what}  ·  {} {alloc}",
                    resident(inv.total, l),
                    fmt_bytes(inv.total.allocated, l)
                ));
            });
        });
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.view.query)
                .desired_width((ui.available_width() * 0.21).clamp(145.0,210.0)).hint_text(l.text("Filtrar nome, app ou PID", "Filter name, app or PID"));
            ui.add(edit);
            if ui.checkbox(&mut self.view.review_only, l.text("Sem uso detectado", "No use detected"))
                .on_hover_text(l.text("Sem referência aberta visível, sem erros de percurso e sem mudanças nos últimos 30 minutos. Ao ativar, desmarca itens em uso.", "No visible open references, traversal errors or changes in the last 30 minutes. Enabling this unflags items in use.")).changed() {
                self.view.reconcile(inv);
                self.copied = false;
            }
            ui.checkbox(&mut self.view.large_only, "≥ 100 MiB")
                .on_hover_text(l.text("Pelo menos 100 MiB alocados, incluindo o que está em swap", "At least 100 MiB allocated, including swapped pages"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled(!self.view.marked.is_empty(), kit::button(if self.copied { l.text("Copiados", "Copied") } else { l.text("Copiar caminhos", "Copy paths") })).clicked() {
                    let paths = inv.entries.iter().filter(|e| self.view.marked(e))
                        .map(|e| e.path.display().to_string()).collect::<Vec<_>>();
                    ui.ctx().copy_text(paths.join("\n"));
                    self.copied = true;
                }
                if ui.add_enabled(!self.view.marked.is_empty(),kit::button(l.text("Desmarcar", "Unmark all"))).clicked() {
                    self.view.marked.clear();
                    self.copied = false;
                }
            });
        });

        let rows = self.view.filtered(inv);
        let mut selected = Sizes::default();
        let marked_here = if self.view.marked.is_empty() {
            0
        } else {
            rows.iter().filter(|e| self.view.marked(e)).count()
        };
        let hidden = self.view.marked.len().saturating_sub(marked_here);
        let mut shown = Sizes::default();
        for e in &inv.entries {
            if !self.view.marked.is_empty() && self.view.marked(e) {
                selected.add(&e.size);
            }
        }
        for e in &rows {
            shown.add(&e.size);
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "{} {} · {} {} · {} {}",
                    l.text("Exibindo", "Showing"),
                    rows.len(),
                    resident(shown, l),
                    l.text("na RAM", "in RAM"),
                    fmt_bytes(shown.allocated, l),
                    l.text("alocados", "allocated")
                ))
                .color(SECONDARY)
                .size(12.0),
            );
            if !self.view.marked.is_empty() {
                ui.separator();
                ui.label(
                    RichText::new(format!(
                        "{} {} · {} {} · {} {}",
                        l.text("Seleção", "Selected"),
                        self.view.marked.len(),
                        resident(selected, l),
                        l.text("na RAM", "in RAM"),
                        fmt_bytes(selected.allocated, l),
                        l.text("alocados", "allocated")
                    ))
                    .color(ACCENT_FG)
                    .size(12.0),
                );
            }
            if hidden > 0 {
                ui.colored_label(
                    FILE_COLOR,
                    format!("{hidden} {}", l.text("fora do filtro", "hidden by filter")),
                );
            }
            if inv.total.partial() {
                ui.colored_label(
                    FILE_COLOR,
                    if inv.total.errors > 0 {
                        format!(
                            "{} · {}",
                            l.text("Leitura parcial", "Partial reading"),
                            inv.total.errors
                        )
                    } else {
                        l.text("Leitura parcial", "Partial reading").to_owned()
                    },
                )
                .on_hover_text(format!(
                    "{} {} · {} {}",
                    fmt_bytes(inv.total.unknown, l),
                    l.text("sem medição de RAM", "without RAM readings"),
                    inv.total.errors,
                    l.text("itens inacessíveis", "inaccessible entries")
                ));
            }
        });
        ui.label(RichText::new(l.text(
            "Marque para revisar. Nem todo processo permite consulta. A ausência de uso visível não garante que seja seguro apagar.",
            "Flag for review. Some processes restrict access. No visible use does not guarantee that a file can be deleted safely."
        )).color(MUTED).size(11.5));
        if !compact {
            ui.add_space(4.0);
        }
        if rows.is_empty() {
            ui.label(l.text(
                "Nenhum item com espaço alocado corresponde ao filtro.",
                "No allocated entries match this filter.",
            ));
        } else {
            let width = ui.available_width();
            let by_allocated = self.view.by_allocated;
            let sort_name = |allocated| {
                if by_allocated == allocated {
                    " ▼"
                } else {
                    ""
                }
            };
            let mut jump = None;
            let mut mark_all = marked_here == rows.len();
            let id = (
                folder,
                self.view.review_only,
                self.view.large_only,
                self.view.query.clone(),
                by_allocated,
            );
            ui.push_id(id, |ui| {
                TableBuilder::new(ui)
                    .striped(true)
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::exact(24.0))
                    .column(Column::remainder().at_least(145.0).clip(true))
                    .column(Column::exact(105.0))
                    .column(Column::exact(105.0))
                    .column(Column::exact(86.0))
                    .column(Column::exact((width * 0.26).clamp(196.0, 320.0)).clip(true))
                    .column(Column::exact(70.0))
                    .min_scrolled_height(0.0)
                    .header(if compact { 20.0 } else { 25.0 }, |mut header| {
                        header.col(|ui| {
                            if ui
                                .add(
                                    egui::Checkbox::without_text(&mut mark_all)
                                        .indeterminate(marked_here > 0 && marked_here < rows.len()),
                                )
                                .on_hover_text(l.text(
                                    "Marcar ou desmarcar os itens visíveis no filtro",
                                    "Toggle items matching the filter",
                                ))
                                .changed()
                            {
                                for entry in &rows {
                                    self.view.mark(entry, mark_all);
                                }
                                self.copied = false;
                            }
                        });
                        header.col(|ui| {
                            ui.weak(l.text("Pasta ou arquivo", "Folder or file"));
                        });
                        for allocated in [false, true] {
                            header.col(|ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let name = if allocated {
                                        l.text("Alocado", "Allocated")
                                    } else {
                                        "RAM"
                                    };
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(format!(
                                                    "{name}{}",
                                                    sort_name(allocated)
                                                ))
                                                .color(if by_allocated == allocated {
                                                    ACCENT_FG
                                                } else {
                                                    SECONDARY
                                                }),
                                            )
                                            .frame(false),
                                        )
                                        .on_hover_text(if allocated {
                                            l.text(
                                                "Blocos ocupados, inclusive fora da RAM",
                                                "Allocated blocks, including those outside RAM",
                                            )
                                        } else {
                                            l.text(
                                                "Páginas residentes na varredura, sem o zram",
                                                "Pages resident at scan time, excluding zram",
                                            )
                                        })
                                        .clicked()
                                    {
                                        self.view.by_allocated = allocated;
                                    }
                                });
                            });
                        }
                        header.col(|ui| {
                            ui.add_space(8.0);
                            ui.weak(l.text("Alterado", "Modified"));
                        });
                        header.col(|ui| {
                            ui.weak(l.text("Uso detectado", "Detected use"));
                        });
                        header.col(|_| {});
                    })
                    .body(|body| {
                        body.rows(if compact { 27.0 } else { 35.0 }, rows.len(), |mut row| {
                            let e = rows[row.index()];
                            let mut checked = self.view.marked(e);
                            row.set_selected(checked);
                            row.col(|ui| {
                                if ui.checkbox(&mut checked, "").changed() {
                                    self.view.mark(e, checked);
                                    self.copied = false;
                                }
                            });
                            row.col(|ui| {
                                let name = e.path.file_name().unwrap_or_default().to_string_lossy();
                                let text = if e.is_dir {
                                    format!("▶  {name}")
                                } else {
                                    name.to_string()
                                };
                                let r = ui
                                    .add_enabled(
                                        !busy || !e.is_dir,
                                        egui::Label::new(RichText::new(text).color(if e.is_dir {
                                            ACCENT_FG
                                        } else {
                                            TEXT
                                        }))
                                        .truncate()
                                        .sense(
                                            if e.is_dir {
                                                Sense::click()
                                            } else {
                                                Sense::hover()
                                            },
                                        ),
                                    )
                                    .on_hover_text(format!(
                                        "{}\n{} {}",
                                        e.path.display(),
                                        e.size.files,
                                        l.text("arquivos", "files")
                                    ));
                                if e.is_dir
                                    && r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
                                {
                                    jump = Some(e.path.clone());
                                }
                            });
                            row.col(|ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(num(resident(e.size, l)).color(FILE_COLOR));
                                });
                            });
                            row.col(|ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(num(fmt_bytes(e.size.allocated, l)).color(SECONDARY));
                                });
                            });
                            row.col(|ui| {
                                ui.add_space(8.0);
                                ui.colored_label(SECONDARY, fmt_age(e.age(inv.at)));
                            });
                            row.col(|ui| {
                                let (text, color) = activity(e, inv, l);
                                ui.add(
                                    egui::Label::new(RichText::new(text).color(color).size(12.0))
                                        .truncate(),
                                )
                                .on_hover_text(user_tip(e, l));
                            });
                            row.col(|ui| {
                                if ui
                                    .small_button(l.text("Copiar", "Copy"))
                                    .on_hover_text(e.path.display().to_string())
                                    .clicked()
                                {
                                    ui.ctx().copy_text(e.path.display().to_string());
                                }
                            });
                        })
                    });
            });
            if let Some(path) = jump {
                next = Some((self.root.clone(), path));
            }
        }
        if let Some((root, path)) = next {
            self.start(root, path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inventory() -> Inventory {
        let names = ["active", "legitimate test", "recent", "missing", "small"];
        let mut inv = Inventory {
            folder: "/tmp".into(),
            at: 4000,
            checked: 1,
            finished: Some(std::time::Instant::now()),
            ..Default::default()
        };
        for (i, name) in names.iter().enumerate() {
            let size = Sizes {
                allocated: if i == 4 { 4096 } else { LARGE_FILE + i as u64 },
                resident: 4096,
                modified: if i == 2 { 3900 } else { 10 },
                errors: u64::from(i == 3),
                ..Default::default()
            };
            inv.total.add(&size);
            inv.entries.push(Entry {
                path: inv.folder.join(name),
                is_dir: true,
                inode: 5 + i as u64,
                size,
                users: Default::default(),
            });
        }
        inv.entries[0].users.insert(123, "postgres".into());
        inv
    }

    #[test]
    fn review_filters_combine_without_treating_allocated_space_as_resident() {
        let inv = inventory();
        let mut view = FolderView {
            review_only: true,
            large_only: true,
            ..Default::default()
        };
        let rows = view.filtered(&inv);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, Path::new("/tmp/legitimate test"));
        assert_eq!(rows[0].size.resident, 4096);
        view.large_only = false;
        assert_eq!(view.filtered(&inv).len(), 2);
        view.review_only = false;
        for q in ["PosTgRes", "123", " active "] {
            view.query = q.to_string();
            assert_eq!(view.filtered(&inv)[0].path, Path::new("/tmp/active"));
        }
        view.query.clear();
        view.by_allocated = true;
        assert_eq!(view.filtered(&inv)[0].path, Path::new("/tmp/missing"));
        let partial = Sizes {
            unknown: 4096,
            ..Default::default()
        };
        assert_eq!(resident(partial, Locale::Portuguese), "—");
        assert!(resident(
            Sizes {
                resident: 4096,
                ..partial
            },
            Locale::English
        )
        .starts_with("≥ 4.0 KiB"));
    }

    #[test]
    fn selection_cannot_follow_a_replacement_or_stay_flagged_after_activity() {
        let mut inv = inventory();
        let mut view = FolderView {
            review_only: true,
            ..Default::default()
        };
        view.mark(&inv.entries[1], true);
        view.mark(&inv.entries[4], true);
        view.reconcile(&inv);
        assert_eq!(view.marked.len(), 2);
        inv.entries[1].inode += 1000;
        inv.entries[4].users.insert(685, "app".into());
        view.reconcile(&inv);
        assert!(view.marked.is_empty());
    }

    #[test]
    fn parent_restores_filter_flags_and_expanded_previews_without_rereading() {
        let mut browser = Browser {
            root: "/tmp".into(),
            ..Default::default()
        };
        browser.scan.value = inventory();
        browser.view.query = "test".to_string();
        browser.view.mark(&browser.scan.value.entries[1], true);
        let root = Path::new("/tmp");
        assert!(browser.navigate(root, &root.join("legitimate test")));
        assert!(browser.view.marked.is_empty());
        assert_eq!(browser.preview().folder, root);
        let mut rows = vec![
            Row::System {
                kind: SysRow::RamFiles,
                bytes: 34,
            },
            Row::CpuGap,
        ];
        browser.add_previews(&mut rows);
        assert_eq!(rows[1], Row::FilePreview(Some(0)));
        assert_eq!(rows[5], Row::FilePreview(Some(4)));
        assert_eq!(rows[6], Row::FilePreview(None));
        assert_eq!(rows.last(), Some(&Row::CpuGap));
        assert!(!browser.navigate(root, root));
        assert_eq!(browser.scan.value.folder, root);
        assert_eq!(browser.view.query, "test");
        assert!(browser.view.marked(&browser.scan.value.entries[1]));
        let shm = Path::new("/dev/shm");
        assert!(browser.navigate(shm, shm));
        assert!(browser.parents.is_empty());
        assert!(browser.view.marked.is_empty());
    }
}
