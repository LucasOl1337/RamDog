//! Memory breakdown, CPU split/gap, pressure/thief accounting, and derived UI aggregates.

use std::collections::HashMap;

use egui::Color32;

use crate::categories::Category;
use crate::config::{Locale, MemMetric};
use crate::identity;
use crate::kit::{fmt_bytes_short, fmt_gb, fmt_pct};
use crate::pressure::{self, StealKind};
use crate::procs::{KernelMem, MemStatus, ProcInfo};

use super::query::{metric_available, metric_of};

/// Non-process portions of physical memory in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum SysRow {
    PagedPool,
    NonPagedPool,
    /// Linux: files stored in tmpfs (`/tmp`, `/dev/shm`), resident or compressed in zram.
    RamFiles,
    /// Linux: portion of zram holding swapped-out process pages.
    ZramSwap,
    /// Linux: unreclaimable slab, stacks, page tables, vmalloc.
    LinuxKernel,
    SharedAndCache,
}

impl SysRow {
    pub(in crate::app) fn label_for(self, locale: Locale) -> &'static str {
        match self {
            SysRow::PagedPool => locale.text("Kernel — pool paginado", "Kernel — paged pool"),
            SysRow::NonPagedPool => {
                locale.text("Kernel — pool não-paginado", "Kernel — non-paged pool")
            }
            SysRow::RamFiles => locale.text(
                "Arquivos em RAM (/tmp, /dev/shm)",
                "Files in RAM (/tmp, /dev/shm)",
            ),
            SysRow::ZramSwap => locale.text(
                "Swap comprimido de processos (zram)",
                "Compressed process swap (zram)",
            ),
            SysRow::LinuxKernel => locale.text(
                "Kernel (slab, pilhas, tabelas de página)",
                "Kernel (slab, stacks, page tables)",
            ),
            SysRow::SharedAndCache if cfg!(target_os = "linux") => locale.text(
                "Bibliotecas compartilhadas, cache preso e drivers",
                "Shared libraries, pinned cache, and drivers",
            ),
            SysRow::SharedAndCache => locale.text(
                "Compartilhado, cache e tabelas",
                "Shared, cache, and tables",
            ),
        }
    }

    pub(in crate::app) fn tip_for(self, locale: Locale) -> &'static str {
        match self {
            SysRow::PagedPool => locale.text(
                concat!(
                    "Memória do kernel e dos drivers que pode ser paginada ao disco.\n\n",
                    "Não pertence a processo nenhum, por isso nunca aparece no Gerenciador de ",
                    "Tarefas. Acima de ~2 GB costuma indicar vazamento de driver."
                ),
                concat!(
                    "Kernel and driver memory that can be paged to disk.\n\n",
                    "It belongs to no process, so it never appears in Task Manager. Above ~2 GB often points to a driver leak."
                ),
            ),
            SysRow::NonPagedPool => locale.text(
                concat!(
                    "Memória do kernel que nunca sai da RAM física — filas de I/O, estruturas de ",
                    "driver, buffers de rede.\n\nSempre residente, sempre invisível na lista de processos."
                ),
                "Kernel memory that never leaves physical RAM — I/O queues, driver structures, and network buffers.\n\nAlways resident, always invisible in the process list.",
            ),
            SysRow::RamFiles => locale.text(
                concat!(
                    "Arquivos guardados em tmpfs. No Omarchy o /tmp é RAM: tudo que agentes, ",
                    "builds e testes deixam lá ocupa memória até alguém apagar.\n\n",
                    "Quando a RAM aperta, esses arquivos vão para o zram (swap comprimido na ",
                    "própria RAM) e continuam custando memória, só que sem aparecer em processo ",
                    "nenhum. Esta linha soma a parte residente e a parte que está no zram.\n\n",
                    "Para liberar: apagar os arquivos. Matar processo não devolve nada aqui."
                ),
                concat!(
                    "Files stored in tmpfs. On Omarchy /tmp is RAM: whatever agents, builds and tests leave there uses memory until someone deletes it.\n\n",
                    "Under pressure these files move to zram (compressed swap inside RAM) and keep costing memory without showing up in any process. This row adds the resident part and the part in zram.\n\n",
                    "To free it, delete the files. Killing processes returns nothing here."
                ),
            ),
            SysRow::ZramSwap => locale.text(
                concat!(
                    "Páginas de processos que o kernel tirou da RAM e comprimiu no zram. ",
                    "Elas não entram na coluna RAM do processo (que é só o residente), mas o zram ",
                    "que as guarda ocupa RAM de verdade.\n\n",
                    "Rateado pelo swap de cada processo; o detalhe por processo está no inspetor."
                ),
                concat!(
                    "Process pages the kernel moved out of RAM and compressed in zram. They are not in the process RAM column (resident only), but the zram holding them uses real RAM.\n\n",
                    "Split by each process's swap; per-process detail is in the inspector."
                ),
            ),
            SysRow::LinuxKernel => locale.text(
                concat!(
                    "Memória do kernel que não volta sozinha: slab não-recuperável, pilhas de ",
                    "thread, tabelas de página, percpu e vmalloc (inclui parte do driver de GPU).\n\n",
                    "Não pertence a processo nenhum. Acima de ~3 GB vale desconfiar de vazamento."
                ),
                concat!(
                    "Kernel memory that is not reclaimed on its own: unreclaimable slab, thread stacks, page tables, percpu and vmalloc (includes part of the GPU driver).\n\n",
                    "It belongs to no process. Above ~3 GB, suspect a leak."
                ),
            ),
            SysRow::SharedAndCache if cfg!(target_os = "linux") => locale.text(
                concat!(
                    "O que sobra do \"em uso\" depois de descontar a memória privada dos ",
                    "processos, os arquivos em RAM, o zram e o kernel.\n\n",
                    "É sobretudo biblioteca compartilhada residente (contada uma vez só aqui), ",
                    "cache de arquivo que o kernel não considera liberável e memória de driver.\n\n",
                    "Calculado por diferença: é um resto, não uma medição direta."
                ),
                concat!(
                    "What remains of \"in use\" after subtracting private process memory, files in RAM, zram and the kernel.\n\n",
                    "Mostly resident shared libraries (counted once here), file cache the kernel does not consider reclaimable, and driver memory.\n\n",
                    "Calculated by difference: a remainder, not a direct measurement."
                ),
            ),
            SysRow::SharedAndCache => locale.text(
                concat!(
                    "O que sobra do \"em uso\" depois de descontar a memória privada dos processos ",
                    "e os dois pools do kernel.\n\n",
                    "É sobretudo memória compartilhada residente (DLLs e seções mapeadas em vários ",
                    "processos, contadas uma vez só aqui), mais cache de arquivos residente, tabelas ",
                    "de página e páginas travadas por driver de GPU.\n\n",
                    "Calculado por diferença — é um resto, não uma medição direta."
                ),
                concat!(
                    "What remains of \"in use\" after subtracting private process memory and the two kernel pools.\n\n",
                    "Mostly resident shared memory (DLLs and mapped sections counted once here), resident file cache, page tables, and GPU-driver locked pages.\n\n",
                    "Calculated by difference — it is a remainder, not a direct measurement."
                ),
            ),
        }
    }

    pub(in crate::app) fn color(self) -> Color32 {
        match self {
            SysRow::PagedPool => Color32::from_rgb(216, 130, 88),
            SysRow::NonPagedPool => Color32::from_rgb(190, 108, 74),
            SysRow::RamFiles => Color32::from_rgb(214, 170, 72),
            SysRow::ZramSwap => Color32::from_rgb(170, 120, 210),
            SysRow::LinuxKernel => Color32::from_rgb(216, 130, 88),
            SysRow::SharedAndCache => Color32::from_rgb(120, 132, 150),
        }
    }
}

/// Partition of physical "in use" memory on private-memory basis so parts sum to `used`.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(in crate::app) struct MemBreakdown {
    pub used: u64,
    pub private: u64,
    pub paged_pool: u64,
    pub nonpaged_pool: u64,
    pub ram_files: u64,
    pub zram_swap: u64,
    pub linux_kernel: u64,
    pub shared_and_cache: u64,
    pub kernel_ok: bool,
}

impl MemBreakdown {
    pub(in crate::app) fn parts(&self) -> Vec<(SysRow, u64)> {
        if cfg!(target_os = "linux") {
            vec![
                (SysRow::RamFiles, self.ram_files),
                (SysRow::ZramSwap, self.zram_swap),
                (SysRow::LinuxKernel, self.linux_kernel),
            ]
        } else {
            vec![
                (SysRow::PagedPool, self.paged_pool),
                (SysRow::NonPagedPool, self.nonpaged_pool),
            ]
        }
    }

    pub(in crate::app) fn measured(&self) -> u64 {
        self.parts()
            .iter()
            .fold(self.private, |acc, (_, b)| acc.saturating_add(*b))
    }

    pub(in crate::app) fn non_process(&self) -> u64 {
        self.parts()
            .iter()
            .fold(self.shared_and_cache, |acc, (_, b)| acc.saturating_add(*b))
    }
}

/// Entry for the footer "Largest now" summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app) struct Largest {
    pub name: String,
    pub cat: Category,
    pub bytes: u64,
    pub count: usize,
    pub measured: usize,
    pub top: u64,
}

/// Snapshot-level derived aggregates cached across visual repaints.
#[derive(Default)]
pub(in crate::app) struct UiDerived {
    pub breakdown: MemBreakdown,
    pub pressure: pressure::Snapshot,
    pub thieves: Vec<pressure::Thief>,
    pub cpu_split: Option<CpuSplit>,
    pub cat_totals: HashMap<Category, (u64, usize)>,
    pub private_cat_totals: HashMap<Category, (u64, usize)>,
    pub linux_memory_summary: String,
    pub metric_total: u64,
}

/// Top CPU meter vs sum of listed processes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct CpuSplit {
    pub total: f32,
    pub listed: f32,
    pub children: f32,
}

impl CpuSplit {
    pub(in crate::app) fn unlisted(&self) -> f32 {
        (self.total - self.listed).max(0.0)
    }

    pub(in crate::app) fn unlisted_chip(&self, locale: Locale) -> Option<(String, String)> {
        let u = self.unlisted();
        if u < 3.0 || u < self.total * 0.2 {
            return None;
        }
        Some((
            format!(
                "{} {}",
                locale.text("fora da lista", "not listed"),
                fmt_pct(u, locale)
            ),
            self.explain(locale),
        ))
    }

    pub(in crate::app) fn explain(&self, locale: Locale) -> String {
        let u = self.unlisted();
        let kids = self.children.min(u);
        let rest = u - kids;
        let mut t = if locale == Locale::Portuguese {
            format!(
                "Na lista agora: {} (soma de todos os processos, mesmo os que arredondam pra 0,0%).\nFora da lista: {}",
                fmt_pct(self.listed, locale),
                fmt_pct(u, locale),
            )
        } else {
            format!(
                "Listed now: {} (sum of all processes, including those rounded to 0.0%).\nNot listed: {}",
                fmt_pct(self.listed, locale),
                fmt_pct(u, locale),
            )
        };
        if kids >= 0.05 {
            if locale == Locale::Portuguese {
                t.push_str(&format!(
                    "\n  · {} em processos que nasceram e morreram entre duas amostras (rg, git, cc, shells). O pai mostra isso como “+filhos” na coluna CPU.",
                    fmt_pct(kids, locale)
                ));
            } else {
                t.push_str(&format!(
                    "\n  · {} in processes that started and exited between two samples (rg, git, cc, shells). The parent shows this as “+children” in the CPU column.",
                    fmt_pct(kids, locale)
                ));
            }
        }
        if rest >= 0.05 {
            if locale == Locale::Portuguese {
                t.push_str(&format!(
                    "\n  · {} em interrupções, trabalho do kernel sem PID e processos curtos ainda sem pai que os recolhesse.",
                    fmt_pct(rest, locale)
                ));
            } else {
                t.push_str(&format!(
                    "\n  · {} in interrupts, kernel work without a PID, and short-lived processes whose parent has not reaped them yet.",
                    fmt_pct(rest, locale)
                ));
            }
        }
        t.push_str(locale.text(
            "\n\nIntervalo menor (a cada 1s) pega mais processo curto na lista.",
            "\n\nA shorter interval (every 1s) captures more short-lived processes in the list.",
        ));
        t
    }
}

/// Processes summed by name for CPU gap attribution.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct NameShare {
    pub name: String,
    pub count: usize,
    pub pct: f32,
}

impl NameShare {
    pub(in crate::app) fn label(&self, locale: Locale) -> String {
        if self.count > 1 {
            format!(
                "{} ×{} {}",
                self.name,
                self.count,
                fmt_pct(self.pct, locale)
            )
        } else {
            format!("{} {}", self.name, fmt_pct(self.pct, locale))
        }
    }
}

/// Content of the synthetic `Row::CpuGap` row.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct CpuGap {
    pub split: CpuSplit,
    pub parents: Vec<NameShare>,
    pub born: Vec<NameShare>,
}

impl CpuGap {
    pub(in crate::app) fn total(&self) -> f32 {
        self.split.unlisted() + self.born.iter().map(|b| b.pct).sum::<f32>()
    }

    pub(in crate::app) fn summary(&self, locale: Locale) -> String {
        let mut parts: Vec<String> = self
            .born
            .iter()
            .filter(|b| b.pct >= 0.5)
            .take(3)
            .map(|b| format!("{} {}", locale.text("novo:", "new:"), b.label(locale)))
            .collect();
        let kids: Vec<String> = self
            .parents
            .iter()
            .filter(|p| p.pct >= 0.5)
            .take(3)
            .map(|p| p.label(locale))
            .collect();
        if !kids.is_empty() {
            parts.push(format!(
                "{} {}",
                locale.text("filhos curtos de", "short children of"),
                kids.join(", ")
            ));
        }
        if parts.is_empty() {
            return locale
                .text(
                    "processos de vida curta e kernel",
                    "short-lived processes and kernel",
                )
                .to_string();
        }
        parts.join(" · ")
    }

    pub(in crate::app) fn tip(&self, locale: Locale) -> String {
        let mut t = locale
            .text(
                "CPU que o medidor do topo cobrou e nenhuma outra linha mostra. Com ela, a coluna soma o medidor.\n\n",
                "CPU the top meter charged that no other row shows. With it, the column adds up to the meter.\n\n",
            )
            .to_string();
        t.push_str(&self.split.explain(locale));
        if !self.parents.is_empty() {
            t.push_str(locale.text(
                "\n\nQuem recolheu os processos curtos (o kernel credita o filho ao pai):",
                "\n\nWho reaped the short-lived processes (the kernel credits the child to the parent):",
            ));
            for p in self.parents.iter().take(8) {
                t.push_str(&format!("\n  {}", p.label(locale)));
            }
        }
        if !self.born.is_empty() {
            t.push_str(locale.text(
                "\n\nNasceram com a ordem congelada (ganham linha quando o mouse sair da tabela):",
                "\n\nStarted while the order was frozen (they get a row when the pointer leaves the table):",
            ));
            for b in self.born.iter().take(8) {
                t.push_str(&format!("\n  {}", b.label(locale)));
            }
        }
        t
    }
}

pub(super) fn by_name<'a>(items: impl Iterator<Item = (&'a str, f32)>) -> Vec<NameShare> {
    let mut acc: HashMap<&str, (usize, f32)> = HashMap::new();
    for (name, pct) in items {
        let e = acc.entry(name).or_default();
        e.0 += 1;
        e.1 += pct;
    }
    let mut out: Vec<NameShare> = acc
        .into_iter()
        .map(|(name, (count, pct))| NameShare {
            name: name.to_string(),
            count,
            pct,
        })
        .collect();
    out.sort_by(|a, b| b.pct.total_cmp(&a.pct).then_with(|| a.name.cmp(&b.name)));
    out
}

pub(super) fn proc_age_secs(p: &ProcInfo, now_ft: i64) -> u64 {
    ((now_ft - p.create_time).max(0) / 10_000_000) as u64
}

pub(super) fn steal_of(
    p: &ProcInfo,
    metric: MemMetric,
    ncpu: usize,
    now_ft: i64,
) -> Option<StealKind> {
    let leftover = identity::leftover_reason(&p.cmdline, p.kernel_state, p.has_window).is_some();
    pressure::steal_kind(
        leftover,
        &p.cmdline,
        p.cpu_pct,
        metric_of(metric, p),
        ncpu as u32,
        proc_age_secs(p, now_ft),
    )
}

pub(super) fn calculate_breakdown(
    procs: &[ProcInfo],
    mem: &MemStatus,
    kernel: &KernelMem,
) -> MemBreakdown {
    let used = mem.used_phys();
    let private: u64 = procs.iter().map(|p| p.private_ws).sum();
    let (paged, nonpaged) = if kernel.ok {
        (kernel.paged_pool, kernel.nonpaged_pool)
    } else {
        (0, 0)
    };
    let mut b = MemBreakdown {
        used,
        private,
        paged_pool: paged,
        nonpaged_pool: nonpaged,
        kernel_ok: kernel.ok,
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    if kernel.ok {
        let l = &kernel.linux;
        let proc_swap: u64 = procs.iter().map(|p| p.swap).sum();
        let swap = l.swap_used.max(l.zram_orig).max(1);
        let zram_procs = (l.zram_used as u128 * proc_swap.min(swap) as u128 / swap as u128) as u64;
        b.zram_swap = zram_procs;
        b.ram_files = l
            .shmem
            .saturating_add(l.zram_used.saturating_sub(zram_procs));
        b.linux_kernel = l.kernel;
    }
    b.shared_and_cache = used.saturating_sub(b.measured());
    b
}

#[allow(clippy::too_many_arguments)]
pub(super) fn calculate_pressure_snap(
    procs: &[ProcInfo],
    cats: &HashMap<u32, Category>,
    mem: &MemStatus,
    kernel: &KernelMem,
    load1: Option<f32>,
    gpu_pct: Option<f32>,
    ncpu: usize,
    ram_files: u64,
) -> pressure::Snapshot {
    let _ = kernel;
    pressure::Snapshot {
        load1,
        ncpu: ncpu as u32,
        swap_used: mem.swap_used,
        swap_total: mem.swap_total,
        gpu_pct,
        game_open: procs
            .iter()
            .any(|p| cats.get(&p.pid).copied().unwrap_or(Category::Other) == Category::Games),
        #[cfg(target_os = "linux")]
        zram_used: kernel.linux.zram_used,
        #[cfg(not(target_os = "linux"))]
        zram_used: 0,
        ram_files,
    }
}

pub(super) fn calculate_thieves(
    procs: &[ProcInfo],
    metric: MemMetric,
    ncpu: usize,
    now_ft: i64,
    game: bool,
) -> Vec<pressure::Thief> {
    let mut out: Vec<pressure::Thief> = procs
        .iter()
        .filter_map(|p| {
            let kind = steal_of(p, metric, ncpu, now_ft)?;
            let cores = pressure::cores(p.cpu_pct, ncpu as u32);
            if !pressure::notable(kind, cores, game) {
                return None;
            }
            Some(pressure::Thief {
                pid: p.pid,
                label: identity::of(p).label,
                kind,
                cores,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.kind
            .rank()
            .cmp(&a.kind.rank())
            .then(
                b.cores
                    .partial_cmp(&a.cores)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
            .then(a.pid.cmp(&b.pid))
    });
    out.truncate(5);
    out
}

pub(super) fn calculate_cpu_split(procs: &[ProcInfo], total_cpu: Option<f32>) -> Option<CpuSplit> {
    let total = total_cpu?;
    let mut listed = 0.0f32;
    let mut children = 0.0f32;
    for p in procs {
        listed += p.cpu_raw_pct;
        children += p.cpu_children_pct;
    }
    Some(CpuSplit {
        total,
        listed,
        children,
    })
}

pub(super) type CatTotals = HashMap<Category, (u64, usize)>;

pub(super) fn calculate_cat_totals_pair(
    procs: &[ProcInfo],
    cats: &HashMap<u32, Category>,
    metric: MemMetric,
) -> (CatTotals, CatTotals, u64) {
    let mut totals: HashMap<Category, (u64, usize)> = HashMap::with_capacity(Category::ALL.len());
    let mut private_totals: HashMap<Category, (u64, usize)> =
        HashMap::with_capacity(Category::ALL.len());
    let mut metric_total = 0u64;
    for p in procs {
        let cat = cats.get(&p.pid).copied().unwrap_or(Category::Other);
        let m = metric_of(metric, p);
        metric_total += m;
        let e = totals.entry(cat).or_default();
        e.0 += m;
        e.1 += 1;
        let pe = private_totals.entry(cat).or_default();
        pe.0 += p.private_ws;
        pe.1 += 1;
    }
    (totals, private_totals, metric_total)
}

#[cfg(target_os = "linux")]
pub(super) fn calculate_linux_memory_summary(procs: &[ProcInfo], locale: Locale) -> String {
    let mut measured = 0usize;
    let mut uss = 0u64;
    let mut pss = 0u64;
    for p in procs {
        if let Some((u, ps)) = p.linux_memory {
            measured += 1;
            uss += u;
            pss += ps;
        }
    }
    if locale == Locale::Portuguese {
        format!(
            "Processos: {} de RAM · {} privados · leitura de {}/{} processos.\nRAM divide a memória compartilhada; privado conta apenas páginas exclusivas. Leituras ausentes não entram nas somas. A RAM global também inclui o kernel e outras alocações.",
            fmt_gb(pss, locale),
            fmt_gb(uss, locale),
            measured,
            procs.len()
        )
    } else {
        format!(
            "Processes: {} RAM · {} private · readings for {}/{} processes.\nRAM splits shared memory; private counts exclusive pages only. Missing readings are excluded from sums. Global RAM also includes the kernel and other allocations.",
            fmt_gb(pss, locale),
            fmt_gb(uss, locale),
            measured,
            procs.len()
        )
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn calculate_linux_memory_summary(_procs: &[ProcInfo], _locale: Locale) -> String {
    String::new()
}

pub(super) fn calculate_largest_now(
    procs: &[ProcInfo],
    cats: &HashMap<u32, Category>,
    metric: MemMetric,
    group_apps: bool,
    n: usize,
) -> Vec<Largest> {
    let mut by_key: HashMap<String, Largest> = HashMap::with_capacity(procs.len() / 2);
    for p in procs {
        let (key, label) = if group_apps {
            let id = identity::of(p);
            (id.key, Some(id.label))
        } else {
            (format!("pid:{}", p.pid), None)
        };
        let bytes = metric_of(metric, p);
        let cat = cats.get(&p.pid).copied().unwrap_or(Category::Other);
        let e = by_key.entry(key).or_insert_with(|| Largest {
            name: String::new(),
            cat,
            bytes: 0,
            count: 0,
            measured: 0,
            top: 0,
        });
        e.bytes += bytes;
        e.count += 1;
        if metric_available(metric, p) {
            e.measured += 1;
        }
        if e.name.is_empty() || bytes > e.top {
            e.top = bytes;
            e.cat = cat;
            e.name = label.unwrap_or_else(|| p.name.clone());
        }
    }
    let mut top: Vec<Largest> = by_key.into_values().collect();
    top.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    top.truncate(n);
    top
}

pub(super) fn sys_row_tip(
    kind: SysRow,
    procs: &[ProcInfo],
    kernel: &KernelMem,
    locale: Locale,
) -> String {
    let _ = (procs, kernel);
    let mut tip = kind.tip_for(locale).to_string();
    #[cfg(target_os = "linux")]
    {
        let l = &kernel.linux;
        match kind {
            SysRow::RamFiles => {
                if !l.tmpfs.is_empty() {
                    tip.push_str(locale.text("\n\nOcupado por tmpfs:", "\n\nUsed per tmpfs:"));
                    for (dir, bytes) in l.tmpfs.iter().filter(|(_, b)| *b > 0) {
                        tip.push_str(&format!("\n{dir}  {}", fmt_bytes_short(*bytes, locale)));
                    }
                }
                if !l.tmp_top.is_empty() {
                    tip.push_str(
                        locale.text("\n\nPastas que mais pesam:", "\n\nHeaviest folders:"),
                    );
                    for (dir, bytes) in &l.tmp_top {
                        tip.push_str(&format!("\n{}  {dir}", fmt_bytes_short(*bytes, locale)));
                    }
                }
            }
            SysRow::ZramSwap => {
                if l.zram_orig > 0 {
                    tip.push_str(&format!(
                        "\n\n{} {} {} {}.",
                        locale.text("O zram guarda", "zram holds"),
                        fmt_bytes_short(l.zram_orig, locale),
                        locale.text("descomprimidos em", "uncompressed in"),
                        fmt_bytes_short(l.zram_used, locale)
                    ));
                }
                let mut top: Vec<&ProcInfo> = procs.iter().filter(|p| p.swap > 0).collect();
                top.sort_by_key(|p| std::cmp::Reverse(p.swap));
                if !top.is_empty() {
                    tip.push_str(locale.text(
                        "\n\nProcessos com mais swap:",
                        "\n\nProcesses with the most swap:",
                    ));
                    for p in top.into_iter().take(8) {
                        tip.push_str(&format!(
                            "\n{}  {} (PID {})",
                            fmt_bytes_short(p.swap, locale),
                            identity::of(p).label,
                            p.pid
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    tip
}
