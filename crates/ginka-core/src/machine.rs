//! What the machine the daemon runs on has to work with.
//!
//! Asked of each registered host before work is handed to one: "the machine
//! with a GPU" has to be something an agent can find out rather than something
//! its reader has to keep telling it (`docs/hosts.md`).

use ginka_protocol::model::{Gpu, MachineInfo};
use std::process::{Command, Stdio};

/// Look at this machine. Runs a few short commands, so the caller caches it.
pub fn probe() -> MachineInfo {
    MachineInfo {
        name: hostname(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cpus: std::thread::available_parallelism().map_or(0, |count| count.get() as u32),
        memory_mb: memory_mb(),
        gpus: gpus(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

fn hostname() -> String {
    output("hostname", &[])
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn memory_mb() -> Option<u64> {
    if cfg!(target_os = "macos") {
        let bytes: u64 = output("sysctl", &["-n", "hw.memsize"])?
            .trim()
            .parse()
            .ok()?;
        return Some(bytes / (1024 * 1024));
    }
    meminfo_mb(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

fn gpus() -> Vec<Gpu> {
    if cfg!(target_os = "macos") {
        return output("system_profiler", &["SPDisplaysDataType", "-json"])
            .map(|text| apple_gpus(&text))
            .unwrap_or_default();
    }
    // Ships with the driver on Linux and Windows alike, so its absence is the
    // ordinary answer on a machine without an NVIDIA card.
    output(
        "nvidia-smi",
        &[
            "--query-gpu=name,memory.total",
            "--format=csv,noheader,nounits",
        ],
    )
    .map(|text| nvidia_gpus(&text))
    .unwrap_or_default()
}

/// A command's stdout, or `None` if it could not be run or failed.
fn output(program: &str, arguments: &[&str]) -> Option<String> {
    let output = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn meminfo_mb(text: &str) -> Option<u64> {
    let total = text
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?;
    let kib: u64 = total.split_whitespace().next()?.parse().ok()?;
    Some(kib / 1024)
}

/// `nvidia-smi`'s `name, memory` rows. A card whose memory it will not state
/// (`[N/A]`, on unified-memory machines) is still a card.
fn nvidia_gpus(text: &str) -> Vec<Gpu> {
    text.lines()
        .filter_map(|line| {
            let (name, memory) = line.rsplit_once(',')?;
            Some(Gpu {
                name: name.trim().to_string(),
                memory_mb: memory.trim().parse().ok(),
            })
        })
        .collect()
}

/// `system_profiler`'s display adapters. Apple silicon shares the machine's
/// memory and so states none of its own.
fn apple_gpus(text: &str) -> Vec<Gpu> {
    let Ok(report) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    report["SPDisplaysDataType"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|adapter| {
            Some(Gpu {
                name: adapter["sppci_model"].as_str()?.to_string(),
                memory_mb: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_nvidia_card_is_listed_even_without_a_memory_reading() {
        let gpus = nvidia_gpus("NVIDIA GeForce RTX 4090, 24564\nNVIDIA GH200, [N/A]\n");
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 4090");
        assert_eq!(gpus[0].memory_mb, Some(24564));
        assert_eq!(gpus[1].memory_mb, None);
    }

    #[test]
    fn apple_silicon_names_its_gpu() {
        let gpus = apple_gpus(
            r#"{"SPDisplaysDataType":[{"_name":"Apple M2 Ultra","sppci_model":"Apple M2 Ultra"}]}"#,
        );
        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].name, "Apple M2 Ultra");
        assert!(apple_gpus("not json").is_empty());
    }

    #[test]
    fn memory_is_read_from_meminfo_in_mebibytes() {
        assert_eq!(
            meminfo_mb("MemTotal:       65536000 kB\nMemFree: 1 kB\n"),
            Some(64000)
        );
        assert_eq!(meminfo_mb(""), None);
    }

    #[test]
    fn a_probe_always_says_which_platform_it_is() {
        let machine = probe();
        assert_eq!(machine.os, std::env::consts::OS);
        assert!(machine.cpus > 0);
    }
}
