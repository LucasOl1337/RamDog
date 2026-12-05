//! Cross-project showcase ("Vitrine Cruzada") and optional voluntary support link.
//!
//! Zero tracking in the binary: clicking a link opens the user's browser with `?ref=ramdog`
//! so referral attribution happens server-side on the public destination pages only.
//! Support URL (`RAMDOG_SUPPORT_URL`) stays hidden until explicitly configured with an
//! `https://` URL.

use serde::Serialize;

use crate::config::Locale;

pub const SUPPORT_URL_ENV: &str = "RAMDOG_SUPPORT_URL";
pub const DEFAULT_SUPPORT_URL: &str = "https://ia.symbiose.si/support?ref=ramdog";
pub const REPO_URL: &str = "https://github.com/LucasOl1337/RamDog";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ProjectLink {
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub tagline_pt: &'static str,
    pub tagline_en: &'static str,
}

impl ProjectLink {
    pub fn tagline(self, locale: Locale) -> &'static str {
        locale.text(self.tagline_pt, self.tagline_en)
    }
}

/// Free projects by Lucas OL exposed discreetly in About & Projects and CLI.
pub const PROJECTS: &[ProjectLink] = &[
    ProjectLink {
        id: "foco",
        name: "Foco",
        url: "https://foco.symbiose.si/?ref=ramdog",
        tagline_pt: "Player de música e sprints de foco no terminal com DJ adaptativo",
        tagline_en: "Terminal music player & focus sprints with an adaptive taste DJ",
    },
    ProjectLink {
        id: "sussurro",
        name: "Sussurro",
        url: "https://sussurro.symbiose.si/?ref=ramdog",
        tagline_pt: "Ditado por voz rápido e local no computador",
        tagline_en: "Fast local voice dictation on your desktop",
    },
    ProjectLink {
        id: "ponte",
        name: "Ponte",
        url: "https://ponte.symbiose.si/?ref=ramdog",
        tagline_pt: "Ponte de terminal e fluxos remotos para agentes e comandos",
        tagline_en: "Terminal bridge and remote workflows for commands and agents",
    },
    ProjectLink {
        id: "lucas-ol",
        name: "lucas-ol.com",
        url: "https://lucas-ol.com/?ref=ramdog",
        tagline_pt: "Portfólio, estudos técnicos e mais ferramentas gratuitas",
        tagline_en: "Portfolio, technical write-ups, and more free tools",
    },
    ProjectLink {
        id: "benchmark",
        name: "Benchmark 3D",
        url: "https://benchmark.symbiose.si/?ref=ramdog",
        tagline_pt: "Benchmarks 3D interativos e testes WebGL no navegador",
        tagline_en: "Interactive 3D & WebGL benchmarks in the browser",
    },
    ProjectLink {
        id: "arrow",
        name: "The Last Arrow",
        url: "https://arrow.symbiose.si/?ref=ramdog",
        tagline_pt: "Jogo 3D de arco e flecha direto no navegador",
        tagline_en: "3D archery game directly in your browser",
    },
];

/// Returns the voluntary support URL: defaults to `DEFAULT_SUPPORT_URL` (`ia.symbiose.si/support?ref=ramdog`).
/// Can be overridden via `RAMDOG_SUPPORT_URL` or hidden by setting it to empty / `"off"`.
pub fn support_url() -> Option<String> {
    match std::env::var(SUPPORT_URL_ENV) {
        Ok(raw) => parse_support_url(Some(raw.as_str())),
        Err(_) => Some(DEFAULT_SUPPORT_URL.to_string()),
    }
}

/// Pure validation helper for `RAMDOG_SUPPORT_URL`: accepts only non-empty `https://` URLs
/// with a non-empty host and no whitespace or control characters.
pub fn parse_support_url(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    let rest = trimmed.strip_prefix("https://")?;
    if rest.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || !host.contains('.') || host.starts_with('.') || host.ends_with('.') {
        return None;
    }
    Some(trimmed.to_string())
}

/// Human-readable output for `ramdog about` / `ramdog projects`.
pub fn render_about_text(locale: Locale, support: Option<&str>) -> String {
    let mut out = String::new();
    out.push_str(&format!("RamDog v{}\n", env!("CARGO_PKG_VERSION")));
    out.push_str(locale.text(
        "Gerenciador de processos open-source (MIT) · Zero tracking no binário\n",
        "Open-source process manager (MIT) · Zero tracking in the binary\n",
    ));
    out.push_str(&format!(
        "{}: {REPO_URL}\n\n",
        locale.text("Código-fonte", "Source")
    ));
    out.push_str(locale.text(
        "Mais projetos gratuitos de Lucas OL:\n",
        "More free projects by Lucas OL:\n",
    ));
    for p in PROJECTS {
        out.push_str(&format!(
            "  - {:<16} {} — {}\n",
            p.name,
            p.url,
            p.tagline(locale)
        ));
    }
    if let Some(url) = support {
        out.push_str(&format!(
            "\n{}: {url}\n",
            locale.text("Apoiar (opcional)", "Support (optional)")
        ));
    }
    out
}

/// Structured JSON output for `ramdog about --json` / `ramdog projects --json`.
pub fn about_json(locale: Locale, support: Option<&str>) -> serde_json::Value {
    let projects: Vec<serde_json::Value> = PROJECTS
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "name": p.name,
                "url": p.url,
                "tagline": p.tagline(locale),
            })
        })
        .collect();
    let mut obj = serde_json::Map::new();
    obj.insert("app".into(), serde_json::json!("ramdog"));
    obj.insert(
        "version".into(),
        serde_json::json!(env!("CARGO_PKG_VERSION")),
    );
    obj.insert("repo".into(), serde_json::json!(REPO_URL));
    obj.insert("tracking".into(), serde_json::json!(false));
    obj.insert("projects".into(), serde_json::Value::Array(projects));
    if let Some(url) = support {
        obj.insert("support_url".into(), serde_json::json!(url));
    }
    serde_json::Value::Object(obj)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_vitrine_projects_have_ref_ramdog_and_https() {
        assert!(PROJECTS.len() >= 6);
        let urls: Vec<&str> = PROJECTS.iter().map(|p| p.url).collect();
        for expected_fragment in [
            "foco.symbiose.si/?ref=ramdog",
            "sussurro.symbiose.si/?ref=ramdog",
            "ponte.symbiose.si/?ref=ramdog",
            "lucas-ol.com/?ref=ramdog",
            "benchmark.symbiose.si/?ref=ramdog",
            "arrow.symbiose.si/?ref=ramdog",
        ] {
            assert!(
                urls.iter().any(|u| u.contains(expected_fragment)),
                "missing expected vitrine URL containing {expected_fragment}"
            );
        }
        for p in PROJECTS {
            assert!(p.url.starts_with("https://"), "non-https url: {}", p.url);
            assert!(
                p.url.ends_with("?ref=ramdog"),
                "url missing ?ref=ramdog: {}",
                p.url
            );
            assert!(!p.tagline(Locale::Portuguese).is_empty());
            assert!(!p.tagline(Locale::English).is_empty());
        }
    }

    #[test]
    fn support_url_requires_valid_https_and_is_omitted_when_empty() {
        assert_eq!(parse_support_url(None), None);
        assert_eq!(parse_support_url(Some("")), None);
        assert_eq!(parse_support_url(Some("   ")), None);
        assert_eq!(
            parse_support_url(Some("http://buymeacoffee.com/lucasol")),
            None
        );
        assert_eq!(parse_support_url(Some("javascript:alert(1)")), None);
        assert_eq!(parse_support_url(Some("https://")), None);
        assert_eq!(parse_support_url(Some("https://localhost")), None);
        assert_eq!(
            parse_support_url(Some("https://buymeacoffee.com/lucas ol")),
            None
        );
        assert_eq!(
            parse_support_url(Some("  https://buymeacoffee.com/lucasol  ")),
            Some("https://buymeacoffee.com/lucasol".to_string())
        );
    }

    #[test]
    fn about_text_and_json_omit_support_when_none() {
        let text_without = render_about_text(Locale::English, None);
        assert!(!text_without.contains("Support (optional)"));
        assert!(text_without.contains("?ref=ramdog"));

        let text_with =
            render_about_text(Locale::English, Some("https://buymeacoffee.com/lucasol"));
        assert!(text_with.contains("Support (optional): https://buymeacoffee.com/lucasol"));

        let json_without = about_json(Locale::Portuguese, None);
        assert!(json_without.get("support_url").is_none());
        assert_eq!(json_without["tracking"], serde_json::json!(false));

        let json_with = about_json(Locale::Portuguese, Some("https://buymeacoffee.com/lucasol"));
        assert_eq!(
            json_with["support_url"],
            serde_json::json!("https://buymeacoffee.com/lucasol")
        );
    }
}
