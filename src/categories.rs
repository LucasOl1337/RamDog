//! Classificação de processos em categorias (regras + herança do pai + override do usuário).

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::config::Locale;
use crate::procs::ProcInfo;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
pub enum Category {
    Ai,
    Dev,
    Browser,
    Games,
    Personal,
    System,
    Other,
}

impl Category {
    pub const ALL: [Category; 7] = [
        Category::Ai,
        Category::Dev,
        Category::Browser,
        Category::Games,
        Category::Personal,
        Category::System,
        Category::Other,
    ];

    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        self.label_for(Locale::Portuguese)
    }

    pub fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Category::Ai => locale.text("AI / Agentes", "AI / Agents"),
            Category::Dev => locale.text("Desenvolvimento", "Dev"),
            Category::Browser => locale.text("Navegador", "Browser"),
            Category::Games => locale.text("Jogos", "Games"),
            Category::Personal => locale.text("Pessoal", "Personal"),
            Category::System => locale.text("Sistema", "System"),
            Category::Other => locale.text("Outro", "Other"),
        }
    }

    #[allow(dead_code)]
    pub fn short(self) -> &'static str {
        self.short_for(Locale::Portuguese)
    }

    #[allow(dead_code)]
    pub fn short_for(self, locale: Locale) -> &'static str {
        match self {
            Category::Ai => "AI",
            Category::Dev => "Dev",
            Category::Browser => locale.text("Web", "Web"),
            Category::Games => locale.text("Jogos", "Games"),
            Category::Personal => locale.text("Pessoal", "Personal"),
            Category::System => locale.text("Sistema", "System"),
            Category::Other => locale.text("Outro", "Other"),
        }
    }

    pub fn color(self) -> egui::Color32 {
        match self {
            Category::Ai => egui::Color32::from_rgb(168, 120, 255),
            Category::Dev => egui::Color32::from_rgb(90, 190, 255),
            Category::Browser => egui::Color32::from_rgb(255, 170, 60),
            Category::Games => egui::Color32::from_rgb(90, 220, 130),
            Category::Personal => egui::Color32::from_rgb(255, 120, 170),
            Category::System => egui::Color32::from_rgb(150, 150, 160),
            Category::Other => egui::Color32::from_rgb(200, 200, 120),
        }
    }
}

/// Nomes de executáveis (sem .exe, minúsculo) por categoria — regra específica, alta prioridade.
const AI_NAMES: &[&str] = &[
    "codex",
    "claude",
    "claude code",
    "grok",
    "grok bot",
    "cursor",
    "windsurf",
    "ollama",
    "ollama app",
    "lm studio",
    "lmstudio",
    "maestri",
    "wispr flow",
    "wisprflow",
    "antigravity",
    "chatgpt",
    "copilot",
    "comet",
    "perplexity",
    "gemini",
    "opencode",
    "hermes",
    "orca",
    "jan",
    "gpt4all",
    "msty",
    "cline",
    "kiro",
    "trae",
    "zed",
    "aider",
    "9router",
    "openclaw",
    "zcode",
    "continue",
];
#[cfg(test)]
const AI_CMD_HINTS: &[&str] = &[
    "\\.claude\\",
    "/.claude/",
    "claude-code",
    "@anthropic",
    "anthropic",
    "\\.codex\\",
    "/.codex/",
    "codex",
    "openai",
    "\\.grok\\",
    "grok",
    "mcp-server",
    "mcp_server",
    "modelcontextprotocol",
    "\\mcp\\",
    "ollama",
    "\\.cursor\\",
    "cursor-server",
    "windsurf",
    "gemini-cli",
    "@google/gemini",
    "opencode",
    "hermes",
    "9router",
    "maestri",
    "langchain",
    "llama",
    "\\.pi\\",
    "openclaw",
    "browser-use",
    "playwright-mcp",
    "\\claude",
    "\\codex",
    "\\grok",
    "claude extensions",
    "-mcp",
    "mcp-",
    "\\.hermes\\",
    "hermes-agent",
    "\\orca\\",
    "orca-terminal",
    "cua-driver",
    "computer-use",
    "windows-mcp",
];
const DEV_NAMES: &[&str] = &[
    "code",
    "code - insiders",
    "code-oss",
    "codium",
    "devenv",
    "rider64",
    "idea64",
    "pycharm64",
    "webstorm64",
    "clion64",
    "goland64",
    "datagrip64",
    "studio64",
    "git",
    "git-bash",
    "cargo",
    "rustc",
    "rust-analyzer",
    "dotnet",
    "msbuild",
    "docker",
    "docker desktop",
    "com.docker.backend",
    "com.docker.build",
    "dockerd",
    "containerd",
    "podman",
    "wsl",
    "wslservice",
    "wslhost",
    "vmmem",
    "vmmemwsl",
    "windowsterminal",
    "openconsole",
    "alacritty",
    "wezterm-gui",
    "wezterm",
    "kitty",
    "foot",
    "ghostty",
    "gnome-terminal",
    "gnome-terminal-server",
    "konsole",
    "tilix",
    "xfce4-terminal",
    "mintty",
    "gitkraken",
    "postman",
    "insomnia",
    "tabby",
    "hyper",
    "qemu-system-x86_64",
    "emulator",
    "adb",
    "gradle",
    "kotlin",
    "tsc",
    "esbuild",
    "vite",
    "deno",
    "bun",
    "go",
    "gopls",
    "clangd",
    "cmake",
    "ninja",
    "make",
    "mingw32-make",
    "nvim",
    "vim",
    "emacs",
    "ollama-runner",
    "sqlite3",
    "redis-server",
    "postgres",
    "pg_ctl",
    "mysqld",
    "mongod",
    "nginx",
    "ngrok",
    "cloudflared",
    "vagrant",
    "virtualbox",
    "vboxheadless",
    "vmware-vmx",
    "vmplayer",
    "notepad++",
    "sublime_text",
    "fleet",
    "warp",
    "orbstack",
];
const BROWSER_NAMES: &[&str] = &[
    "chrome",
    "brave",
    "brave browser",
    "msedge",
    "firefox",
    "firefox-bin",
    "opera",
    "opera_gx",
    "vivaldi",
    "arc",
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
    "waterfox",
    "librewolf",
    "tor",
    "iexplore",
    "zen",
];
const GAMES_NAMES: &[&str] = &[
    "steam",
    "steamwebhelper",
    "steamservice",
    "epicgameslauncher",
    "epicwebhelper",
    "riotclientservices",
    "riotclientux",
    "leagueclient",
    "league of legends",
    "valorant",
    "valorant-win64-shipping",
    "battle.net",
    "battle.net helper",
    "agent",
    "gog galaxy",
    "galaxyclient",
    "eadesktop",
    "ealauncher",
    "origin",
    "upc",
    "ubisoft connect",
    "ubisoftconnect",
    "minecraft",
    "minecraftlauncher",
    "roblox",
    "robloxplayerbeta",
    "xboxapp",
    "xboxpcapp",
    "gamingservices",
    "gamebar",
    "gamebarpresencewriter",
    "gamingservicesnet",
    "rockstarservice",
    "launcher",
    "cs2",
    "dota2",
    "fortniteclient-win64-shipping",
    "genshinimpact",
    "starrail",
    "wutheringwaves",
    "playnite",
    "curseforge",
    "overwolf",
    "medal",
    "overwatch",
    "overwatch2",
    "overwatch.exe",
    "cyberpunk2077",
];
const PERSONAL_NAMES: &[&str] = &[
    "spotify",
    "discord",
    "whatsapp",
    "telegram",
    "slack",
    "teams",
    "ms-teams",
    "zoom",
    "vlc",
    "obs64",
    "notion",
    "obsidian",
    "onenote",
    "winword",
    "excel",
    "powerpnt",
    "outlook",
    "olk",
    "thunderbird",
    "1password",
    "bitwarden",
    "todoist",
    "signal",
    "skype",
    "messenger",
    "netflix",
    "amazon music",
    "itunes",
    "applemusic",
    "musicbee",
    "foobar2000",
    "mpc-hc64",
    "potplayermini64",
    "steamvr",
    "kindle",
    "calibre",
    "acrobat",
    "acrord32",
    "sumatrapdf",
    "foxitpdfreader",
    "figma",
    "canva",
    "photoshop",
    "illustrator",
    "premiere",
    "afterfx",
    "lightroom",
    "davinci resolve",
    "resolve",
    "blender",
    "krita",
    "gimp-2.10",
    "paint.net",
    "paintdotnet",
    "audacity",
    "capcut",
    "wisprflow-tray",
    "onedrive",
    "dropbox",
    "googledrivefs",
    "google drive",
    "icloud",
    "megasync",
    "clipchamp",
    "snagit32",
    "sharex",
    "greenshot",
    "flameshot",
    "lightshot",
    "screenpresso",
    "loom",
    "streamlabs obs",
];
/// Hosts genéricos: herdam a categoria do pai (node lançado pelo Codex é IA; pelo VS Code é Dev).
const GENERIC_HOSTS: &[&str] = &[
    "node",
    "nodejs",
    "python",
    "python3",
    "pythonw",
    "py",
    "uv",
    "uvx",
    "npm",
    "npx",
    "pnpm",
    "yarn",
    "bun",
    "deno",
    "conhost",
    "cmd",
    "powershell",
    "pwsh",
    "bash",
    "sh",
    "dash",
    "zsh",
    "fish",
    "login",
    "sudo",
    "su",
    "env",
    "systemd-run",
    "wsl",
    "wslhost",
    // Embrulhos que só passam o comando adiante: como origem, não dizem quem lançou.
    // No Linux o nome vem do `comm`, cortado em 15 caracteres: "dbus-run-sessio".
    "dbus-run-session",
    "dbus-run-sessio",
    "uwsm",
    "uwsm-app",
    "gtk-launch",
    "xdg-terminal-exec",
    "xdg-terminal-ex",
    "bwrap",
    "srt-bwrap",
    "pv-adverb",
    "pressure-vessel-wrap",
    "pressure-vessel",
    "reaper",
    "timeout",
    "nice",
    "ionice",
    "setsid",
    "nohup",
    "xargs",
    "flatpak",
    "flatpak-bwrap",
    "msedgewebview2",
    "java",
    "javaw",
    "ruby",
    "perl",
    "php",
    "electron",
    "webview2",
    "dotnet",
    "cscript",
    "wscript",
    "mshta",
    "rundll32",
    "esbuild",
    "tsserver",
    "typescript",
    "cargo",
    "rustc",
    "link",
    "cl",
    "gcc",
    "g++",
    "clang",
    "clang++",
    "make",
    "cmake",
    "ninja",
    "git",
    "ssh",
    "sshd",
    "ssh-agent",
    "curl",
    "wget",
    "tar",
    "7z",
    "7zg",
    "ffmpeg",
    "ffprobe",
    "chrome",
    "chromium",
    "playwright",
    "chromedriver",
    "msedgedriver",
    "geckodriver",
    "crashpad_handler",
    "watchdog",
];
const SYSTEM_NAMES: &[&str] = &[
    "hyprland",
    "hyprland-wrapp",
    "uwsm",
    "quickshell",
    "hypridle",
    "hyprlock",
    "waybar",
    "system",
    "registry",
    "memory compression",
    "secure system",
    "smss",
    "csrss",
    "wininit",
    "winlogon",
    "services",
    "lsass",
    "svchost",
    "fontdrvhost",
    "dwm",
    "sihost",
    "ctfmon",
    "explorer",
    "runtimebroker",
    "searchhost",
    "searchindexer",
    "searchprotocolhost",
    "searchfilterhost",
    "startmenuexperiencehost",
    "shellexperiencehost",
    "textinputhost",
    "widgets",
    "widgetservice",
    "securityhealthservice",
    "securityhealthsystray",
    "msmpeng",
    "nissrv",
    "mpdefendercoreservice",
    "audiodg",
    "spoolsv",
    "applicationframehost",
    "systemsettings",
    "taskhostw",
    "backgroundtaskhost",
    "wmiprvse",
    "dllhost",
    "lockapp",
    "logonui",
    "userinit",
    "dashost",
    "wudfhost",
    "unsecapp",
    "conhost",
    "msiexec",
    "trustedinstaller",
    "tiworker",
    "mousocoreworker",
    "usocoreworker",
    "wuauclt",
    "sgrmbroker",
    "sppsvc",
    "wlanext",
    "phoneexperiencehost",
    "yourphone",
    "crossdeviceservice",
    "crossdeviceresume",
    "nvcontainer",
    "nvdisplay.container",
    "nvidia share",
    "nvidia web helper",
    "nvidia app",
    "nvidia overlay",
    "nvbroadcast",
    "nvsphelper64",
    "rtkauduservice64",
    "rtkaudioservice",
    "igfxem",
    "igfxcuiservice",
    "amdrsserv",
    "radeonsoftware",
    "atieclxx",
    "atiesrxx",
    "aggregatorhost",
    "systemsettingsbroker",
    "smartscreen",
    "sppextcomobj",
    "wmiapsrv",
    "vssvc",
    "spoolsv",
    "dasHost",
    "gamebarftserver",
    "wscript",
    "sdxhelper",
    "officeclicktorun",
    "msoia",
    "ai",
    "vctip",
    "compattelrunner",
    "musnotifyicon",
    "musnotification",
    "wermgr",
    "werfault",
    "werfaultsecure",
    "consent",
    "credentialuihost",
    "hxtsr",
    "hxoutlook",
    "microsoft.photos",
    "photos",
    "calculator",
    "calculatorapp",
    "notepad",
    "mspaint",
    "snippingtool",
    "screenclippinghost",
    "microsoftedgeupdate",
    "googleupdate",
    "googlecrashhandler",
    "googlecrashhandler64",
    "brave update",
    "braveupdate",
    "updater",
    "adobe crash processor",
    "adobeupdateservice",
    "armsvc",
    "ccxprocess",
    "coresync",
    "creative cloud",
    "adobe desktop service",
    "adobeipcbroker",
    "node_lib",
    "openvpnserv",
    "tailscaled",
    "tailscale-ipn",
    "wireguard",
    "wgtunnel",
    "logioptionsplus_agent",
    "logioptionsplus",
    "lghub",
    "lghub_agent",
    "lghub_updater",
    "icue",
    "razer central",
    "razer synapse",
    "steelseriesgg",
    "steelseriesengine",
    "wacom_tablet",
    "wacomhost",
    "synaptics",
    "etdctrl",
    "hidmonitor",
    "hotkeyservice",
    "quickshare",
    "nearby share",
    "microsoft.sharepoint",
    "wispr flow updater",
    "powertoys",
    "powertoys.powerlauncher",
    "powertoys.awake",
    "powertoys.fancyzones",
    "powertoys.peek.ui",
    "powertoys.crophost",
    "powertoys.keyboardmanagerengine",
    "powertoys.mousewithoutborders",
    "everything",
    "listary",
    "flow.launcher",
    "translucenttb",
    "rainmeter",
    "wallpaper32",
    "wallpaper64",
    "lively",
    "displayfusion",
    "displayfusionhookapp64",
    "monitorswitcher",
    "ramdog",
    "systemd",
    "init",
    "kthreadd",
    "dbus-daemon",
    "dbus-broker",
    "dbus-broker-launch",
    "systemd-journald",
    "systemd-logind",
    "systemd-udevd",
    "systemd-resolved",
    "systemd-timesyncd",
    "systemd-networkd",
    "systemd-oomd",
    "systemd-homed",
    "networkmanager",
    "wpa_supplicant",
    "iwd",
    "polkitd",
    "polkit-agent-helper-1",
    "udisksd",
    "pipewire",
    "pipewire-pulse",
    "wireplumber",
    "pulseaudio",
    "xorg",
    "xwayland",
    "gnome-shell",
    "gsd-xsettings",
    "mutter",
    "kwin_x11",
    "kwin_wayland",
    "plasmashell",
    "gdm",
    "gdm-session-worker",
    "sddm",
    "lightdm",
    "accounts-daemon",
    "colord",
    "fwupd",
    "avahi-daemon",
    "bluetoothd",
    "modemmanager",
    "cupsd",
    "cron",
    "crond",
    "rsyslogd",
    "irqbalance",
    "snapd",
];

#[derive(Clone, Copy)]
struct NameFlags {
    high: Option<Category>,
    dev: bool,
    system: bool,
    generic: bool,
    browser: bool,
}

struct CategoryTables {
    by_name: HashMap<&'static str, NameFlags>,
}

fn tables() -> &'static CategoryTables {
    static TABLES: OnceLock<CategoryTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut by_name: HashMap<&'static str, NameFlags> = HashMap::with_capacity(512);
        let empty = || NameFlags {
            high: None,
            dev: false,
            system: false,
            generic: false,
            browser: false,
        };
        // Insert high-priority categories in reverse priority order: AI > Browser > Games > Personal.
        for &n in PERSONAL_NAMES {
            by_name.entry(n).or_insert_with(empty).high = Some(Category::Personal);
        }
        for &n in GAMES_NAMES {
            by_name.entry(n).or_insert_with(empty).high = Some(Category::Games);
        }
        for &n in BROWSER_NAMES {
            let e = by_name.entry(n).or_insert_with(empty);
            e.high = Some(Category::Browser);
            e.browser = true;
        }
        for &n in AI_NAMES {
            by_name.entry(n).or_insert_with(empty).high = Some(Category::Ai);
        }
        for &n in DEV_NAMES {
            by_name.entry(n).or_insert_with(empty).dev = true;
        }
        for &n in SYSTEM_NAMES {
            by_name.entry(n).or_insert_with(empty).system = true;
        }
        for &n in GENERIC_HOSTS {
            by_name.entry(n).or_insert_with(empty).generic = true;
        }
        CategoryTables { by_name }
    })
}

fn has_ai_cmd_hint(cmd_lower: &str) -> bool {
    let bytes = cmd_lower.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        let tail = &bytes[i..];
        let matched = match b {
            b'\\' => {
                tail.starts_with(b"\\.claude\\")
                    || tail.starts_with(b"\\.codex\\")
                    || tail.starts_with(b"\\.grok\\")
                    || tail.starts_with(b"\\mcp\\")
                    || tail.starts_with(b"\\.cursor\\")
                    || tail.starts_with(b"\\.pi\\")
                    || tail.starts_with(b"\\claude")
                    || tail.starts_with(b"\\codex")
                    || tail.starts_with(b"\\grok")
                    || tail.starts_with(b"\\.hermes\\")
                    || tail.starts_with(b"\\orca\\")
            }
            b'/' => tail.starts_with(b"/.claude/") || tail.starts_with(b"/.codex/"),
            b'@' => tail.starts_with(b"@anthropic") || tail.starts_with(b"@google/gemini"),
            b'-' => tail.starts_with(b"-mcp"),
            b'9' => tail.starts_with(b"9router"),
            b'a' => tail.starts_with(b"anthropic"),
            b'b' => tail.starts_with(b"browser-use"),
            b'c' => {
                tail.starts_with(b"claude-code")
                    || tail.starts_with(b"codex")
                    || tail.starts_with(b"cursor-server")
                    || tail.starts_with(b"claude extensions")
                    || tail.starts_with(b"computer-use")
                    || tail.starts_with(b"cua-driver")
            }
            b'g' => tail.starts_with(b"grok") || tail.starts_with(b"gemini-cli"),
            b'h' => tail.starts_with(b"hermes"),
            b'l' => tail.starts_with(b"langchain") || tail.starts_with(b"llama"),
            b'm' => {
                tail.starts_with(b"mcp-")
                    || tail.starts_with(b"mcp_server")
                    || tail.starts_with(b"modelcontextprotocol")
                    || tail.starts_with(b"maestri")
            }
            b'o' => {
                tail.starts_with(b"openai")
                    || tail.starts_with(b"ollama")
                    || tail.starts_with(b"opencode")
                    || tail.starts_with(b"openclaw")
                    || tail.starts_with(b"orca-terminal")
            }
            b'p' => tail.starts_with(b"playwright-mcp"),
            b'w' => tail.starts_with(b"windsurf") || tail.starts_with(b"windows-mcp"),
            _ => false,
        };
        if matched {
            return true;
        }
    }
    false
}

fn has_game_path_hint(path_lower: &str) -> bool {
    let bytes = path_lower.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        let tail = &bytes[i..];
        let matched = match b {
            b'/' => tail.starts_with(b"/steam/") || tail.starts_with(b"/steamapps/"),
            b'\\' => {
                tail.starts_with(b"\\steam\\")
                    || tail.starts_with(b"\\steamapps\\")
                    || tail.starts_with(b"\\epic games\\")
                    || tail.starts_with(b"\\riot games\\")
                    || tail.starts_with(b"\\gog galaxy\\")
                    || tail.starts_with(b"\\ea games\\")
                    || tail.starts_with(b"\\ubisoft\\")
                    || tail.starts_with(b"\\battle.net\\")
                    || tail.starts_with(b"\\xboxgames\\")
            }
            _ => false,
        };
        if matched {
            return true;
        }
    }
    false
}

fn lowercase_into(src: &str, buf: &mut String) {
    buf.clear();
    if src.is_ascii() {
        buf.push_str(src);
        buf.make_ascii_lowercase();
    } else {
        buf.push_str(&src.to_lowercase());
    }
}

/// Host genérico (shell, runtime, ferramenta) que não diz nada sobre "quem" é o dono do processo.
pub fn is_generic_host(name_lower: &str) -> bool {
    tables()
        .by_name
        .get(base_name(name_lower))
        .is_some_and(|f| f.generic)
}

fn base_name(name_lower: &str) -> &str {
    name_lower.strip_suffix(".exe").unwrap_or(name_lower)
}

/// Categoria por regra própria (sem olhar o pai). None = genérico / indefinido.
fn own_rule(
    p: &ProcInfo,
    flags: Option<NameFlags>,
    cmd_buf: &mut String,
    path_buf: &mut String,
    path_ready: &mut bool,
) -> Option<Category> {
    if let Some(cat) = flags.and_then(|f| f.high) {
        return Some(cat);
    }
    if !p.cmdline.is_empty() {
        lowercase_into(&p.cmdline, cmd_buf);
        if has_ai_cmd_hint(cmd_buf) {
            return Some(Category::Ai);
        }
    }
    if !p.exe_path.is_empty() {
        lowercase_into(&p.exe_path, path_buf);
        *path_ready = true;
        if has_game_path_hint(path_buf) {
            return Some(Category::Games);
        }
    }
    if let Some(f) = flags {
        if !f.generic {
            if f.dev {
                return Some(Category::Dev);
            }
            if f.system {
                return Some(Category::System);
            }
        }
    }
    None
}

fn fallback_rule(
    p: &ProcInfo,
    base: &str,
    flags: Option<NameFlags>,
    path_buf: &mut String,
    path_ready: bool,
) -> Category {
    if let Some(f) = flags {
        if f.dev {
            return Category::Dev;
        }
        if f.system {
            return Category::System;
        }
    }
    let path: &str = if p.exe_path.is_empty() {
        ""
    } else if path_ready {
        path_buf.as_str()
    } else {
        lowercase_into(&p.exe_path, path_buf);
        path_buf.as_str()
    };
    // session 0 no Windows é a sessão de serviços. No Linux o campo começa em 0 quando
    // sysinfo não acha sid — tratar 0 como "sistema" classificava *todo* processo como Sistema.
    if cfg!(windows)
        && (p.session == 0
            || path.starts_with("c:\\windows\\")
            || path.contains("\\windows\\system32\\"))
    {
        return Category::System;
    }
    if is_linux_kernel_thread(base) {
        return Category::System;
    }
    if path.starts_with("/usr/lib/systemd")
        || path.starts_with("/lib/systemd")
        || path.contains("/lib/systemd/")
        || path.starts_with("/usr/libexec/")
    {
        return Category::System;
    }
    if matches!(
        base,
        "node" | "python" | "python3" | "pythonw" | "java" | "javaw"
    ) {
        return Category::Dev;
    }
    Category::Other
}

/// Classifica todos os processos. `overrides`: nome minúsculo (com .exe) → categoria.
pub fn classify(
    procs: &[ProcInfo],
    overrides: &HashMap<String, Category>,
) -> HashMap<u32, Category> {
    let tbl = tables();
    let mut idx: HashMap<u32, usize> = HashMap::with_capacity(procs.len());
    for (i, p) in procs.iter().enumerate() {
        idx.insert(p.pid, i);
    }
    let mut result: HashMap<u32, Category> = HashMap::with_capacity(procs.len());
    let mut cmd_buf = String::with_capacity(256);
    let mut path_buf = String::with_capacity(128);
    // Ordem topológica simples: resolve recursivamente com memo.
    #[allow(clippy::too_many_arguments)]
    fn resolve(
        i: usize,
        procs: &[ProcInfo],
        idx: &HashMap<u32, usize>,
        overrides: &HashMap<String, Category>,
        tbl: &CategoryTables,
        result: &mut HashMap<u32, Category>,
        cmd_buf: &mut String,
        path_buf: &mut String,
        depth: usize,
    ) -> Category {
        let p = &procs[i];
        if let Some(c) = result.get(&p.pid) {
            return *c;
        }
        let base = base_name(&p.name_lower);
        let flags = tbl.by_name.get(base).copied();
        let generic = flags.is_some_and(|f| f.generic || f.browser);
        let mut parent_cat: Option<Category> = None;
        if depth < 64 && p.ppid != 0 && generic {
            if let Some(&pi) = idx.get(&p.ppid) {
                parent_cat = Some(resolve(
                    pi,
                    procs,
                    idx,
                    overrides,
                    tbl,
                    result,
                    cmd_buf,
                    path_buf,
                    depth + 1,
                ));
            }
        }
        let cat = if let Some(c) = overrides.get(&p.name_lower) {
            *c
        } else if generic && (parent_cat == Some(Category::Ai) || p.launcher.agent.is_some()) {
            // agentes de IA dirigindo navegadores/hosts (node, chrome, conhost...) contam como IA —
            // inclusive quando o pai já morreu e só a impressão digital do ambiente sobrou
            Category::Ai
        } else {
            let mut path_ready = false;
            if let Some(c) = own_rule(p, flags, cmd_buf, path_buf, &mut path_ready) {
                c
            } else {
                let inherited =
                    parent_cat.filter(|pc| !matches!(pc, Category::System | Category::Other));
                inherited.unwrap_or_else(|| fallback_rule(p, base, flags, path_buf, path_ready))
            }
        };
        result.insert(p.pid, cat);
        cat
    }
    for i in 0..procs.len() {
        resolve(
            i,
            procs,
            &idx,
            overrides,
            tbl,
            &mut result,
            &mut cmd_buf,
            &mut path_buf,
            0,
        );
    }
    result
}

/// Chave da visão Lista: famílias reconhecidas ou o caminho completo do executável.
///
/// Kernel thread do Linux: nome entre colchetes ou os clássicos do kthreadd.
fn is_linux_kernel_thread(name_lower: &str) -> bool {
    let n = name_lower.trim_start_matches('[').trim_end_matches(']');
    n == "kthreadd"
        || n == "kdevtmpfs"
        || n == "kauditd"
        || n == "kswapd0"
        || n == "kswapd1"
        || n == "kcompactd0"
        || n == "khugepaged"
        || n == "oom_reaper"
        || n == "writeback"
        || n == "kblockd"
        || n == "kintegrityd"
        || n == "kthrotld"
        || n == "kstrp"
        || n == "watchdogd"
        || n.starts_with("kswapd")
        || n.starts_with("kcompactd")
        || n.starts_with("kworker")
        || n.starts_with("ksoftirqd")
        || n.starts_with("migration/")
        || n.starts_with("rcu_")
        || n.starts_with("watchdog/")
        || n.starts_with("cpuhp/")
        || n.starts_with("idle_inject")
        || n.starts_with("irq/")
        || n.starts_with("scsi_")
        || n.starts_with("nvme-")
        || n.starts_with("jbd2/")
        || n.starts_with("ext4-")
        || n.starts_with("ipv6_addrconf")
}

/// Processos que o SO não deixa (ou não deve deixar) matar sem derrubar a sessão.
pub fn is_critical(name_lower: &str, pid: u32) -> bool {
    if pid == 0 || pid == 1 || pid == 2 || pid == 4 {
        return true;
    }
    let base = base_name(name_lower);
    if is_linux_kernel_thread(base) {
        return true;
    }
    matches!(
        base,
        "system"
            | "registry"
            | "memory compression"
            | "secure system"
            | "smss"
            | "csrss"
            | "wininit"
            | "winlogon"
            | "services"
            | "lsass"
            | "fontdrvhost"
            | "dwm"
            | "sihost"
            | "logonui"
            | "lsaiso"
            | "kernel_task"
            | "launchd"
            | "windowserver"
            | "loginwindow"
            | "syspolicyd"
            | "systemd"
            | "init"
            | "kthreadd"
            | "dbus-broker"
            | "dbus-daemon"
            | "hyprland"
            | "hyprland-wrapp"
            | "uwsm"
            | "quickshell"
            | "gnome-shell"
            | "kwin_wayland"
            | "kwin_x11"
            | "xorg"
            | "xwayland"
            | "gdm"
            | "gdm-session-worker"
            | "sddm"
            | "lightdm"
    )
}

#[cfg(test)]
mod protection_tests {
    #[test]
    fn omarchy_session_is_protected() {
        for name in ["hyprland", "hyprland-wrapp", "uwsm", "quickshell"] {
            assert!(super::is_critical(name, 4242));
        }
        assert!(!super::is_critical("ordinary-app", 4242));
    }
}

#[cfg(test)]
mod locale_tests {
    use super::Category;
    use crate::config::Locale;

    #[test]
    fn english_labels_are_available() {
        assert_eq!(Category::Ai.label_for(Locale::English), "AI / Agents");
        assert_eq!(Category::Games.label_for(Locale::English), "Games");
        assert_eq!(Category::Personal.short_for(Locale::English), "Personal");
    }

    #[test]
    fn ai_cmd_hint_matcher_covers_every_declared_hint_and_rejects_noise() {
        for hint in super::AI_CMD_HINTS {
            let sample = format!("prefix --arg {hint} --tail");
            assert!(
                super::has_ai_cmd_hint(&sample),
                "has_ai_cmd_hint missed declared hint: {hint}"
            );
        }
        for noise in [
            "",
            "/usr/bin/rustc --crate-name ramdog src/main.rs",
            "/usr/lib/systemd/systemd-journald",
            "/usr/bin/foot -e tmux attach",
        ] {
            assert!(
                !super::has_ai_cmd_hint(noise),
                "has_ai_cmd_hint falsely matched: {noise}"
            );
        }
    }
}
