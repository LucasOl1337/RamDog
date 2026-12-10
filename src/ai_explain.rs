//! Free AI process explanation via the public RamDog gateway with strict privacy
//! sanitization and a deterministic offline/rate-limit local fallback.
//!
//! Privacy & safety guarantees:
//! - Zero network activity on app startup: only invoked on explicit user action.
//! - Zero API keys in the binary: talks to `POST https://ia.symbiose.si/v1/ramdog/explain`
//!   (optional override via `RAMDOG_AI_URL` for tests or self-hosting).
//! - Sends only sanitized executable names, aggregated RAM (MB), CPU %, and instance count —
//!   never full command lines, arguments, paths, tokens, window titles, or user info.
//! - Critical OS/session processes are always forced to `SafeToClose::Avoid`.

use std::collections::BTreeMap;
use std::io::Read;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::categories;
use crate::config::Locale;
use crate::process_control::ProtectionPolicy;
use crate::procs::{MemStatus, ProcInfo};

pub const DEFAULT_GATEWAY_URL: &str = "https://ia.symbiose.si/v1/ramdog/explain";
pub const GATEWAY_URL_ENV: &str = "RAMDOG_AI_URL";
pub const DEFAULT_MAX_PROCESSES: usize = 12;

const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
const MAX_PROC_NAME_CHARS: usize = 48;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExplainProcessInput {
    pub name: String,
    pub rss_mb: f64,
    pub cpu_pct: f64,
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExplainRequest {
    pub lang: String,
    pub ram_used_pct: f64,
    pub ram_total_gb: f64,
    pub processes: Vec<ExplainProcessInput>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SafeToClose {
    Safe,
    Caution,
    Avoid,
}

impl SafeToClose {
    pub fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Safe => locale.text("Pode fechar", "Safe to close"),
            Self::Caution => locale.text("Cautela", "Caution"),
            Self::Avoid => locale.text("Não fechar", "Avoid closing"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessExplanation {
    pub name: String,
    pub explanation: String,
    #[serde(default = "default_safe_to_close")]
    pub safe_to_close: SafeToClose,
    #[serde(default)]
    pub reason: String,
}

fn default_safe_to_close() -> SafeToClose {
    SafeToClose::Caution
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplainResponse {
    pub summary: String,
    #[serde(default)]
    pub processes: Vec<ProcessExplanation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FallbackReason {
    RateLimited,
    NetworkError(String),
    InvalidResponse(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExplainSource {
    Gateway,
    LocalFallback(FallbackReason),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplainOutcome {
    pub response: ExplainResponse,
    pub source: ExplainSource,
}

impl ExplainOutcome {
    pub fn is_gateway(&self) -> bool {
        matches!(self.source, ExplainSource::Gateway)
    }

    pub fn source_badge(&self, locale: Locale) -> &'static str {
        match &self.source {
            ExplainSource::Gateway => {
                locale.text("IA grátis · ia.symbiose.si", "Free AI · ia.symbiose.si")
            }
            ExplainSource::LocalFallback(FallbackReason::RateLimited) => locale.text(
                "Análise local · cota diária da IA atingida",
                "Local analysis · daily AI quota reached",
            ),
            ExplainSource::LocalFallback(FallbackReason::NetworkError(_)) => locale.text(
                "Análise local · offline / gateway indisponível",
                "Local analysis · offline / gateway unavailable",
            ),
            ExplainSource::LocalFallback(FallbackReason::InvalidResponse(_)) => locale.text(
                "Análise local · resposta inesperada do gateway",
                "Local analysis · unexpected gateway response",
            ),
        }
    }
}

pub fn locale_code(locale: Locale) -> &'static str {
    match locale {
        Locale::Portuguese => "pt",
        Locale::English => "en",
    }
}

pub fn locale_from_lang(lang: &str) -> Locale {
    Locale::from_tag(lang)
}

/// Resolves the gateway URL from `RAMDOG_AI_URL` (when valid `http://` or `https://`),
/// falling back to the official public gateway.
pub fn resolve_gateway_url() -> String {
    let raw = std::env::var(GATEWAY_URL_ENV).ok();
    parse_gateway_url(raw.as_deref())
}

pub fn parse_gateway_url(raw: Option<&str>) -> String {
    if let Some(candidate) = raw.map(str::trim) {
        let valid_scheme = candidate.starts_with("https://") || candidate.starts_with("http://");
        let has_host = candidate
            .split_once("://")
            .map(|(_, rest)| !rest.is_empty() && !rest.starts_with('/'))
            .unwrap_or(false);
        if valid_scheme
            && has_host
            && !candidate
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return candidate.to_string();
        }
    }
    DEFAULT_GATEWAY_URL.to_string()
}

/// Sanitizes a process name so only the executable basename is kept:
/// strips directory paths, CLI flags/arguments, key=value tokens, emails/URLs,
/// and control characters.
pub fn sanitize_process_name(raw_name: &str) -> Option<String> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Drop anything that looks like CLI arguments, secrets, URLs, or paths appended after spaces.
    let mut kept_words: Vec<&str> = Vec::new();
    for (idx, word) in trimmed.split_whitespace().enumerate() {
        let is_arg_like = word.starts_with('-')
            || word.contains('=')
            || word.contains('@')
            || word.contains("://")
            || word.contains('.');
        if idx > 0 && (is_arg_like || word.contains('/') || word.contains('\\')) {
            break;
        }
        kept_words.push(word);
        if kept_words.len() == 3 {
            break;
        }
    }
    let joined = kept_words.join(" ");
    // Extract basename if the executable name itself contained a path.
    let basename = joined.rsplit(['/', '\\']).next().unwrap_or(&joined).trim();

    let cleaned: String = basename
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_PROC_NAME_CHARS)
        .collect();
    let final_name = cleaned.trim().to_string();
    if final_name.is_empty() {
        None
    } else {
        Some(final_name)
    }
}

fn round1(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    (v * 10.0).round() / 10.0
}

fn proc_ram_bytes(p: &ProcInfo) -> u64 {
    #[cfg(target_os = "linux")]
    if let Some((_, pss)) = p.linux_memory {
        if pss > 0 {
            return pss;
        }
    }
    if p.working_set > 0 {
        p.working_set
    } else {
        p.private_ws
    }
}

/// Builds a strictly sanitized `ExplainRequest` from the current process list and memory snapshot.
/// Never reads `cmdline`, `exe_path`, `window_title`, `cwd`, or `launcher`.
pub fn build_request(
    procs: &[ProcInfo],
    mem: &MemStatus,
    locale: Locale,
    max_processes: usize,
) -> ExplainRequest {
    struct Agg {
        display_name: String,
        rss_bytes: u64,
        cpu_pct: f64,
        count: u32,
    }

    let mut grouped: BTreeMap<String, Agg> = BTreeMap::new();
    for p in procs {
        let Some(clean_name) = sanitize_process_name(&p.name) else {
            continue;
        };
        let key = clean_name.to_ascii_lowercase();
        let ram = proc_ram_bytes(p);
        let cpu = if p.cpu_pct.is_finite() && p.cpu_pct > 0.0 {
            f64::from(p.cpu_pct)
        } else {
            0.0
        };
        let entry = grouped.entry(key).or_insert_with(|| Agg {
            display_name: clean_name,
            rss_bytes: 0,
            cpu_pct: 0.0,
            count: 0,
        });
        entry.rss_bytes = entry.rss_bytes.saturating_add(ram);
        entry.cpu_pct += cpu;
        entry.count = entry.count.saturating_add(1);
    }

    let mb_div = 1024.0 * 1024.0;
    let mut items: Vec<ExplainProcessInput> = grouped
        .into_values()
        .map(|a| ExplainProcessInput {
            name: a.display_name,
            rss_mb: round1(a.rss_bytes as f64 / mb_div),
            cpu_pct: round1(a.cpu_pct.clamp(0.0, 100.0)),
            count: a.count,
        })
        .filter(|p| p.rss_mb > 0.0 || p.cpu_pct > 0.0)
        .collect();

    items.sort_by(|a, b| {
        b.rss_mb
            .total_cmp(&a.rss_mb)
            .then_with(|| b.cpu_pct.total_cmp(&a.cpu_pct))
            .then_with(|| a.name.cmp(&b.name))
    });
    items.truncate(max_processes.max(1));

    let gb_div = 1024.0 * 1024.0 * 1024.0;
    let total_gb = if mem.total_phys > 0 {
        round1(mem.total_phys as f64 / gb_div)
    } else {
        0.0
    };
    let used_pct = if mem.total_phys > 0 {
        round1((mem.used_phys() as f64 / mem.total_phys as f64 * 100.0).clamp(0.0, 100.0))
    } else {
        0.0
    };

    ExplainRequest {
        lang: locale_code(locale).to_string(),
        ram_used_pct: used_pct,
        ram_total_gb: total_gb,
        processes: items,
    }
}

/// Returns `true` if the executable name belongs to a critical OS kernel,
/// security subsystem, display server, or desktop session process that must never
/// be recommended as safe to close.
pub fn is_system_critical_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    let base = lower.strip_suffix(".exe").unwrap_or(&lower);

    if categories::is_critical(&lower, 9999) || ProtectionPolicy::is_session_plumbing_name(base) {
        return true;
    }

    if base.starts_with("systemd")
        || base.starts_with("kworker")
        || base.starts_with("ksoftirqd")
        || base.starts_with("migration/")
        || base.starts_with("rcu_")
        || base.starts_with("jbd2/")
    {
        return true;
    }

    matches!(
        base,
        "kernel"
            | "kernel_task"
            | "ntoskrnl"
            | "init"
            | "kthreadd"
            | "launchd"
            | "explorer"
            | "csrss"
            | "lsass"
            | "smss"
            | "wininit"
            | "winlogon"
            | "services"
            | "svchost"
            | "dwm"
            | "sihost"
            | "system"
            | "registry"
            | "memory compression"
            | "secure system"
            | "lsaiso"
            | "fontdrvhost"
            | "windowserver"
            | "loginwindow"
            | "syspolicyd"
            | "coreaudiod"
            | "finder"
            | "dock"
            | "xorg"
            | "xwayland"
            | "wayland"
            | "hyprland"
            | "gnome-shell"
            | "kwin_wayland"
            | "kwin_x11"
            | "plasmashell"
            | "dbus-daemon"
            | "dbus-broker"
            | "pipewire"
            | "wireplumber"
            | "pulseaudio"
            | "gdm"
            | "sddm"
            | "lightdm"
            | "udevd"
            | "networkmanager"
            | "sshd"
            | "login"
    )
}

/// Defense-in-depth guard: never allow any critical OS process to be marked `Safe`,
/// regardless of whether the answer came from the remote gateway or locally.
pub fn enforce_safety_guard(response: &mut ExplainResponse, locale: Locale) {
    for item in &mut response.processes {
        if is_system_critical_name(&item.name) && item.safe_to_close != SafeToClose::Avoid {
            item.safe_to_close = SafeToClose::Avoid;
            let guard_note = locale.text(
                "Protegido pelo RamDog: processo crítico do sistema operacional ou da sessão.",
                "Protected by RamDog: critical operating system or session process.",
            );
            if item.reason.trim().is_empty() {
                item.reason = guard_note.to_string();
            } else if !item.reason.contains("RamDog") {
                item.reason = format!("{} ({guard_note})", item.reason.trim());
            }
        }
    }
}

/// Calls the configured gateway (`RAMDOG_AI_URL` or official `ia.symbiose.si`),
/// automatically falling back to deterministic local analysis on HTTP 429 or any error.
pub fn explain(req: &ExplainRequest) -> ExplainOutcome {
    let url = resolve_gateway_url();
    explain_with_url(req, &url)
}

/// Calls a specific gateway URL (used directly by tests with a local mock server).
pub fn explain_with_url(req: &ExplainRequest, url: &str) -> ExplainOutcome {
    let locale = locale_from_lang(&req.lang);
    let body = match serde_json::to_string(req) {
        Ok(b) => b,
        Err(e) => {
            return ExplainOutcome {
                response: local_fallback(req, &FallbackReason::InvalidResponse(e.to_string())),
                source: ExplainSource::LocalFallback(FallbackReason::InvalidResponse(
                    e.to_string(),
                )),
            };
        }
    };

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build();

    let call = agent
        .post(url)
        .set("Content-Type", "application/json")
        .set("X-App-Version", env!("CARGO_PKG_VERSION"))
        .set("X-App-Lang", &req.lang)
        .send_string(&body);

    match call {
        Ok(resp) => {
            let mut raw = String::new();
            let read_res = resp
                .into_reader()
                .take(MAX_RESPONSE_BYTES)
                .read_to_string(&mut raw);
            match read_res {
                Ok(_) => match serde_json::from_str::<ExplainResponse>(&raw) {
                    Ok(mut parsed) if !parsed.summary.trim().is_empty() => {
                        enforce_safety_guard(&mut parsed, locale);
                        ExplainOutcome {
                            response: parsed,
                            source: ExplainSource::Gateway,
                        }
                    }
                    Ok(_) => {
                        let reason = FallbackReason::InvalidResponse("empty summary".into());
                        let response = local_fallback(req, &reason);
                        ExplainOutcome {
                            response,
                            source: ExplainSource::LocalFallback(reason),
                        }
                    }
                    Err(err) => {
                        let reason = FallbackReason::InvalidResponse(err.to_string());
                        let response = local_fallback(req, &reason);
                        ExplainOutcome {
                            response,
                            source: ExplainSource::LocalFallback(reason),
                        }
                    }
                },
                Err(err) => {
                    let reason = FallbackReason::NetworkError(err.to_string());
                    let response = local_fallback(req, &reason);
                    ExplainOutcome {
                        response,
                        source: ExplainSource::LocalFallback(reason),
                    }
                }
            }
        }
        Err(ureq::Error::Status(429, _)) => {
            let reason = FallbackReason::RateLimited;
            let response = local_fallback(req, &reason);
            ExplainOutcome {
                response,
                source: ExplainSource::LocalFallback(reason),
            }
        }
        Err(ureq::Error::Status(code, _)) => {
            let reason = FallbackReason::NetworkError(format!("HTTP {code}"));
            let response = local_fallback(req, &reason);
            ExplainOutcome {
                response,
                source: ExplainSource::LocalFallback(reason),
            }
        }
        Err(ureq::Error::Transport(err)) => {
            let reason = FallbackReason::NetworkError(err.to_string());
            let response = local_fallback(req, &reason);
            ExplainOutcome {
                response,
                source: ExplainSource::LocalFallback(reason),
            }
        }
    }
}

fn is_browser_name(base: &str) -> bool {
    matches!(
        base,
        "chrome"
            | "chromium"
            | "brave"
            | "firefox"
            | "msedge"
            | "edge"
            | "opera"
            | "vivaldi"
            | "safari"
            | "arc"
            | "zen"
            | "librewolf"
            | "waterfox"
            | "helium"
            | "google chrome"
    )
}

fn is_safe_user_app(base: &str) -> bool {
    matches!(
        base,
        "discord"
            | "slack"
            | "teams"
            | "ms-teams"
            | "spotify"
            | "telegram"
            | "telegram-desktop"
            | "whatsapp"
            | "vlc"
            | "mpv"
            | "steam"
            | "steamwebhelper"
            | "epicgameslauncher"
            | "battle.net"
            | "obs"
            | "obs64"
            | "notion"
            | "obsidian"
            | "figma"
            | "zoom"
            | "thunderbird"
            | "qbittorrent"
            | "gimp"
            | "blender"
            | "kdenlive"
            | "libreoffice"
            | "soffice.bin"
            | "winword"
            | "excel"
            | "powerpnt"
    )
}

fn is_dev_or_work_app(base: &str) -> bool {
    matches!(
        base,
        "code"
            | "cursor"
            | "windsurf"
            | "zed"
            | "idea"
            | "idea64"
            | "pycharm"
            | "webstorm"
            | "clion"
            | "rust-analyzer"
            | "cargo"
            | "rustc"
            | "clangd"
            | "node"
            | "npm"
            | "pnpm"
            | "bun"
            | "deno"
            | "python"
            | "python3"
            | "java"
            | "go"
            | "docker"
            | "dockerd"
            | "containerd"
            | "postgres"
            | "mysqld"
            | "mongod"
            | "redis-server"
            | "ollama"
            | "llama-server"
            | "tmux"
            | "bash"
            | "zsh"
            | "fish"
            | "pwsh"
            | "alacritty"
            | "kitty"
            | "foot"
            | "wezterm"
            | "ghostty"
            | "wt"
            | "claude"
            | "codex"
    )
}

/// Deterministic offline/rate-limit explanation of top memory consumers with safe guidance.
pub fn local_fallback(req: &ExplainRequest, reason: &FallbackReason) -> ExplainResponse {
    let locale = locale_from_lang(&req.lang);
    let mut processes = Vec::with_capacity(req.processes.len());
    let mut safe_count = 0usize;
    let mut avoid_count = 0usize;

    for p in &req.processes {
        let lower = p.name.to_ascii_lowercase();
        let base = lower.strip_suffix(".exe").unwrap_or(&lower);
        let mem_str = format!("{:.0} MB", p.rss_mb);

        let (explanation, safe_to_close, proc_reason) = if is_system_critical_name(&p.name) {
            avoid_count += 1;
            (
                match locale {
                    Locale::Portuguese => format!(
                        "Processo essencial do sistema operacional ou da sessão gráfica ({mem_str}, {} instâncias).",
                        p.count
                    ),
                    Locale::English => format!(
                        "Essential operating system or desktop session process ({mem_str}, {} instances).",
                        p.count
                    ),
                },
                SafeToClose::Avoid,
                locale
                    .text(
                        "Não encerrar: fechar este processo pode derrubar sua sessão ou instabilizar o sistema.",
                        "Do not close: stopping this process can crash your session or destabilize the OS.",
                    )
                    .to_string(),
            )
        } else if base == "ramdog" {
            (
                locale
                    .text(
                        "O próprio monitor de processos RamDog em execução agora.",
                        "The RamDog process monitor you are currently using.",
                    )
                    .to_string(),
                SafeToClose::Caution,
                locale
                    .text(
                        "Fechar encerra esta janela de monitoramento.",
                        "Closing it will exit this monitoring window.",
                    )
                    .to_string(),
            )
        } else if is_browser_name(base) {
            safe_count += 1;
            (
                match locale {
                    Locale::Portuguese => format!(
                        "Navegador web usando {mem_str} em {} processos (abas, extensões e renderizadores).",
                        p.count
                    ),
                    Locale::English => format!(
                        "Web browser using {mem_str} across {} processes (tabs, extensions, and renderers).",
                        p.count
                    ),
                },
                SafeToClose::Safe,
                locale
                    .text(
                        "Geralmente é a forma mais rápida e segura de liberar RAM — salve formulários abertos antes de fechar.",
                        "Usually the quickest and safest way to free RAM — save open forms before closing tabs or the browser.",
                    )
                    .to_string(),
            )
        } else if is_safe_user_app(base) {
            safe_count += 1;
            (
                match locale {
                    Locale::Portuguese => format!(
                        "Aplicativo de usuário consumindo {mem_str} ({} processo(s)).",
                        p.count
                    ),
                    Locale::English => format!(
                        "User desktop application using {mem_str} ({} process(es)).",
                        p.count
                    ),
                },
                SafeToClose::Safe,
                locale
                    .text(
                        "Seguro para fechar se não estiver em uso ativo agora; você pode reabrir quando quiser.",
                        "Safe to close if you are not actively using it; you can reopen it anytime.",
                    )
                    .to_string(),
            )
        } else if is_dev_or_work_app(base) {
            (
                match locale {
                    Locale::Portuguese => format!(
                        "Ferramenta de desenvolvimento, terminal ou serviço local usando {mem_str} ({} processo(s)).",
                        p.count
                    ),
                    Locale::English => format!(
                        "Development tool, terminal, or local service using {mem_str} ({} process(es)).",
                        p.count
                    ),
                },
                SafeToClose::Caution,
                locale
                    .text(
                        "Salve arquivos, commits ou bancos locais antes de encerrar para não perder estado.",
                        "Save files, builds, or local databases before closing to avoid losing work.",
                    )
                    .to_string(),
            )
        } else {
            (
                match locale {
                    Locale::Portuguese => format!(
                        "Processo consumindo {mem_str} ({} processo(s), {:.1}% CPU).",
                        p.count, p.cpu_pct
                    ),
                    Locale::English => format!(
                        "Process consuming {mem_str} ({} process(es), {:.1}% CPU).",
                        p.count, p.cpu_pct
                    ),
                },
                SafeToClose::Caution,
                locale
                    .text(
                        "Verifique se há trabalho não salvo ou serviço dependente antes de encerrar.",
                        "Check for unsaved work or dependent background tasks before closing.",
                    )
                    .to_string(),
            )
        };

        processes.push(ProcessExplanation {
            name: p.name.clone(),
            explanation,
            safe_to_close,
            reason: proc_reason,
        });
    }

    let top_names: Vec<String> = req
        .processes
        .iter()
        .take(3)
        .map(|p| format!("{} ({:.0} MB)", p.name, p.rss_mb))
        .collect();
    let top_joined = if top_names.is_empty() {
        locale
            .text("nenhum processo relevante", "no significant processes")
            .to_string()
    } else {
        top_names.join(", ")
    };

    let prefix = match reason {
        FallbackReason::RateLimited => locale.text(
            "Cota diária da IA grátis atingida — exibindo análise local determinística.",
            "Free AI daily quota reached — showing deterministic local analysis.",
        ),
        FallbackReason::NetworkError(_) => locale.text(
            "Sem conexão com o gateway de IA — exibindo análise local determinística.",
            "AI gateway unreachable/offline — showing deterministic local analysis.",
        ),
        FallbackReason::InvalidResponse(_) => locale.text(
            "Resposta inválida do gateway de IA — exibindo análise local determinística.",
            "Invalid AI gateway response — showing deterministic local analysis.",
        ),
    };

    let summary = match locale {
        Locale::Portuguese => format!(
            "{prefix} RAM em {:.1}% de {:.1} GB. Maiores consumidores: {top_joined}. {safe_count} seguros para fechar e {avoid_count} críticos protegidos.",
            req.ram_used_pct, req.ram_total_gb
        ),
        Locale::English => format!(
            "{prefix} RAM is at {:.1}% of {:.1} GB. Top consumers: {top_joined}. {safe_count} safe to close and {avoid_count} critical system processes protected.",
            req.ram_used_pct, req.ram_total_gb
        ),
    };

    let mut response = ExplainResponse { summary, processes };
    enforce_safety_guard(&mut response, locale);
    response
}

/// Human-readable formatting for CLI `ramdog explain`.
pub fn render_cli_text(outcome: &ExplainOutcome, locale: Locale) -> String {
    let mut out = String::new();
    out.push_str(&format!("[{}]\n", outcome.source_badge(locale)));
    out.push_str(&outcome.response.summary);
    out.push_str("\n\n");
    for p in &outcome.response.processes {
        out.push_str(&format!(
            "- {} [{}]: {}\n",
            p.name,
            p.safe_to_close.label_for(locale),
            p.explanation
        ));
        if !p.reason.trim().is_empty() {
            out.push_str(&format!(
                "    {}: {}\n",
                locale.text("Orientação", "Guidance"),
                p.reason
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    fn sample_proc(name: &str, rss_mb: u64, cpu_pct: f32) -> ProcInfo {
        ProcInfo {
            name: name.to_string(),
            name_lower: name.to_ascii_lowercase(),
            working_set: rss_mb * 1024 * 1024,
            private_ws: rss_mb * 1024 * 1024,
            cpu_pct,
            // Deliberately fill sensitive fields to verify they are NEVER leaked.
            exe_path: "/home/alice/secret-project/bin/tool".to_string(),
            cmdline: "tool --api-key=sk-super-secret-12345 /home/alice/private.txt".to_string(),
            window_title: Some("Bank Account - Alice".to_string()),
            cwd: Some("/home/alice/Documents".to_string()),
            ..ProcInfo::default()
        }
    }

    fn sample_mem(used_gb: u64, total_gb: u64) -> MemStatus {
        let total = total_gb * 1024 * 1024 * 1024;
        let used = used_gb * 1024 * 1024 * 1024;
        MemStatus {
            total_phys: total,
            avail_phys: total.saturating_sub(used),
            ..MemStatus::default()
        }
    }

    #[test]
    fn sanitization_strips_paths_args_and_pii_and_aggregates() {
        let procs = vec![
            sample_proc(
                "/usr/bin/chrome --user-data-dir=/home/alice --token=secret",
                800,
                1.5,
            ),
            sample_proc("chrome", 1600, 2.7),
            sample_proc("C:\\Windows\\System32\\lsass.exe", 45, 0.1),
            sample_proc("python3 script.py --password=xyz", 512, 3.0),
        ];
        let mem = sample_mem(13, 16);
        let req = build_request(&procs, &mem, Locale::English, 12);
        let serialized = serde_json::to_string(&req).unwrap();

        assert_eq!(req.lang, "en");
        assert_eq!(req.ram_total_gb, 16.0);
        assert!((req.ram_used_pct - 81.3).abs() < 0.2);

        // Ensure zero PII/cmdline/path leakage anywhere in serialized payload.
        for forbidden in [
            "alice",
            "secret",
            "sk-super",
            "password",
            "private.txt",
            "Bank Account",
            "Documents",
            "/usr/bin",
            "C:\\Windows",
            "--token",
            "--user-data-dir",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "payload leaked sensitive substring `{forbidden}`: {serialized}"
            );
        }

        // Verify aggregation of the two chrome instances.
        let chrome = req.processes.iter().find(|p| p.name == "chrome").unwrap();
        assert_eq!(chrome.count, 2);
        assert_eq!(chrome.rss_mb, 2400.0);
        assert_eq!(chrome.cpu_pct, 4.2);

        // Verify lsass.exe basename was kept without Windows path.
        assert!(req.processes.iter().any(|p| p.name == "lsass.exe"));
        // Verify python3 kept without script filename or password args.
        assert!(req.processes.iter().any(|p| p.name == "python3"));
        assert!(!serialized.contains("script.py"));
    }

    #[test]
    fn system_critical_processes_are_always_classified_avoid() {
        let critical_names = [
            "systemd",
            "init",
            "kernel",
            "explorer.exe",
            "WindowServer",
            "csrss.exe",
            "lsass.exe",
            "dbus-daemon",
            "launchd",
            "hyprland",
        ];
        for name in critical_names {
            assert!(
                is_system_critical_name(name),
                "expected `{name}` to be classified as critical system process"
            );
        }

        let req = ExplainRequest {
            lang: "en".into(),
            ram_used_pct: 84.2,
            ram_total_gb: 16.0,
            processes: critical_names
                .iter()
                .map(|n| ExplainProcessInput {
                    name: (*n).to_string(),
                    rss_mb: 120.0,
                    cpu_pct: 0.5,
                    count: 1,
                })
                .collect(),
        };
        let fallback = local_fallback(&req, &FallbackReason::RateLimited);
        for item in &fallback.processes {
            assert_eq!(
                item.safe_to_close,
                SafeToClose::Avoid,
                "fallback must never recommend closing `{}`",
                item.name
            );
        }

        // Defense-in-depth: even if remote gateway wrongly says `safe`, guard forces `avoid`.
        let mut remote = ExplainResponse {
            summary: "ok".into(),
            processes: vec![
                ProcessExplanation {
                    name: "lsass.exe".into(),
                    explanation: "auth".into(),
                    safe_to_close: SafeToClose::Safe,
                    reason: "bad model output".into(),
                },
                ProcessExplanation {
                    name: "chrome".into(),
                    explanation: "browser".into(),
                    safe_to_close: SafeToClose::Safe,
                    reason: "tabs".into(),
                },
            ],
        };
        enforce_safety_guard(&mut remote, Locale::English);
        assert_eq!(remote.processes[0].safe_to_close, SafeToClose::Avoid);
        assert_eq!(remote.processes[1].safe_to_close, SafeToClose::Safe);
    }

    #[test]
    fn mock_gateway_http_contract_sends_exact_headers_and_parses_200() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());

            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            assert!(
                request_line.starts_with("POST /v1/ramdog/explain HTTP/1.1"),
                "unexpected request line: {request_line}"
            );

            let mut headers = BTreeMap::new();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    break;
                }
                if let Some((k, v)) = trimmed.split_once(':') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = v.trim().to_string();
                    if key == "content-length" {
                        content_length = val.parse().unwrap_or(0);
                    }
                    headers.insert(key, val);
                }
            }

            assert_eq!(
                headers.get("content-type").map(String::as_str),
                Some("application/json")
            );
            assert_eq!(
                headers.get("x-app-version").map(String::as_str),
                Some(env!("CARGO_PKG_VERSION"))
            );
            assert_eq!(headers.get("x-app-lang").map(String::as_str), Some("en"));

            let mut body_bytes = vec![0u8; content_length];
            reader.read_exact(&mut body_bytes).unwrap();
            let received: ExplainRequest = serde_json::from_slice(&body_bytes).unwrap();
            assert_eq!(received.lang, "en");
            assert_eq!(received.ram_used_pct, 84.2);
            assert_eq!(received.ram_total_gb, 16.0);
            assert_eq!(received.processes.len(), 2);
            assert_eq!(received.processes[0].name, "chrome");

            let resp_body = r#"{
                "summary": "Chrome is using most of your RAM.",
                "processes": [
                    {"name": "chrome", "explanation": "Web browser tabs", "safe_to_close": "safe", "reason": "Reopenable browser tabs"},
                    {"name": "systemd", "explanation": "Init system", "safe_to_close": "avoid", "reason": "Core OS init"}
                ]
            }"#;
            let http = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            stream.write_all(http.as_bytes()).unwrap();
            stream.flush().unwrap();
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let _ = reader
                .get_ref()
                .set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let mut drain = [0u8; 64];
            while reader.read(&mut drain).unwrap_or(0) > 0 {}
        });

        let req = ExplainRequest {
            lang: "en".into(),
            ram_used_pct: 84.2,
            ram_total_gb: 16.0,
            processes: vec![
                ExplainProcessInput {
                    name: "chrome".into(),
                    rss_mb: 2400.0,
                    cpu_pct: 4.2,
                    count: 12,
                },
                ExplainProcessInput {
                    name: "systemd".into(),
                    rss_mb: 64.0,
                    cpu_pct: 0.2,
                    count: 1,
                },
            ],
        };

        let url = format!("http://{addr}/v1/ramdog/explain");
        let outcome = explain_with_url(&req, &url);
        server.join().unwrap();

        assert_eq!(outcome.source, ExplainSource::Gateway);
        assert_eq!(
            outcome.response.summary,
            "Chrome is using most of your RAM."
        );
        assert_eq!(outcome.response.processes.len(), 2);
        assert_eq!(
            outcome.response.processes[0].safe_to_close,
            SafeToClose::Safe
        );
        assert_eq!(
            outcome.response.processes[1].safe_to_close,
            SafeToClose::Avoid
        );
    }

    #[test]
    fn mock_gateway_429_triggers_deterministic_local_fallback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());

            // Drain full HTTP request (headers + Content-Length body) before writing 429;
            // closing with unread POST body bytes triggers Winsock TCP RST (os error 10054).
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    break;
                }
                if let Some((k, v)) = trimmed.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            if content_length > 0 {
                let mut req_body = vec![0u8; content_length];
                let _ = reader.read_exact(&mut req_body);
            }

            let body = r#"{"error":"rate_limited"}"#;
            let http = format!(
                "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(http.as_bytes()).unwrap();
            stream.flush().unwrap();
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let _ = reader
                .get_ref()
                .set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let mut drain = [0u8; 64];
            while reader.read(&mut drain).unwrap_or(0) > 0 {}
        });

        let req = ExplainRequest {
            lang: "pt".into(),
            ram_used_pct: 78.5,
            ram_total_gb: 32.0,
            processes: vec![
                ExplainProcessInput {
                    name: "chrome".into(),
                    rss_mb: 3200.0,
                    cpu_pct: 5.0,
                    count: 15,
                },
                ExplainProcessInput {
                    name: "systemd".into(),
                    rss_mb: 80.0,
                    cpu_pct: 0.1,
                    count: 1,
                },
            ],
        };

        let url = format!("http://{addr}/v1/ramdog/explain");
        let outcome = explain_with_url(&req, &url);
        server.join().unwrap();

        assert_eq!(
            outcome.source,
            ExplainSource::LocalFallback(FallbackReason::RateLimited)
        );
        assert!(outcome.response.summary.contains("78.5%"));
        assert_eq!(
            outcome.response.processes[0].safe_to_close,
            SafeToClose::Safe
        );
        assert_eq!(
            outcome.response.processes[1].safe_to_close,
            SafeToClose::Avoid
        );
    }

    #[test]
    fn offline_endpoint_triggers_local_fallback_without_panicking() {
        // Bind then drop to guarantee an immediately refused port.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let req = ExplainRequest {
            lang: "en".into(),
            ram_used_pct: 65.0,
            ram_total_gb: 16.0,
            processes: vec![
                ExplainProcessInput {
                    name: "firefox".into(),
                    rss_mb: 1500.0,
                    cpu_pct: 2.0,
                    count: 6,
                },
                ExplainProcessInput {
                    name: "WindowServer".into(),
                    rss_mb: 420.0,
                    cpu_pct: 1.5,
                    count: 1,
                },
            ],
        };

        let url = format!("http://{addr}/v1/ramdog/explain");
        let outcome = explain_with_url(&req, &url);
        assert!(matches!(
            outcome.source,
            ExplainSource::LocalFallback(FallbackReason::NetworkError(_))
        ));
        assert_eq!(
            outcome.response.processes[0].safe_to_close,
            SafeToClose::Safe
        );
        assert_eq!(
            outcome.response.processes[1].safe_to_close,
            SafeToClose::Avoid
        );
    }

    #[test]
    fn gateway_url_override_validation() {
        assert_eq!(parse_gateway_url(None), DEFAULT_GATEWAY_URL);
        assert_eq!(parse_gateway_url(Some("")), DEFAULT_GATEWAY_URL);
        assert_eq!(
            parse_gateway_url(Some("ftp://example.com")),
            DEFAULT_GATEWAY_URL
        );
        assert_eq!(
            parse_gateway_url(Some("  http://127.0.0.1:8080/v1/ramdog/explain  ")),
            "http://127.0.0.1:8080/v1/ramdog/explain"
        );
        assert_eq!(
            parse_gateway_url(Some("https://custom.example.com/explain")),
            "https://custom.example.com/explain"
        );
    }
}
