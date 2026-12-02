//! Thin Linux `HeatPlatform` adapter: reads RAPL energy, cpufreq clocks, and
//! `cpu-teto`/`ventoinha-calma` systemd status, and dispatches `systemctl` jobs.
//! CPU fan RPM comes from `&HwTemp` in `heat.rs` (no duplicate `/sys/class/hwmon` scan).

use std::path::Path;
use std::sync::mpsc::Receiver;

use crate::config::Locale;
use crate::heat::{HeatPlatform, HostStatus, RaplReading};
use crate::kit::AddonAction;

const TETO_UNIT: &str = "cpu-teto.service";
const CALMA_UNIT: &str = "ventoinha-calma.service";

pub(super) struct LinuxHeat {
    status: crate::linux::Job<HostStatus>,
    max_khz: Option<u64>,
    jobs: Vec<Receiver<Result<String, String>>>,
}

impl LinuxHeat {
    pub(super) fn new() -> Self {
        Self {
            status: crate::linux::Job::default(),
            max_khz: read_num("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq"),
            jobs: Vec::new(),
        }
    }
}

impl HeatPlatform for LinuxHeat {
    fn poll_status(&mut self) -> HostStatus {
        if self.status.poll() {
            if let Some(e) = &self.status.error {
                crate::linux::log(&format!("calor: status: {e}"));
            }
        }
        if self.status.due(5) {
            let max_khz = self.max_khz;
            self.status.start(move || read_status(max_khz));
        }
        self.status.value.clone()
    }

    fn refresh_status_now(&mut self) {
        let value = std::mem::take(&mut self.status.value);
        self.status = crate::linux::Job::default();
        self.status.value = value;
    }

    fn read_rapl_energy(&mut self) -> RaplReading {
        match read_num("/sys/class/powercap/intel-rapl:0/energy_uj") {
            Some(e) => RaplReading::EnergyUj(e),
            None => RaplReading::Denied,
        }
    }

    fn poll_actions(&mut self) -> Vec<AddonAction> {
        let mut out = Vec::new();
        self.jobs.retain(|rx| match rx.try_recv() {
            Ok(Ok(m)) => {
                out.push(AddonAction::Toast(m, false));
                false
            }
            Ok(Err(e)) => {
                out.push(AddonAction::Toast(e, true));
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(_) => false,
        });
        out
    }

    fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    fn toggle_quiet_mode(&mut self, on: bool, locale: Locale) {
        let en = locale == Locale::English;
        let verb = if on { "enable" } else { "disable" };
        self.jobs.push(crate::linux::spawn(move || {
            crate::linux::command(
                "sudo",
                &["-n", "systemctl", verb, "--now", TETO_UNIT, CALMA_UNIT],
            )
            .map_err(|e| {
                if en {
                    format!("Quiet mode: {e}")
                } else {
                    format!("Modo silencioso: {e}")
                }
            })?;
            Ok(match (on, en) {
                (true, true) => "Quiet mode on: CPU cap and quiet fan running".into(),
                (true, false) => {
                    "Modo silencioso ligado: teto da CPU e ventoinha calma rodando".into()
                }
                (false, true) => {
                    "Quiet mode off: CPU back to full boost, fans back to the BIOS".into()
                }
                (false, false) => {
                    "Modo silencioso desligado: CPU no boost cheio, ventoinha de volta pra BIOS"
                        .into()
                }
            })
        }));
    }

    fn stop_service(&mut self, unit: String, user: bool, locale: Locale) {
        let en = locale == Locale::English;
        self.jobs.push(crate::linux::spawn(move || {
            let how = stop_unit(&unit, user).map_err(|e| {
                if en {
                    format!("Could not stop {unit}: {e}")
                } else {
                    format!("Não deu pra parar {unit}: {e}")
                }
            })?;
            crate::linux::log(&format!("calor: parou {unit} ({how}, user={user})"));
            Ok(match (how.as_str(), en) {
                ("mask", true) => format!("{unit} stopped and masked"),
                ("mask", false) => format!("{unit} parado e mascarado"),
                (_, true) => format!("{unit} stopped and disabled"),
                (_, false) => format!("{unit} parado e desabilitado"),
            })
        }));
    }

    fn log_auto_kill(&self, line: &str) {
        crate::linux::log(line);
    }
}

fn read_num(path: &str) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read_status(max_khz: Option<u64>) -> Result<HostStatus, String> {
    let mut s = HostStatus {
        quiet_supported: Path::new("/etc/systemd/system").join(TETO_UNIT).exists()
            || Path::new("/etc/systemd/system").join(CALMA_UNIT).exists(),
        max_khz,
        ..Default::default()
    };
    if s.quiet_supported {
        if let Ok(out) = std::process::Command::new("systemctl")
            .args(["is-active", TETO_UNIT, CALMA_UNIT])
            .env("LC_ALL", "C")
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut lines = text.lines().map(|l| l.trim() == "active");
            s.teto = lines.next();
            s.calma = lines.next();
        }
        s.cap_khz = read_num("/run/cpu-teto");
        s.pwm = read_num("/run/ventoinha-calma").map(|v| v as u32);
        s.alvo = std::fs::read_to_string("/etc/cpu-teto.conf")
            .ok()
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.trim().strip_prefix("ALVO="))
                    .and_then(|v| v.trim().trim_matches('"').parse().ok())
            });
    }
    let freqs: Vec<u64> = std::fs::read_dir("/sys/devices/system/cpu")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.strip_prefix("cpu")
                .is_some_and(|d| d.chars().all(|c| c.is_ascii_digit()))
        })
        .filter_map(|e| {
            std::fs::read_to_string(e.path().join("cpufreq/scaling_cur_freq"))
                .ok()?
                .trim()
                .parse()
                .ok()
        })
        .collect();
    if !freqs.is_empty() {
        s.clock_khz = Some(freqs.iter().sum::<u64>() / freqs.len() as u64);
    }
    Ok(s)
}

/// Stop and mask a systemd unit; falls back to disable if the unit file lives in the mask path.
fn stop_unit(unit: &str, user: bool) -> Result<String, String> {
    let run = |verb: &str| {
        if user {
            crate::linux::command("systemctl", &["--user", verb, unit])
        } else {
            crate::linux::command("sudo", &["-n", "systemctl", verb, unit])
        }
    };
    run("stop")?;
    match run("mask") {
        Ok(_) => Ok("mask".into()),
        Err(_) => run("disable").map(|_| "disable".into()),
    }
}
