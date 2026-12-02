//! Best-effort resource snapshots. Diagnostics must never prevent a build.

use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineSnapshot {
    pub captured_at: String,
    pub scope: String,
    pub os: String,
    pub architecture: String,
    pub available_logical_cpus: Option<usize>,
    pub resources: Vec<ResourceMetric>,
    pub disks: Vec<DiskSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceMetric {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskSnapshot {
    pub purpose: String,
    pub path: std::path::PathBuf,
    pub available_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
}

macro_rules! resource {
    ($metrics:expr, $($args:tt)*) => {{
        let text = format!($($args)*);
        let (label, value) = text.trim().split_once(": ").unwrap_or((text.trim(), ""));
        $metrics.push(ResourceMetric { label: label.to_string(), value: value.to_string() });
    }};
}

impl MachineSnapshot {
    pub fn collect(project: &Path, build: &Path, docker: bool) -> Self {
        let mut resources = Vec::new();
        platform_snapshot(&mut resources);
        let mut disks = vec![disk("Project disk", project)];
        if project != build {
            disks.push(disk("Build disk", build));
        }
        Self {
            captured_at: chrono::Utc::now().to_rfc3339(),
            scope: if docker {
                "ccgo_caller_host"
            } else {
                "build_process_host"
            }
            .into(),
            os: std::env::consts::OS.into(),
            architecture: std::env::consts::ARCH.into(),
            available_logical_cpus: std::thread::available_parallelism().ok().map(|n| n.get()),
            resources,
            disks,
        }
    }

    pub fn print(&self) {
        eprintln!("\nBuild machine resources (snapshot, {}):", self.scope);
        eprintln!("  OS: {} / {}", self.os, self.architecture);
        eprintln!(
            "  CPU logical processors available to this process: {}",
            self.available_logical_cpus
                .map(|n| n.to_string())
                .unwrap_or_else(|| "unavailable".into())
        );
        for metric in &self.resources {
            eprintln!("  {}: {}", metric.label, metric.value);
        }
        for disk in &self.disks {
            let display = |v: Option<u64>| v.map(bytes).unwrap_or_else(|| "unavailable".into());
            eprintln!(
                "  {} [{}]: {} available / {} total",
                disk.purpose,
                disk.path.display(),
                display(disk.available_bytes),
                display(disk.total_bytes)
            );
        }
        eprintln!();
    }
}

fn disk(purpose: &str, path: &Path) -> DiskSnapshot {
    let existing = path.ancestors().find(|p| p.exists()).unwrap_or(path);
    DiskSnapshot {
        purpose: purpose.into(),
        path: path.into(),
        available_bytes: fs2::available_space(existing).ok(),
        total_bytes: fs2::total_space(existing).ok(),
    }
}

fn bytes(value: u64) -> String {
    format!("{:.2} GiB", value as f64 / (1024.0 * 1024.0 * 1024.0))
}

fn field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .find_map(|(key, value)| (key.trim() == name).then_some(value.trim()))
}

#[cfg(any(target_os = "linux", test))]
fn memory_kib(text: &str, name: &str) -> Option<u64> {
    field(text, name)?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

#[cfg(target_os = "linux")]
fn platform_snapshot(metrics: &mut Vec<ResourceMetric>) {
    linux_snapshot(metrics);
}

#[cfg(any(target_os = "linux", test))]
fn linux_snapshot(metrics: &mut Vec<ResourceMetric>) {
    let cpu = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    resource!(
        metrics,
        "  CPU model: {}",
        field(&cpu, "model name")
            .or_else(|| field(&cpu, "Hardware"))
            .unwrap_or("unavailable")
    );
    let physical: std::collections::HashSet<_> = cpu
        .split("\n\n")
        .filter_map(|entry| Some((field(entry, "physical id")?, field(entry, "core id")?)))
        .collect();
    let logical = cpu
        .lines()
        .filter(|line| line.starts_with("processor\t") || line.starts_with("processor "))
        .count();
    resource!(metrics, "  CPU OS-visible logical processors: {logical}");
    if !physical.is_empty() {
        resource!(
            metrics,
            "  CPU OS-visible physical cores: {}",
            physical.len()
        );
    }
    let frequencies: Vec<f64> = cpu
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == "cpu MHz")
                .then(|| value.trim().parse::<f64>().ok())
                .flatten()
        })
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    if frequencies.is_empty() {
        resource!(metrics, "  CPU frequency: unavailable");
    } else {
        let min = frequencies.iter().copied().fold(f64::INFINITY, f64::min);
        let max = frequencies.iter().copied().fold(0.0, f64::max);
        resource!(
            metrics,
            "  CPU frequency (reported snapshot): {min:.0}-{max:.0} MHz"
        );
    }
    let mem = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    print_memory(metrics, &mem);
    if let Ok(load) = std::fs::read_to_string("/proc/loadavg") {
        let values: Vec<_> = load.split_whitespace().take(3).collect();
        resource!(
            metrics,
            "  Load average (1/5/15 min, host-visible): {}",
            values.join(" / ")
        );
    }
    print_cgroup(metrics);
}

#[cfg(any(target_os = "linux", test))]
fn print_memory(metrics: &mut Vec<ResourceMetric>, mem: &str) {
    let display = |key| {
        memory_kib(mem, key)
            .map(bytes)
            .unwrap_or_else(|| "unavailable".into())
    };
    resource!(
        metrics,
        "  Memory (OS-visible): {} total / {} available",
        display("MemTotal"),
        display("MemAvailable")
    );
    let used = memory_kib(mem, "SwapTotal")
        .zip(memory_kib(mem, "SwapFree"))
        .map(|(total, free)| bytes(total.saturating_sub(free)))
        .unwrap_or_else(|| "unavailable".into());
    resource!(
        metrics,
        "  Swap: {} total / {used} used",
        display("SwapTotal")
    );
}

#[cfg(any(target_os = "linux", test))]
fn print_cgroup(metrics: &mut Vec<ResourceMetric>) {
    let membership = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let root = Path::new("/sys/fs/cgroup");
    let relative = membership.lines().find_map(|line| line.strip_prefix("0::"));
    let v2_files = [
        ("cpu.max", "CPU quota/period (us; max = unlimited)"),
        ("cpuset.cpus.effective", "CPU set"),
        ("memory.max", "Memory limit (bytes; max = unlimited)"),
        ("memory.current", "Memory usage (bytes)"),
        ("memory.swap.max", "Swap limit (bytes; max = unlimited)"),
        ("memory.swap.current", "Swap usage (bytes)"),
        ("cpu.stat", "CPU throttling counters (cumulative)"),
    ];
    let mut printed = false;
    if let Some(relative) = relative {
        printed |= print_cgroup_tree(metrics, root, relative, &v2_files);
    }
    // The mount can expose the process cgroup as its root in a cgroup namespace.
    printed |= print_cgroup_files(metrics, root, &v2_files);
    for line in membership.lines() {
        let parts: Vec<_> = line.splitn(3, ':').collect();
        if parts.len() != 3 || parts[1].is_empty() {
            continue;
        }
        for controller in parts[1].split(',') {
            let mount = root.join(controller);
            let combined = root.join(parts[1]);
            let mount = if mount.exists() { mount } else { combined };
            let v1_files = [
                ("cpu.cfs_quota_us", "CPU quota (us; -1 = unlimited)"),
                ("cpu.cfs_period_us", "CPU period (us)"),
                ("cpu.stat", "CPU throttling counters (cumulative)"),
                ("cpuset.cpus", "CPU set"),
                ("memory.limit_in_bytes", "Memory limit (bytes)"),
                ("memory.usage_in_bytes", "Memory usage (bytes)"),
                ("memory.memsw.limit_in_bytes", "Memory + swap limit (bytes)"),
                ("memory.memsw.usage_in_bytes", "Memory + swap usage (bytes)"),
            ];
            printed |= print_cgroup_tree(metrics, &mount, parts[2], &v1_files);
        }
    }
    if !printed {
        resource!(metrics, "  cgroup resource limits: unavailable");
    }
}

#[cfg(any(target_os = "linux", test))]
fn print_cgroup_tree(
    metrics: &mut Vec<ResourceMetric>,
    root: &Path,
    relative: &str,
    files: &[(&str, &str)],
) -> bool {
    let current = root.join(relative.trim_start_matches('/'));
    let mut printed = false;
    // Parent quotas can constrain a child even when the child reports unlimited.
    for dir in current.ancestors().take_while(|dir| dir.starts_with(root)) {
        printed |= print_cgroup_files(metrics, dir, files);
    }
    printed
}

#[cfg(any(target_os = "linux", test))]
fn print_cgroup_files(
    metrics: &mut Vec<ResourceMetric>,
    dir: &Path,
    files: &[(&str, &str)],
) -> bool {
    let mut printed = false;
    for (file, label) in files {
        if let Ok(value) = std::fs::read_to_string(dir.join(file)) {
            resource!(
                metrics,
                "  cgroup [{}] {label}: {}",
                dir.display(),
                value.split_whitespace().collect::<Vec<_>>().join(" ")
            );
            printed = true;
        }
    }
    printed
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn command(program: &str, args: &[&str]) -> Option<String> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        if child.try_wait().ok().flatten().is_some() {
            let output = child.wait_with_output().ok()?;
            return output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string());
        }
        if start.elapsed() > Duration::from_secs(3) {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "macos")]
fn platform_snapshot(metrics: &mut Vec<ResourceMetric>) {
    let cpu = command("/usr/sbin/sysctl", &["-n", "machdep.cpu.brand_string"]);
    resource!(
        metrics,
        "  CPU model: {}",
        cpu.as_deref().unwrap_or("unavailable")
    );
    let info = command(
        "/usr/sbin/sysctl",
        &[
            "hw.physicalcpu",
            "hw.logicalcpu",
            "hw.memsize",
            "vm.swapusage",
        ],
    )
    .unwrap_or_default();
    resource!(
        metrics,
        "  CPU physical cores / logical processors: {} / {}",
        field(&info, "hw.physicalcpu").unwrap_or("unavailable"),
        field(&info, "hw.logicalcpu").unwrap_or("unavailable")
    );
    let frequency = command("/usr/sbin/sysctl", &["-n", "hw.cpufrequency"]);
    let mhz = frequency
        .as_deref()
        .and_then(|v| v.parse::<u64>().ok())
        .map(|v| format!("{} MHz (nominal)", v / 1_000_000));
    resource!(
        metrics,
        "  CPU frequency: {}",
        mhz.as_deref()
            .unwrap_or("unavailable (not exposed by this hardware)")
    );
    let total = field(&info, "hw.memsize")
        .and_then(|v| v.parse().ok())
        .map(bytes);
    resource!(
        metrics,
        "  Memory total: {}",
        total.as_deref().unwrap_or("unavailable")
    );
    resource!(
        metrics,
        "  Swap: {}",
        field(&info, "vm.swapusage").unwrap_or("unavailable")
    );
    if let Some(vm) = command("/usr/bin/vm_stat", &[]) {
        for key in [
            "Pages free",
            "Pages inactive",
            "Pages speculative",
            "Pages occupied by compressor",
            "Swapins",
            "Swapouts",
        ] {
            resource!(
                metrics,
                "  {key} (vm_stat): {}",
                field(&vm, key).unwrap_or("unavailable")
            );
        }
        resource!(
            metrics,
            "  VM page size: {}",
            vm.lines().next().unwrap_or("unavailable")
        );
    }
}

#[cfg(target_os = "windows")]
fn platform_snapshot(metrics: &mut Vec<ResourceMetric>) {
    let script = "$ErrorActionPreference='Stop'; $cpu=Get-CimInstance Win32_Processor; $os=Get-CimInstance Win32_OperatingSystem; [pscustomobject]@{cpu=(@($cpu.Name) -join ', '); physical_cores=($cpu | Measure-Object NumberOfCores -Sum).Sum; logical_processors=($cpu | Measure-Object NumberOfLogicalProcessors -Sum).Sum; current_mhz=(@($cpu.CurrentClockSpeed) -join ', '); max_mhz=(@($cpu.MaxClockSpeed) -join ', '); memory_total_kib=$os.TotalVisibleMemorySize; memory_free_kib=$os.FreePhysicalMemory; paging_files=@(Get-CimInstance Win32_PageFileUsage | Select-Object Name,AllocatedBaseSize,CurrentUsage)} | ConvertTo-Json -Compress -Depth 4";
    match command(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", script],
    ) {
        Some(info) => resource!(
            metrics,
            "  Windows CPU, memory and pagefile (paging sizes in MiB): {info}"
        ),
        None => resource!(
            metrics,
            "  CPU model/frequency, memory and pagefile: unavailable"
        ),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn platform_snapshot(metrics: &mut Vec<ResourceMetric>) {
    resource!(
        metrics,
        "  CPU model/frequency, memory and swap: unavailable on this OS"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cgroup_snapshot_includes_parent_quotas() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("job/step")).unwrap();
        std::fs::write(root.join("cpu.max"), "200000 100000\n").unwrap();
        std::fs::write(root.join("job/step/cpu.max"), "max 100000\n").unwrap();
        let mut metrics = Vec::new();
        assert!(print_cgroup_tree(
            &mut metrics,
            root,
            "/job/step",
            &[("cpu.max", "CPU quota")]
        ));
        assert!(metrics.iter().any(|m| m.value == "200000 100000"));
        assert!(metrics.iter().any(|m| m.value == "max 100000"));
    }

    #[test]
    fn linux_resource_reading_is_best_effort() {
        let mut metrics = Vec::new();
        linux_snapshot(&mut metrics);
        assert!(metrics.iter().any(|m| m.label == "CPU model"));
        assert!(metrics.iter().any(|m| m.label == "Swap"));
    }

    #[test]
    fn proc_memory_units_and_missing_fields() {
        let mem = "MemTotal: 1048576 kB\nMemAvailable: 524288 kB\nSwapTotal: 0 kB\n";
        assert_eq!(memory_kib(mem, "MemTotal"), Some(1 << 30));
        assert_eq!(memory_kib(mem, "SwapTotal"), Some(0));
        assert_eq!(memory_kib(mem, "SwapFree"), None);
        assert_eq!(memory_kib("MemTotal: invalid kB", "MemTotal"), None);
        assert_eq!(bytes(1 << 30), "1.00 GiB");
    }

    #[test]
    fn snapshots_accept_build_directory_that_does_not_exist() {
        let temp = tempfile::tempdir().unwrap();
        let snapshot =
            MachineSnapshot::collect(temp.path(), &temp.path().join("not-created/build"), false);
        snapshot.print();
        assert_eq!(snapshot.disks.len(), 2);
        let json = serde_json::to_value(&snapshot).unwrap();
        assert!(json["disks"][0]["available_bytes"].is_number());
    }
}
