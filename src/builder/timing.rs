//! Wall-clock measurements shared by parallel native build workers.

use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct BuildTimings(
    Arc<Mutex<Vec<(String, Duration)>>>,
    Arc<Mutex<ReportContext>>,
);

#[derive(Debug)]
struct ReportContext {
    start: Instant,
    machine: Option<super::machine::MachineSnapshot>,
    requested_jobs: Option<usize>,
    effective_jobs: Option<usize>,
}

impl Default for ReportContext {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            machine: None,
            requested_jobs: None,
            effective_jobs: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageMeasurement {
    pub label: String,
    pub duration_secs: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerformanceReport {
    pub schema_version: u32,
    pub captured_at: String,
    pub finalized: bool,
    pub success: Option<bool>,
    /// Overlapping stages must not be added to obtain this elapsed wall time.
    pub elapsed_wall_secs: f64,
    pub requested_jobs: Option<usize>,
    pub effective_jobs: Option<usize>,
    pub machine: Option<super::machine::MachineSnapshot>,
    pub stages: Vec<StageMeasurement>,
    pub slowest_stages: Vec<StageMeasurement>,
}

impl BuildTimings {
    pub fn set_machine(
        &self,
        machine: super::machine::MachineSnapshot,
        requested_jobs: Option<usize>,
    ) {
        if let Ok(mut context) = self.1.lock() {
            context.machine = Some(machine);
            context.requested_jobs = requested_jobs;
        }
    }

    pub fn set_effective_jobs(&self, jobs: usize) {
        if let Ok(mut context) = self.1.lock() {
            context.effective_jobs = Some(jobs);
        }
    }

    pub fn report(&self, finalized: bool, success: Option<bool>) -> PerformanceReport {
        let context = self.1.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let stages: Vec<_> = entries
            .iter()
            .map(|(label, elapsed)| StageMeasurement {
                label: label.clone(),
                duration_secs: elapsed.as_secs_f64(),
            })
            .collect();
        let mut slowest: Vec<_> = stages
            .iter()
            .filter(|entry| {
                !entry.label.ends_with(" native") && !entry.label.contains("total (wall time)")
            })
            .cloned()
            .collect();
        slowest.sort_by(|a, b| b.duration_secs.total_cmp(&a.duration_secs));
        slowest.truncate(5);
        PerformanceReport {
            schema_version: 1,
            captured_at: chrono::Utc::now().to_rfc3339(),
            finalized,
            success,
            elapsed_wall_secs: context.start.elapsed().as_secs_f64(),
            requested_jobs: context.requested_jobs,
            effective_jobs: context.effective_jobs,
            machine: context.machine.clone(),
            stages,
            slowest_stages: slowest,
        }
    }

    pub fn stage(&self, label: impl Into<String>) -> StageTimer {
        StageTimer {
            timings: self.clone(),
            label: label.into(),
            start: Instant::now(),
        }
    }

    pub fn print_summary(&self) {
        let report = self.report(false, None);
        if report.stages.is_empty() {
            return;
        }
        eprintln!("\nBuild timings (wall time; overlapping stages are not additive):");
        for entry in &report.stages {
            eprintln!(
                "  {}: {}",
                entry.label,
                format_duration(Duration::from_secs_f64(entry.duration_secs))
            );
        }
        eprintln!("Slowest stages (Top 5):");
        for (index, entry) in report.slowest_stages.iter().enumerate() {
            eprintln!(
                "  {}. {}: {}",
                index + 1,
                entry.label,
                format_duration(Duration::from_secs_f64(entry.duration_secs))
            );
        }
    }
}

pub struct StageTimer {
    timings: BuildTimings,
    label: String,
    start: Instant,
}

impl Drop for StageTimer {
    fn drop(&mut self) {
        let elapsed = self.start.elapsed();
        eprintln!(
            "[timing] {} elapsed: {}",
            self.label,
            format_duration(elapsed)
        );
        if let Ok(mut entries) = self.timings.0.lock() {
            entries.push((self.label.clone(), elapsed));
        }
    }
}

pub struct CommandTimer {
    pub timings: BuildTimings,
    pub report_path: Option<std::path::PathBuf>,
    pub success: Option<bool>,
}

impl CommandTimer {
    pub fn start() -> Self {
        Self {
            timings: BuildTimings::default(),
            report_path: None,
            success: Some(false),
        }
    }
}

impl Drop for CommandTimer {
    fn drop(&mut self) {
        self.timings.print_summary();
        let report = self.timings.report(true, self.success);
        eprintln!(
            "[timing] ccgo build total (wall time): {}",
            format_duration(Duration::from_secs_f64(report.elapsed_wall_secs))
        );
        if let Some(path) = &self.report_path {
            let saved = (|| -> anyhow::Result<()> {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(path, serde_json::to_vec_pretty(&report)?)?;
                Ok(())
            })();
            match saved {
                Ok(()) => eprintln!("Build performance metadata: {}", path.display()),
                Err(error) => eprintln!("Could not save build performance metadata: {error}"),
            }
        }
    }
}

fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs_f64();
    format!("{}m {:.2}s", duration.as_secs() / 60, seconds % 60.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_rank_leaf_stages_and_distinguish_finalization() {
        let timings = BuildTimings::default();
        *timings.0.lock().unwrap() = vec![
            (
                "Android native total (wall time)".into(),
                Duration::from_secs(100),
            ),
            (
                "Android static/arm64-v8a native".into(),
                Duration::from_secs(90),
            ),
            ("configure".into(), Duration::from_secs(5)),
            ("build".into(), Duration::from_secs(80)),
        ];
        let partial = timings.report(false, None);
        assert!(!partial.finalized);
        assert_eq!(partial.success, None);
        assert_eq!(partial.slowest_stages.len(), 2);
        assert_eq!(partial.slowest_stages[0].label, "build");
        let json = serde_json::to_value(timings.report(true, Some(false))).unwrap();
        assert_eq!(json["finalized"], true);
        assert_eq!(json["success"], false);
        assert_eq!(json["slowest_stages"][0]["duration_secs"], 80.0);
    }

    #[test]
    fn parallel_stages_share_measurements_and_record_early_returns() {
        let timings = BuildTimings::default();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let timings = &timings;
                scope.spawn(move || {
                    let _stage = timings.stage("compile");
                    Err::<(), _>("compiler failed")
                });
            }
        });
        assert_eq!(timings.0.lock().unwrap().len(), 4);
    }
}
