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
    /// Linux: resident shmem not already apportioned to processes.
    RamFiles,
    /// Linux: physical cost of all zram devices.
    ZramSwap,
    /// Linux: unreclaimable slab, stacks, page tables and per-CPU data.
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
                "Arquivos em RAM e memória compartilhada",
                "RAM files and shared memory",
            ),
            SysRow::ZramSwap => {
                locale.text("Memória comprimida (zram)", "Compressed memory (zram)")
            }
            SysRow::LinuxKernel => locale.text("Kernel do Linux", "Linux kernel"),
            SysRow::SharedAndCache if cfg!(target_os = "linux") => locale.text(
                "Diferença para o total do Linux",
                "Difference from Linux total",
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
                concat!(
                    "Kernel memory that never leaves physical RAM — I/O queues, driver structures, and network buffers.\n\nAlways resident, always invisible in the process list."
                ),
            ),
            SysRow::RamFiles => locale.text(
                "Inclui arquivos em tmpfs, memfd e outros blocos de memória compartilhada residentes. O RamDog desconta a parcela já atribuída aos processos (Pss_Shmem). Expanda para investigar as pastas.",
                "Includes resident tmpfs files, memfd and other shared memory. RamDog subtracts the part already included in process PSS (Pss_Shmem). Expand to inspect folders.",
            ),
            SysRow::ZramSwap => locale.text(
                "RAM física usada pelo zram, medida pelo Linux. Os dados podem vir de processos e de arquivos em tmpfs. O tamanho original do swap não entra de novo na conta.",
                "Physical RAM used by zram, measured by Linux. Data may come from processes or tmpfs files. The original swap size is not added again.",
            ),
            SysRow::LinuxKernel => locale.text(
                "Slab não recuperável, pilhas do kernel, tabelas de páginas e dados por CPU. O cache recuperável fica fora desta parcela.",
                "Unreclaimable slab, kernel stacks, page tables and per-CPU data. This excludes reclaimable cache.",
            ),
            SysRow::SharedAndCache if cfg!(target_os = "linux") => locale.text(
                "Diferença entre o uso global (MemTotal − MemAvailable) e as parcelas acima. Inclui efeitos de cache recuperável, leituras indisponíveis e amostras feitas em momentos diferentes.",
                "Difference between global usage (MemTotal − MemAvailable) and the other components. Includes effects of reclaimable cache, missing readings and sampling at different times.",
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

/// Reconcile with physical usage. Linux uses the same PSS as the default table.
/// On Windows the non-overlapping process basis remains private working sets.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(in crate::app) struct MemBreakdown {
    pub used: u64,
    pub processes: u64,
    #[cfg(target_os = "linux")]
    pub pss_shmem: u64,
    #[cfg(target_os = "linux")]
    pub pending: usize,
    #[cfg(target_os = "linux")]
    pub unread: usize,
    #[cfg(target_os = "linux")]
    pub unsplit_pss: u64,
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
            .fold(self.processes, |acc, (_, b)| acc.saturating_add(*b))
    }

    /// A negative adjustment is possible when Linux counts mapped pages as
    /// available, or a process shrinks between smaps and meminfo reads.
    pub(in crate::app) fn difference(&self) -> i128 {
        self.used as i128 - self.measured() as i128
    }

    pub(in crate::app) fn non_process(&self) -> u64 {
        self.used.saturating_sub(self.processes)
    }

    pub(in crate::app) fn system_bytes(&self, kind: SysRow) -> u64 {
        match kind {
            SysRow::RamFiles => self.ram_files,
            SysRow::ZramSwap => self.zram_swap,
            SysRow::LinuxKernel => self.linux_kernel,
            SysRow::PagedPool => self.paged_pool,
            SysRow::NonPagedPool => self.nonpaged_pool,
            SysRow::SharedAndCache if cfg!(target_os = "linux") => {
                self.difference().unsigned_abs() as u64
            }
            SysRow::SharedAndCache => self.shared_and_cache,
        }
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
    #[cfg(target_os = "linux")]
    let processes = procs
        .iter()
        .filter_map(|p| p.linux_memory)
        .map(|m| m.pss)
        .sum();
    #[cfg(not(target_os = "linux"))]
    let processes = procs.iter().map(|p| p.private_ws).sum();
    let (paged, nonpaged) = if kernel.ok {
        (kernel.paged_pool, kernel.nonpaged_pool)
    } else {
        (0, 0)
    };
    let mut b = MemBreakdown {
        used,
        processes,
        paged_pool: paged,
        nonpaged_pool: nonpaged,
        kernel_ok: kernel.ok,
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    if kernel.ok {
        let l = &kernel.linux;
        b.pending = procs.iter().filter(|p| p.linux_pss_pending).count();
        b.unread = procs
            .iter()
            .filter(|p| p.working_set > 0 && p.linux_memory.is_none())
            .count();
        for m in procs.iter().filter_map(|p| p.linux_memory) {
            if let Some(mapped) = m.shmem {
                b.pss_shmem += mapped;
            } else {
                // Without a per-type split only the lower bound is safe to attribute.
                b.unsplit_pss += m.pss;
            }
        }
        b.ram_files = l
            .shmem
            .saturating_sub(b.pss_shmem)
            .saturating_sub(b.unsplit_pss);
        b.zram_swap = l.zram_used;
        b.linux_kernel = l.kernel_bytes();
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

pub(super) fn calculate_cat_totals(
    procs: &[ProcInfo],
    cats: &HashMap<u32, Category>,
    metric: MemMetric,
) -> HashMap<Category, (u64, usize)> {
    let mut totals: HashMap<Category, (u64, usize)> = HashMap::new();
    for p in procs {
        let cat = cats.get(&p.pid).copied().unwrap_or(Category::Other);
        let e = totals.entry(cat).or_default();
        e.0 += metric_of(metric, p);
        e.1 += 1;
    }
    totals
}

#[cfg(target_os = "linux")]
pub(super) fn calculate_linux_memory_summary(procs: &[ProcInfo], locale: Locale) -> String {
    let measured: Vec<_> = procs.iter().filter_map(|p| p.linux_memory).collect();
    let uss: u64 = measured.iter().map(|m| m.uss).sum();
    let pss: u64 = measured.iter().map(|m| m.pss).sum();
    let unread = procs
        .iter()
        .filter(|p| p.working_set > 0 && p.linux_memory.is_none())
        .count();
    let total = measured.len() + unread;
    let template = locale.text("PIDs com leitura", "PIDs measured");
    let details = locale.text(
        "PSS divide as páginas compartilhadas entre os processos. USS conta as páginas exclusivas. Os totais ignoram PIDs sem leitura. A contagem exclui tarefas sem RAM residente nem medição.",
        "PSS splits shared pages across processes. USS counts exclusive pages. Missing readings are excluded from the totals. The count excludes tasks with neither resident RAM nor readings."
    );
    format!(
        "PSS {} · USS {} · {}/{} {template}\n{details}",
        fmt_gb(pss, locale),
        fmt_gb(uss, locale),
        measured.len(),
        total
    )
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
    let mut by_key: HashMap<String, Largest> = HashMap::new();
    for p in procs {
        let key = if group_apps {
            identity::of(p).key
        } else {
            format!("pid:{}", p.pid)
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
            e.name = if group_apps {
                identity::of(p).label
            } else {
                p.name.clone()
            };
        }
    }
    let mut top: Vec<Largest> = by_key.into_values().collect();
    top.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    top.truncate(n);
    top
}

pub(super) fn sys_row_tip(kind: SysRow, kernel: &KernelMem, locale: Locale) -> String {
    let _ = kernel;
    #[allow(unused_mut)]
    let mut tip = kind.tip_for(locale).to_string();
    #[cfg(target_os = "linux")]
    if kind == SysRow::RamFiles {
        for (dir, bytes) in kernel.linux.tmpfs.iter().filter(|(_, b)| *b > 0) {
            tip.push_str(&format!(
                "\n{dir}  {} {}",
                fmt_bytes_short(*bytes, locale),
                locale.text("alocados", "allocated")
            ));
        }
    }
    tip
}
