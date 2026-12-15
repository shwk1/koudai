use serde::Serialize;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SystemStatus {
    pub load_1m: Option<f32>,
    pub ram_used_mb: Option<u64>,
    pub ram_total_mb: Option<u64>,
    pub gpu: Option<GpuStatus>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GpuStatus {
    pub name: String,
    pub vram_used_mb: u64,
    pub vram_total_mb: u64,
    pub util_pct: u8,
}

pub async fn collect_status() -> SystemStatus {
    let load_1m = tokio::fs::read_to_string("/proc/loadavg")
        .await
        .ok()
        .and_then(|s| parse_loadavg(&s));

    let (ram_used_mb, ram_total_mb) = tokio::fs::read_to_string("/proc/meminfo")
        .await
        .ok()
        .and_then(|s| parse_meminfo(&s))
        .map(|(u, t)| (Some(u), Some(t)))
        .unwrap_or((None, None));

    let gpu = collect_nvidia_gpu().await;

    SystemStatus {
        load_1m,
        ram_used_mb,
        ram_total_mb,
        gpu,
    }
}

/// How long one `nvidia-smi` reading is shared by every client polling `/api/status`.
const GPU_CACHE_TTL: Duration = Duration::from_secs(30);

static GPU_CACHE: tokio::sync::Mutex<Option<(Instant, Option<GpuStatus>)>> =
    tokio::sync::Mutex::const_new(None);

async fn collect_nvidia_gpu() -> Option<GpuStatus> {
    // nvidia-smi wakes a runtime-suspended dGPU (hybrid laptops), so a phone polling the
    // status bar would keep it powered. Report no GPU while it sleeps instead.
    if nvidia_gpu_suspended(Path::new("/sys/bus/pci/devices")) {
        return None;
    }
    // Holding the lock across the call also collapses concurrent misses into one nvidia-smi.
    let mut cache = GPU_CACHE.lock().await;
    if let Some((at, gpu)) = cache.as_ref()
        && at.elapsed() < GPU_CACHE_TTL
    {
        return gpu.clone();
    }
    let gpu = query_nvidia_smi().await;
    *cache = Some((Instant::now(), gpu.clone()));
    gpu
}

/// True when an NVIDIA display controller under `pci_root` reports `runtime_status = suspended`.
/// Missing sysfs (macOS, containers) means "unknown" and returns false.
pub fn nvidia_gpu_suspended(pci_root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(pci_root) else {
        return false;
    };
    entries.flatten().any(|dev| {
        let dir = dev.path();
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
        read("vendor").trim() == "0x10de"
            && read("class").trim().starts_with("0x03")
            && read("power/runtime_status").trim() == "suspended"
    })
}

async fn query_nvidia_smi() -> Option<GpuStatus> {
    let out = tokio::time::timeout(
        Duration::from_secs(2),
        Command::new("nvidia-smi")
            .args([
                "--query-gpu=name,memory.used,memory.total,utilization.gpu",
                "--format=csv,noheader,nounits",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            // A hung nvidia-smi must die with the timeout instead of piling up.
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;

    if !out.status.success() {
        return None;
    }
    parse_nvidia_smi(&String::from_utf8_lossy(&out.stdout))
}

pub fn parse_loadavg(content: &str) -> Option<f32> {
    content.split_whitespace().next()?.parse::<f32>().ok()
}

/// Parses `/proc/meminfo` and returns `(used_mb, total_mb)`.
pub fn parse_meminfo(content: &str) -> Option<(u64, u64)> {
    let mut total_kb: Option<u64> = None;
    let mut avail_kb: Option<u64> = None;

    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok());
        }
        if total_kb.is_some() && avail_kb.is_some() {
            break;
        }
    }

    let total = total_kb?;
    let avail = avail_kb?;
    let used = total.saturating_sub(avail);
    Some((used / 1024, total / 1024))
}

/// Parses the first CSV line of `nvidia-smi --query-gpu=name,memory.used,memory.total,utilization.gpu --format=csv,noheader,nounits`.
pub fn parse_nvidia_smi(content: &str) -> Option<GpuStatus> {
    let line = content.lines().find(|l| !l.trim().is_empty())?;
    let mut parts = line.split(',').map(str::trim);
    let name = parts.next()?.to_string();
    let vram_used_mb = parts.next()?.parse::<u64>().ok()?;
    let vram_total_mb = parts.next()?.parse::<u64>().ok()?;
    let util_pct = parts.next()?.parse::<u8>().ok()?;
    Some(GpuStatus {
        name,
        vram_used_mb,
        vram_total_mb,
        util_pct,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_loadavg() {
        assert_eq!(parse_loadavg("1.42 0.98 0.77 2/812 12345\n"), Some(1.42));
        assert_eq!(parse_loadavg(""), None);
    }

    #[test]
    fn parses_meminfo() {
        let sample = "\
MemTotal:       32768000 kB
MemFree:         2000000 kB
MemAvailable:   16384000 kB
";
        assert_eq!(parse_meminfo(sample), Some((16000, 32000)));
        assert_eq!(parse_meminfo("MemTotal: 1024 kB\n"), None);
    }

    #[test]
    fn parses_nvidia_smi_csv() {
        let sample = "NVIDIA GeForce RTX 4060 Laptop GPU, 2048, 8188, 17\n";
        assert_eq!(
            parse_nvidia_smi(sample),
            Some(GpuStatus {
                name: "NVIDIA GeForce RTX 4060 Laptop GPU".to_string(),
                vram_used_mb: 2048,
                vram_total_mb: 8188,
                util_pct: 17,
            })
        );
        assert_eq!(parse_nvidia_smi("bad,line"), None);
    }

    fn fake_pci(root: &Path, slot: &str, vendor: &str, class: &str, runtime: &str) {
        let dev = root.join(slot);
        std::fs::create_dir_all(dev.join("power")).unwrap();
        std::fs::write(dev.join("vendor"), format!("{vendor}\n")).unwrap();
        std::fs::write(dev.join("class"), format!("{class}\n")).unwrap();
        std::fs::write(dev.join("power/runtime_status"), format!("{runtime}\n")).unwrap();
    }

    #[test]
    fn detects_only_a_suspended_nvidia_display_controller() {
        let root = std::env::temp_dir().join(format!("pocket-deck-pci-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        assert!(
            !nvidia_gpu_suspended(&root),
            "missing sysfs must not block nvidia-smi"
        );

        // Suspended NVIDIA HDMI audio and a suspended AMD iGPU are not the dGPU.
        fake_pci(&root, "0000:01:00.1", "0x10de", "0x040300", "suspended");
        fake_pci(&root, "0000:05:00.0", "0x1002", "0x030000", "suspended");
        fake_pci(&root, "0000:01:00.0", "0x10de", "0x030000", "active");
        assert!(!nvidia_gpu_suspended(&root));

        fake_pci(&root, "0000:01:00.0", "0x10de", "0x030000", "suspended");
        assert!(nvidia_gpu_suspended(&root));

        let _ = std::fs::remove_dir_all(&root);
    }
}
