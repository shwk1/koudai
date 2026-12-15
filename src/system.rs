use serde::Serialize;
use std::process::Stdio;
use std::time::Duration;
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

async fn collect_nvidia_gpu() -> Option<GpuStatus> {
    let out = tokio::time::timeout(
        Duration::from_secs(2),
        Command::new("nvidia-smi")
            .args([
                "--query-gpu=name,memory.used,memory.total,utilization.gpu",
                "--format=csv,noheader,nounits",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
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
}
