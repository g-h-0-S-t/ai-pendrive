//! What this computer has: CPU, RAM, GPUs, disk space and memory bandwidth.

use crate::util::{GIB, MIB};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Vendor {
    Nvidia,
    Amd,
    Apple,
    Intel,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Gpu {
    pub name: String,
    pub vendor: Vendor,
    pub vram_total: u64,
    pub vram_used: u64,
    /// Estimated memory bandwidth in GB/s.
    pub bandwidth_gbs: f64,
    /// Shares system RAM (Apple Silicon): never count the memory twice.
    pub unified: bool,
    /// Whether this GPU is counted for layer offload.
    pub usable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hardware {
    pub os: String,
    pub arch: String,
    pub cpu: String,
    pub physical_cores: usize,
    pub logical_cores: usize,
    pub ram_total: u64,
    pub ram_available: u64,
    pub avx2: Option<bool>,
    pub gpus: Vec<Gpu>,
    pub disk_free: Option<u64>,
    /// Measured (or assumed) main-memory read bandwidth in GB/s.
    pub ram_bandwidth_gbs: f64,
}

impl Hardware {
    pub fn best_gpu(&self) -> Option<&Gpu> {
        self.gpus.iter().filter(|g| g.usable).max_by_key(|g| g.vram_total)
    }

    /// `measure` runs a short (under a second) memory bandwidth test.
    pub fn detect(root: &Path, measure: bool) -> Hardware {
        let logical = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        let physical = sysinfo::System::physical_core_count().unwrap_or(logical);
        let (mut cpu, mut ram_total, mut ram_available) = (String::new(), 0, 0);
        if let Ok(mut sys) = sysinfo::System::new() {
            sys.refresh_memory();
            sys.refresh_cpu_all();
            cpu = sys
                .cpus()
                .first()
                .map(|c| c.brand().trim().to_string())
                .unwrap_or_default();
            ram_total = sys.total_memory();
            ram_available = sys.available_memory();
        }
        let mut gpus = nvidia_gpus();
        gpus.extend(other_gpus(&gpus, ram_total, &cpu));
        #[cfg(target_arch = "x86_64")]
        let avx2 = Some(std::arch::is_x86_feature_detected!("avx2"));
        #[cfg(not(target_arch = "x86_64"))]
        let avx2 = None;
        Hardware {
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            cpu,
            physical_cores: physical,
            logical_cores: logical,
            ram_total,
            ram_available,
            avx2,
            gpus,
            disk_free: disk_free(root),
            ram_bandwidth_gbs: if measure { measure_bandwidth(physical) } else { 30.0 },
        }
    }
}

pub fn disk_free(path: &Path) -> Option<u64> {
    let path = path.canonicalize().ok()?;
    let text = path.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    let path = Path::new(text);
    sysinfo::Disks::new_with_refreshed_list()
        .ok()?
        .iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| d.available_space())
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let mut c = Command::new(cmd);
    c.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // no console window flashes in the GUI
    }
    let out = c.output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Live NVIDIA figures used by the dashboard.
#[derive(Debug, Clone, Default)]
pub struct NvidiaLive {
    pub name: String,
    pub utilization: f64,
    pub used_mib: f64,
    pub total_mib: f64,
    pub temperature: String,
    pub power: String,
}

pub fn nvidia_live() -> Option<NvidiaLive> {
    let out = run(
        "nvidia-smi",
        &[
            "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw",
            "--format=csv,noheader,nounits",
        ],
    )?;
    let f: Vec<&str> = out.lines().next()?.split(',').map(str::trim).collect();
    (f.len() >= 6).then(|| NvidiaLive {
        name: f[0].into(),
        utilization: f[1].parse().unwrap_or(0.0),
        used_mib: f[2].parse().unwrap_or(0.0),
        total_mib: f[3].parse().unwrap_or(0.0),
        temperature: f[4].into(),
        power: f[5].into(),
    })
}

fn nvidia_gpus() -> Vec<Gpu> {
    let Some(out) = run(
        "nvidia-smi",
        &[
            "--query-gpu=name,memory.total,memory.used",
            "--format=csv,noheader,nounits",
        ],
    ) else {
        return vec![];
    };
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            let total = f.get(1)?.parse::<u64>().ok()? * MIB;
            Some(Gpu {
                name: f[0].into(),
                vendor: Vendor::Nvidia,
                vram_total: total,
                vram_used: f.get(2).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0) * MIB,
                bandwidth_gbs: gpu_bandwidth(f[0], total),
                unified: false,
                usable: true,
            })
        })
        .collect()
}

fn other_gpus(found: &[Gpu], ram_total: u64, cpu: &str) -> Vec<Gpu> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        // macOS lets the GPU wire roughly two thirds to three quarters of RAM.
        let share = if ram_total > 36 * GIB { 0.75 } else { 0.66 };
        return vec![Gpu {
            name: format!("{cpu} GPU (unified memory)"),
            vendor: Vendor::Apple,
            vram_total: (ram_total as f64 * share) as u64,
            vram_used: 0,
            bandwidth_gbs: gpu_bandwidth(cpu, ram_total),
            unified: true,
            usable: true,
        }];
    }
    let have_nvidia = !found.is_empty();
    if cfg!(target_os = "linux") {
        linux_gpus(have_nvidia)
    } else if cfg!(windows) {
        windows_gpus(have_nvidia)
    } else {
        vec![]
    }
}

fn classify(name: &str, vendor: Vendor, vram: u64, used: u64) -> Gpu {
    let n = name.to_lowercase();
    // Integrated graphics borrow system RAM and rarely help; flag, don't count.
    let integrated = vram < 3 * GIB
        || (vendor == Vendor::Intel && !n.contains("arc"))
        || n.contains("radeon(tm) graphics")
        || n.ends_with("radeon graphics");
    Gpu {
        name: name.into(),
        vendor,
        vram_total: vram,
        vram_used: used,
        bandwidth_gbs: gpu_bandwidth(name, vram),
        unified: false,
        usable: !integrated && vendor != Vendor::Other,
    }
}

fn linux_gpus(have_nvidia: bool) -> Vec<Gpu> {
    let mut out = vec![];
    let Ok(dir) = std::fs::read_dir("/sys/class/drm") else {
        return out;
    };
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let dev = e.path().join("device");
        let read = |f: &str| std::fs::read_to_string(dev.join(f)).ok().map(|s| s.trim().to_string());
        let num = |f: &str| read(f).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let (vendor, label) = match read("vendor").as_deref() {
            Some("0x1002") => (Vendor::Amd, "AMD GPU"),
            Some("0x8086") => (Vendor::Intel, "Intel GPU"),
            Some("0x10de") if !have_nvidia => (Vendor::Other, "NVIDIA GPU (driver/nvidia-smi missing)"),
            _ => continue,
        };
        let label = read("product_name").unwrap_or_else(|| label.into());
        out.push(classify(
            &label,
            vendor,
            num("mem_info_vram_total"),
            num("mem_info_vram_used"),
        ));
    }
    out
}

fn windows_gpus(have_nvidia: bool) -> Vec<Gpu> {
    // Win32_VideoController.AdapterRAM is capped at 4 GB, so read the driver key.
    let script = r"Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0*' -ErrorAction SilentlyContinue | ForEach-Object { '{0}|{1}' -f $_.DriverDesc, $_.'HardwareInformation.qwMemorySize' }";
    let Some(out) = run("powershell", &["-NoProfile", "-Command", script]) else {
        return vec![];
    };
    out.lines()
        .filter_map(|l| {
            let (name, mem) = l.trim().split_once('|')?;
            let n = name.to_lowercase();
            let vendor = if n.contains("nvidia") {
                if have_nvidia {
                    return None;
                }
                Vendor::Other
            } else if n.contains("amd") || n.contains("radeon") {
                Vendor::Amd
            } else if n.contains("intel") {
                Vendor::Intel
            } else {
                return None;
            };
            Some(classify(name, vendor, mem.parse().unwrap_or(0), 0))
        })
        .collect()
}

/// Published memory bandwidth for common GPUs (GB/s). The first match wins, so
/// more specific names come first. Unknown cards get a guess based on VRAM.
pub fn gpu_bandwidth(name: &str, vram: u64) -> f64 {
    const TABLE: &[(&str, f64)] = &[
        ("5090", 1792.0),
        ("5080", 960.0),
        ("5070 ti", 896.0),
        ("5070", 672.0),
        ("5060 ti", 448.0),
        ("5060", 448.0),
        ("5050", 320.0),
        ("4090", 1008.0),
        ("4080", 716.0),
        ("4070 ti super", 672.0),
        ("4070", 504.0),
        ("4060 ti", 288.0),
        ("4060", 272.0),
        ("4050", 192.0),
        ("3090", 936.0),
        ("3080", 760.0),
        ("3070 ti", 608.0),
        ("3070", 448.0),
        ("3060 ti", 448.0),
        ("3060", 360.0),
        ("3050", 224.0),
        ("2080", 448.0),
        ("2070", 448.0),
        ("2060", 336.0),
        ("1660 super", 336.0),
        ("1660 ti", 288.0),
        ("1660", 192.0),
        ("1650", 128.0),
        ("1080 ti", 484.0),
        ("1080", 320.0),
        ("1070", 256.0),
        ("1060", 192.0),
        ("1050", 112.0),
        ("9070", 640.0),
        ("9060", 320.0),
        ("7900", 960.0),
        ("7800", 624.0),
        ("7700", 432.0),
        ("7600", 288.0),
        ("6900", 512.0),
        ("6800", 512.0),
        ("6700", 384.0),
        ("6600", 224.0),
        ("a770", 560.0),
        ("a750", 512.0),
        ("b580", 456.0),
        ("m1 ultra", 800.0),
        ("m1 max", 400.0),
        ("m1 pro", 200.0),
        ("m1", 68.0),
        ("m2 ultra", 800.0),
        ("m2 max", 400.0),
        ("m2 pro", 200.0),
        ("m2", 100.0),
        ("m3 ultra", 800.0),
        ("m3 max", 300.0),
        ("m3 pro", 150.0),
        ("m3", 100.0),
        ("m4 max", 410.0),
        ("m4 pro", 273.0),
        ("m4", 120.0),
    ];
    let n = name.to_lowercase();
    let bw = TABLE
        .iter()
        .find(|(k, _)| n.contains(k))
        .map(|(_, v)| *v)
        .unwrap_or_else(|| match vram / GIB {
            0..=4 => 100.0,
            5..=8 => 220.0,
            9..=12 => 350.0,
            13..=20 => 500.0,
            _ => 800.0,
        });
    if n.contains("laptop") || n.contains("mobile") {
        bw * 0.7
    } else {
        bw
    }
}

/// Multi-threaded sequential read over a buffer much larger than CPU caches.
fn measure_bandwidth(threads: usize) -> f64 {
    let threads = threads.clamp(1, 16);
    let per = (256 * MIB as usize / 8) / threads;
    let bufs: Vec<Vec<u64>> = (0..threads)
        .map(|t| (0..per).map(|i| (i + t) as u64).collect())
        .collect();
    let mut best = 0.0f64;
    for _ in 0..3 {
        let start = std::time::Instant::now();
        std::thread::scope(|s| {
            for b in &bufs {
                s.spawn(move || {
                    let mut acc = [0u64; 8];
                    for chunk in b.chunks_exact(8) {
                        for (a, v) in acc.iter_mut().zip(chunk) {
                            *a = a.wrapping_add(*v);
                        }
                    }
                    std::hint::black_box(acc);
                });
            }
        });
        let gbs = (per * 8 * threads) as f64 / 1e9 / start.elapsed().as_secs_f64();
        best = best.max(gbs);
    }
    // A debug build measures the compiler, not the memory.
    if cfg!(debug_assertions) {
        30.0
    } else {
        best.clamp(3.0, 500.0)
    }
}

/// Repeated CPU/RAM readings for the dashboard.
pub struct Sampler(Option<sysinfo::System>);

impl Sampler {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Sampler {
        let mut s = Sampler(sysinfo::System::new().ok());
        s.sample();
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        s
    }

    /// (CPU %, RAM used GB, RAM total GB)
    pub fn sample(&mut self) -> (f64, f64, f64) {
        let Some(sys) = &mut self.0 else { return (0.0, 0.0, 0.0) };
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let total = sys.total_memory();
        let used = total.saturating_sub(sys.available_memory());
        (
            sys.global_cpu_usage() as f64,
            used as f64 / GIB as f64,
            total as f64 / GIB as f64,
        )
    }
}
