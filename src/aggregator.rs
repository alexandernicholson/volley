use crate::config;
use crate::junit;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize)]
pub struct TimingsJson {
    pub run_id: String,
    pub git_sha: String,
    pub spec_files: Vec<TimingEntry>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct TimingEntry {
    pub path: String,
    pub blob: String,
    pub duration_ms: u64,
    pub examples: usize,
    pub passed: usize,
    pub failed: usize,
}

pub fn aggregate_results(
    worker_results: &[crate::worker::WorkerResult],
    output_dir: &Path,
    run_id: &str,
    git_sha: &str,
) -> (i32, Vec<TimingEntry>) {
    let mut all_suites: Vec<(usize, Vec<junit::TestSuite>)> = Vec::new();
    let mut overall_exit_code = 0;
    let mut all_timings = Vec::new();
    let mut totals = SuiteTotals::default();

    for wr in worker_results {
        if wr.exit_code != 0 {
            overall_exit_code = 1;
        }
        let suites = junit::parse_junit_file(&wr.junit_path);
        for s in &suites {
            totals.tests += s.tests;
            totals.failures += s.failures;
            totals.errors += s.errors;
            totals.skipped += s.skipped;
        }
        let file_timings = junit::extract_file_timings(&suites);
        for ft in &file_timings {
            all_timings.push(TimingEntry {
                path: ft.path.clone(),
                blob: String::new(),
                duration_ms: ft.duration_ms,
                examples: ft.example_count,
                passed: ft.pass_count,
                failed: ft.fail_count,
            });
        }
        all_suites.push((wr.worker_id, suites));
    }

    let merged_path = output_dir.join("results.xml");
    if let Err(e) = junit::merge_junit_xml(all_suites.clone(), &merged_path) {
        eprintln!("[aggregator] Failed to write merged JUnit XML: {e}");
    }

    let timings_json = TimingsJson {
        run_id: run_id.to_string(),
        git_sha: git_sha.to_string(),
        spec_files: all_timings.clone(),
    };

    let timings_path = output_dir.join("timings.json");
    match serde_json::to_string_pretty(&timings_json) {
        Ok(json) => {
            if let Err(e) = std::fs::write(&timings_path, json) {
                eprintln!("[aggregator] Failed to write timings.json: {e}");
            }
            eprintln!("[aggregator] Wrote timings.json with {} entries", all_timings.len());
        }
        Err(e) => eprintln!("[aggregator] Failed to serialize timings.json: {e}"),
    }

    // A run with failing/erroring examples must fail even if a worker process
    // happened to exit 0 (e.g. a crashed RSpec that still wrote partial XML).
    if totals.failures + totals.errors > 0 {
        overall_exit_code = 1;
    }

    print_summary(worker_results, &totals);

    (overall_exit_code, all_timings)
}

#[derive(Default)]
struct SuiteTotals {
    tests: i64,
    failures: i64,
    errors: i64,
    skipped: i64,
}

fn print_summary(worker_results: &[crate::worker::WorkerResult], totals: &SuiteTotals) {
    let total_files: usize = worker_results.iter().map(|w| w.files_run).sum();
    let total_ms: u64 = worker_results.iter().map(|w| w.duration_ms).max().unwrap_or(0);
    let passed = (totals.tests - totals.failures - totals.errors - totals.skipped).max(0);

    eprintln!("\n{}", "=".repeat(70));
    eprintln!("TEST RUN SUMMARY");
    eprintln!("{}", "=".repeat(70));
    for wr in worker_results {
        let status = if wr.exit_code == 0 { "PASS" } else { "FAIL" };
        eprintln!(
            "  worker {}: {} — {} files, {:.1}s (exit {})",
            wr.worker_id,
            status,
            wr.files_run,
            wr.duration_ms as f64 / 1000.0,
            wr.exit_code
        );
    }
    eprintln!(
        "\n  Examples: {} | passed: {} | failed: {} | errors: {} | skipped: {}",
        totals.tests, passed, totals.failures, totals.errors, totals.skipped
    );
    eprintln!(
        "  Files: {} | wall time: {:.1}s",
        total_files,
        total_ms as f64 / 1000.0
    );
    eprintln!("{}", "=".repeat(70));
}

/// Run a configurable lint command (e.g. `bundle exec rubocop`) in the project
/// root and return its exit code.
pub fn run_lint(command: &[String], output_dir: &Path, repo_root: &Path, extra_env: &[(String, String)]) -> i32 {
    let (program, rest) = match command.split_first() {
        Some((p, r)) => (p, r),
        None => {
            eprintln!("[lint] No lint command provided");
            return 1;
        }
    };
    eprintln!("[lint] Running: {}", command.join(" "));
    let mut cmd = Command::new(program);
    cmd.args(rest);
    cmd.current_dir(repo_root);
    config::apply_host_env_owned(&mut cmd, extra_env);
    let code = cmd.status().map(|s| s.code().unwrap_or(1)).unwrap_or_else(|e| {
        eprintln!("[lint] Failed to run lint command: {e}");
        1
    });
    eprintln!("[lint] exited with code {code}");
    let _ = std::fs::write(output_dir.join("final_code.txt"), code.to_string());
    code
}

pub fn get_git_sha(repo_root: &Path) -> String {
    let mut cmd = Command::new("git");
    cmd.args(["rev-parse", "--short", "HEAD"]);
    cmd.current_dir(repo_root);
    config::apply_host_env(&mut cmd, &[]);
    cmd.output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "unknown".to_string())
}

use std::process::Command;
