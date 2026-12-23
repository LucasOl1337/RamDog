//! Última amostra da máquina em `$XDG_RUNTIME_DIR/ramdog/metrics.json`, para outros
//! programas (barra, Combo) exibirem CPU, RAM, GPU e disco sem fazer uma coleta própria.
//!
//! O formato segue o de `--bar-stream`, só com os quatro medidores. `ts` (ms desde 1970)
//! e `interval_ms` dizem se a amostra ainda vale: com o RamDog fechado ou pausado o
//! arquivo para de mudar, e quem lê deve descartá-lo.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::hwtemp::HwTemp;
use crate::metrics::SysSample;
use crate::procs::MemStatus;

pub fn path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("ramdog/metrics.json"))
}

fn frame(
    mem: &MemStatus,
    sys: &SysSample,
    hw: &HwTemp,
    interval_ms: u64,
    ts: u64,
) -> serde_json::Value {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let used = mem.total_phys.saturating_sub(mem.avail_phys) as f64;
    let total = mem.total_phys as f64;
    let gpu = sys.gpu_linux.cards.first().or(sys.gpu.as_ref()).map(|g| {
        serde_json::json!({
            "name": g.name, "pct": g.util_pct, "temp_c": g.temp_c,
            "vram_used_gb": g.mem_used as f64 / GIB, "vram_total_gb": g.mem_total as f64 / GIB,
        })
    });
    serde_json::json!({
        "ts": ts,
        "interval_ms": interval_ms,
        "cpu": { "pct": sys.cpu_pct, "temp_c": hw.cpu_temp },
        "ram": {
            "pct": if total > 0.0 { used / total * 100.0 } else { 0.0 },
            "used_gb": used / GIB, "total_gb": total / GIB,
        },
        "gpu": gpu,
        "disk": { "pct": sys.disk_pct, "total_mb_s": sys.disk_bps.map(|b| b / 1024.0 / 1024.0) },
    })
}

/// Troca o arquivo de uma vez, para o leitor nunca ver metade de uma amostra.
fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// Falha aqui não pode atrapalhar a janela: quem lê percebe pelo `ts` parado.
pub fn publish(mem: &MemStatus, sys: &SysSample, hw: &HwTemp, interval_ms: u64) {
    let Some(path) = path() else { return };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let _ = replace(&path, &frame(mem, sys, hw, interval_ms, ts).to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_has_the_four_meters_and_keeps_missing_ones_null() {
        let gib = 1024 * 1024 * 1024;
        let mem = MemStatus {
            total_phys: 64 * gib,
            avail_phys: 16 * gib,
            ..Default::default()
        };
        let sys = SysSample {
            cpu_pct: Some(41.5),
            disk_pct: Some(3.0),
            disk_bps: Some(2.0 * 1024.0 * 1024.0),
            ..Default::default()
        };
        let v = frame(&mem, &sys, &HwTemp::default(), 1500, 7);
        assert_eq!(v["ts"], 7);
        assert_eq!(v["interval_ms"], 1500);
        assert_eq!(v["cpu"]["pct"], 41.5);
        assert!(v["cpu"]["temp_c"].is_null());
        assert_eq!(v["ram"]["pct"], 75.0);
        assert_eq!(v["ram"]["used_gb"], 48.0);
        assert_eq!(v["disk"]["total_mb_s"], 2.0);
        assert!(v["gpu"].is_null());
    }

    #[test]
    fn replace_swaps_the_whole_file_and_leaves_no_temp() {
        let dir = std::env::temp_dir().join(format!("ramdog-shared-{}", std::process::id()));
        let path = dir.join("metrics.json");
        replace(&path, "antigo e bem mais longo").unwrap();
        replace(&path, "novo").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "novo");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
