#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

mod ai_explain;
mod app;
#[cfg(windows)]
mod boot;
#[cfg(target_os = "linux")]
#[path = "boot_linux.rs"]
mod boot;
#[cfg(not(any(windows, target_os = "linux")))]
#[path = "boot_stub.rs"]
mod boot;
mod categories;
#[cfg(target_os = "linux")]
#[path = "clean_linux.rs"]
mod clean;
#[cfg(not(target_os = "linux"))]
#[path = "clean_stub.rs"]
mod clean;
mod config;
#[cfg(target_os = "linux")]
mod desktop_linux;
#[cfg(windows)]
mod drains;
#[cfg(target_os = "linux")]
#[path = "drains_linux.rs"]
mod drains;
#[cfg(not(any(windows, target_os = "linux")))]
#[path = "drains_stub.rs"]
mod drains;
#[cfg(target_os = "linux")]
mod fans_linux;
mod gerenciador;
#[cfg(target_os = "linux")]
mod gpu_linux;
mod heat;
mod hwtemp;
mod icons;
mod identity;
mod kit;
mod knowledge;
#[cfg(target_os = "linux")]
mod linux;
mod metrics;
mod modes;
mod pressure;
mod process_control;
mod process_graph;
mod procs;
mod sampler;
#[cfg(windows)]
mod screens;
#[cfg(target_os = "linux")]
#[path = "screens_linux.rs"]
mod screens;
#[cfg(not(any(windows, target_os = "linux")))]
#[path = "screens_stub.rs"]
mod screens;
mod signature;
#[cfg(target_os = "linux")]
mod startup_linux;
mod sweep;
#[cfg(windows)]
mod sys;
mod thermal;
mod usage;
mod vitrine;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if handle_cli(&args) {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        if std::env::args().nth(1).as_deref() == Some("--clean-helper") {
            let op = std::env::args().nth(2).unwrap_or_default();
            if let Err(error) = clean::helper(&op) {
                eprintln!("{error}");
                std::process::exit(1);
            }
            return Ok(());
        }
        if std::env::args().nth(1).as_deref() == Some("--fan-helper") {
            let result = std::env::args()
                .nth(2)
                .and_then(|p| p.parse().ok())
                .ok_or_else(|| "PID inválido".to_string())
                .and_then(fans_linux::helper);
            if let Err(error) = result {
                eprintln!("{error}");
                std::process::exit(1);
            }
            return Ok(());
        }
        linux::log("iniciando");
        let old_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            linux::log(&format!(
                "PANIC {info}\n{}",
                std::backtrace::Backtrace::force_capture()
            ));
            old_hook(info);
        }));
    }
    let result = run();
    #[cfg(target_os = "linux")]
    linux::log(&format!("saída: {result:?}"));
    result
}

fn handle_cli(args: &[String]) -> bool {
    let cmd = match args.get(1).map(String::as_str) {
        Some(c) => c,
        None => return false,
    };
    let rest = &args[2..];
    let want_json = rest.iter().any(|a| a == "--json");
    let locale = parse_cli_locale(rest);

    match cmd {
        "about" | "--about" | "projects" | "--projects" => {
            let support = vitrine::support_url();
            if want_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&vitrine::about_json(locale, support.as_deref()))
                        .unwrap_or_else(|_| "{}".into())
                );
            } else {
                print!("{}", vitrine::render_about_text(locale, support.as_deref()));
            }
            true
        }
        "explain" | "--explain" => {
            let mut sampler = procs::Sampler::new();
            let processes = sampler.sample();
            let mem = procs::mem_status();
            let req = ai_explain::build_request(
                &processes,
                &mem,
                locale,
                ai_explain::DEFAULT_MAX_PROCESSES,
            );
            let outcome = ai_explain::explain(&req);
            if want_json {
                let source = match &outcome.source {
                    ai_explain::ExplainSource::Gateway => "gateway",
                    ai_explain::ExplainSource::LocalFallback(
                        ai_explain::FallbackReason::RateLimited,
                    ) => "local_fallback_rate_limited",
                    ai_explain::ExplainSource::LocalFallback(
                        ai_explain::FallbackReason::NetworkError(_),
                    ) => "local_fallback_offline",
                    ai_explain::ExplainSource::LocalFallback(
                        ai_explain::FallbackReason::InvalidResponse(_),
                    ) => "local_fallback_invalid_response",
                };
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "source": source,
                        "request": req,
                        "response": outcome.response,
                    }))
                    .unwrap_or_else(|_| "{}".into())
                );
            } else {
                print!("{}", ai_explain::render_cli_text(&outcome, locale));
            }
            true
        }
        _ => false,
    }
}

fn parse_cli_locale(args: &[String]) -> config::Locale {
    for (idx, arg) in args.iter().enumerate() {
        if let Some(tag) = arg.strip_prefix("--lang=") {
            return config::Locale::from_tag(tag);
        }
        if arg == "--lang" {
            if let Some(tag) = args.get(idx + 1) {
                return config::Locale::from_tag(tag);
            }
        }
    }
    config::Config::load().locale
}

fn run() -> eframe::Result<()> {
    #[cfg(target_os = "linux")]
    if std::env::args().any(|a| a == "--diagnose") {
        let gpu = gpu_linux::collect(&mut gpu_linux::DrmCounters::default());
        let mut sampler = procs::Sampler::new();
        let processes = sampler.sample();
        let windows = screens::scan();
        let startup = startup_linux::scan();
        let hw = hwtemp::HwTempReader::spawn()
            .map(|r| r.read())
            .unwrap_or_default();
        println!(
            "{}",
            serde_json::json!({
                "processes":processes.len(),"memory_details":processes.iter().filter(|p|p.linux_memory.is_some()).count(),
                "gpus":gpu.cards.iter().map(|g|serde_json::json!({"name":g.name,"util_pct":g.util_pct,"memory_used":g.mem_used,"memory_total":g.mem_total,"temperature":g.temp_c,"power_w":g.power_w,"fan_pct":g.fan_pct})).collect::<Vec<_>>(),
                "gpu_processes":gpu.by_pid.len(),"gpu_memory_processes":gpu.memory_by_pid.len(),"gpu_error":gpu.error,
                "windows":windows.as_ref().map(|w|w.windows.len()).ok(),"monitors":windows.as_ref().map(|w|w.monitors.len()).ok(),
                "startup_entries":startup.as_ref().map(|s|s.entries.len()).ok(),"startup_warnings":startup.as_ref().map(|s|s.warnings.clone()).ok(),
                "sensors":hw.sensors.len(),"fan_control_supported":fans_linux::supported(),
            })
        );
        return Ok(());
    }
    if gerenciador::wanted() {
        return gerenciador::run();
    }
    procs::enable_debug_privilege();
    // A janela já nasce no modo em que o app foi fechado. Abrir grande e encolher no
    // primeiro frame faria o HUD "piscar" em tela cheia a cada abertura.
    let cfg = config::Config::load();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("RamDog")
        .with_app_id("ramdog");
    if let Some(icon) = app_icon() {
        viewport = viewport.with_icon(icon);
    }
    viewport = if cfg.mini {
        viewport
            .with_inner_size([app::MINI_W, app::MINI_H])
            .with_min_inner_size([app::MINI_W, app::MINI_H])
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top_if(cfg.mini_on_top)
    } else {
        viewport
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([app::FULL_MIN_W, app::FULL_MIN_H])
    };
    // NVIDIA EGL/Wayland can block eglSwapBuffers waiting for a frame callback on
    // hidden workspaces. Keep winit's event loop responsive to compositor pings;
    // eframe/Wayland frame callbacks and request_repaint_after pace redraws.
    let options = eframe::NativeOptions {
        viewport,
        vsync: !cfg!(target_os = "linux"),
        ..Default::default()
    };
    eframe::run_native(
        "RamDog",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}

trait ViewportBuilderExt {
    fn with_always_on_top_if(self, on: bool) -> Self;
}

impl ViewportBuilderExt for egui::ViewportBuilder {
    fn with_always_on_top_if(self, on: bool) -> Self {
        if on {
            self.with_always_on_top()
        } else {
            self
        }
    }
}

fn app_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(include_bytes!("../assets/ramdog-256.png"))
        .ok()?
        .into_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

#[cfg(test)]
mod hardening_tests {
    use std::path::{Path, PathBuf};

    #[test]
    fn app_icon_decodes_embedded_png_safely() {
        let icon = super::app_icon().expect("embedded ramdog-256.png must decode");
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), (256 * 256 * 4) as usize);
    }

    fn strip_comments_and_strings(text: &str) -> Vec<(usize, String)> {
        let bytes = text.as_bytes();
        let n = bytes.len();
        let mut i = 0;
        let mut lineno = 1usize;
        let mut line = String::new();
        let mut out = Vec::new();
        let mut block_depth = 0usize;

        while i < n {
            let b = bytes[i];
            if block_depth > 0 {
                if b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
                    block_depth += 1;
                    i += 2;
                } else if b == b'*' && i + 1 < n && bytes[i + 1] == b'/' {
                    block_depth -= 1;
                    i += 2;
                } else if b == b'\n' {
                    out.push((lineno, std::mem::take(&mut line)));
                    lineno += 1;
                    i += 1;
                } else {
                    i += 1;
                }
                continue;
            }
            if b == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
                while i < n && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
                block_depth = 1;
                i += 2;
                continue;
            }
            // Raw strings: r#"..."#, br#"..."#, cr#"..."#
            if matches!(b, b'r' | b'b' | b'c') {
                let prev_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
                let mut j = i;
                if matches!(b, b'b' | b'c') && j + 1 < n && bytes[j + 1] == b'r' {
                    j += 1;
                }
                if !prev_ident && bytes[j] == b'r' {
                    let mut k = j + 1;
                    while k < n && bytes[k] == b'#' {
                        k += 1;
                    }
                    let hashes = k - (j + 1);
                    if k < n && bytes[k] == b'"' {
                        line.push_str("\"\"");
                        i = k + 1;
                        while i < n {
                            if bytes[i] == b'"'
                                && i + 1 + hashes <= n
                                && bytes[i + 1..i + 1 + hashes].iter().all(|&c| c == b'#')
                            {
                                i += 1 + hashes;
                                break;
                            }
                            if bytes[i] == b'\n' {
                                out.push((lineno, std::mem::take(&mut line)));
                                lineno += 1;
                            }
                            i += 1;
                        }
                        continue;
                    }
                }
            }
            // Standard string literals
            if b == b'"' {
                line.push_str("\"\"");
                i += 1;
                while i < n {
                    if bytes[i] == b'\\' && i + 1 < n {
                        if bytes[i + 1] == b'\n' {
                            out.push((lineno, std::mem::take(&mut line)));
                            lineno += 1;
                        }
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        i += 1;
                        break;
                    }
                    if bytes[i] == b'\n' {
                        out.push((lineno, std::mem::take(&mut line)));
                        lineno += 1;
                    }
                    i += 1;
                }
                continue;
            }
            // Char literals ('a', '\n', '"', '\'')
            if b == b'\'' {
                if i + 2 < n && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'' {
                    line.push_str("''");
                    i += 3;
                    continue;
                }
                if i + 1 < n && bytes[i + 1] == b'\\' {
                    let mut k = i + 2;
                    while k < n && bytes[k] != b'\'' && bytes[k] != b'\n' {
                        k += 1;
                    }
                    if k < n && bytes[k] == b'\'' {
                        line.push_str("''");
                        i = k + 1;
                        continue;
                    }
                }
            }
            if b == b'\n' {
                out.push((lineno, std::mem::take(&mut line)));
                lineno += 1;
                i += 1;
                continue;
            }
            line.push(b as char);
            i += 1;
        }
        if !line.is_empty() {
            out.push((lineno, line));
        }
        out
    }

    fn is_positive_cfg_test(code: &str) -> bool {
        let mut rest = code;
        while let Some(pos) = rest.find("#[") {
            let after = &rest[pos + 2..];
            let Some(end) = after.find(']') else {
                break;
            };
            let attr = &after[..end];
            if let Some(cfg_pos) = attr.find("cfg") {
                let tail = &attr[cfg_pos + 3..];
                if let Some(open) = tail.find('(') {
                    let inner = &tail[open + 1..];
                    // Strip `not(...)` clauses so `#[cfg(not(test))]` is never treated as test-only.
                    let mut cleaned = String::with_capacity(inner.len());
                    let mut s = inner;
                    while let Some(np) = s.find("not(") {
                        cleaned.push_str(&s[..np]);
                        if let Some(close) = s[np + 4..].find(')') {
                            s = &s[np + 4 + close + 1..];
                        } else {
                            s = "";
                            break;
                        }
                    }
                    cleaned.push_str(s);
                    let has_test_word = cleaned
                        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .any(|tok| tok == "test");
                    if has_test_word {
                        return true;
                    }
                }
            }
            rest = &after[end + 1..];
        }
        false
    }

    fn has_forbidden_call(code: &str) -> Option<&'static str> {
        let compact: String = code.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        for (pat, label) in [
            (".unwrap(", ".unwrap()"),
            (".unwrap_err(", ".unwrap_err()"),
            (".unwrap_unchecked(", ".unwrap_unchecked()"),
            (".expect(", ".expect()"),
        ] {
            if compact.contains(pat) {
                return Some(label);
            }
        }
        None
    }

    fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().and_then(|s| s.to_str()) == Some("rs")
                && path.file_name().and_then(|s| s.to_str()) != Some("tests.rs")
            {
                out.push(path);
            }
        }
    }

    /// Ratchet preventing new `.unwrap()` / `.expect()` / `lock().unwrap()` calls in
    /// production code across ALL platforms (including `#[cfg(windows)]` code not compiled
    /// on Linux by Clippy).
    #[test]
    fn no_production_unwrap_or_expect_ratchet() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        collect_rs_files(&manifest_dir.join("src"), &mut files);
        let build_rs = manifest_dir.join("build.rs");
        if build_rs.is_file() {
            files.push(build_rs);
        }
        files.sort();

        let mut violations = Vec::new();
        for path in files {
            let text = std::fs::read_to_string(&path).expect("read source file");
            let mut pending_cfg_test = false;
            let mut cfg_test_depth: Option<i32> = None;
            let mut brace_depth = 0i32;

            for (lineno, code) in strip_comments_and_strings(&text) {
                let trimmed = code.trim();
                if is_positive_cfg_test(&code) {
                    pending_cfg_test = true;
                    if let Some(after_attr) = trimmed.rsplit(']').next().map(str::trim) {
                        if !after_attr.is_empty() {
                            if after_attr.contains('{') {
                                cfg_test_depth = Some(brace_depth);
                                pending_cfg_test = false;
                            } else if after_attr.contains(';') || after_attr.ends_with(',') {
                                pending_cfg_test = false;
                            }
                        }
                    }
                    brace_depth += code.matches('{').count() as i32 - code.matches('}').count() as i32;
                    if cfg_test_depth.is_some_and(|d| brace_depth <= d) {
                        cfg_test_depth = None;
                    }
                    continue;
                }

                let mut single_line_test_item = false;
                if cfg_test_depth.is_none() && pending_cfg_test {
                    if trimmed.is_empty() || trimmed.starts_with("#[") {
                        // wait for the annotated item
                    } else if trimmed.contains('{') {
                        cfg_test_depth = Some(brace_depth);
                        pending_cfg_test = false;
                    } else if trimmed.contains(';') || trimmed.ends_with(',') {
                        single_line_test_item = true;
                        pending_cfg_test = false;
                    }
                }

                let in_test = cfg_test_depth.is_some() || single_line_test_item;
                if !in_test {
                    if let Some(kind) = has_forbidden_call(&code) {
                        let rel = path.strip_prefix(&manifest_dir).unwrap_or(&path);
                        violations.push(format!("{}:{lineno} uses {kind}: {trimmed}", rel.display()));
                    }
                }

                brace_depth += code.matches('{').count() as i32 - code.matches('}').count() as i32;
                if cfg_test_depth.is_some_and(|d| brace_depth <= d) {
                    cfg_test_depth = None;
                }
            }
        }

        assert!(
            violations.is_empty(),
            "Found forbidden production unwrap/expect calls:\n{}",
            violations.join("\n")
        );
    }
}
