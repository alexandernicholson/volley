use crate::config;
use crate::discovery::SpecFile;
use crate::partitioner::Batch;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct WorkerResult {
    pub worker_id: usize,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub files_run: usize,
    pub junit_path: std::path::PathBuf,
}

/// Immutable per-run settings shared by every worker.
#[derive(Clone)]
pub struct RunSpec {
    pub exec: Vec<String>,
    pub seed: Option<u64>,
    pub timeout_secs: u64,
    pub tag: Option<String>,
    pub exclude_tag: Option<String>,
    pub extra_env: Vec<(String, String)>,
    pub worker_env: Vec<(String, String)>,
}

/// Shared progress state for the live dashboard.
pub struct Progress {
    pub total_files: usize,
    pub total_batches: usize,
    pub completed_files: AtomicUsize,
    pub completed_batches: AtomicUsize,
    pub failed_files: AtomicUsize,
    pub start_time: Instant,
    pub worker_state: Mutex<Vec<(usize, String, Option<Instant>)>>,
}

impl Progress {
    pub fn new(total_files: usize, total_batches: usize, num_workers: usize) -> Self {
        Self {
            total_files,
            total_batches,
            completed_files: AtomicUsize::new(0),
            completed_batches: AtomicUsize::new(0),
            failed_files: AtomicUsize::new(0),
            start_time: Instant::now(),
            worker_state: Mutex::new((0..num_workers).map(|_| (0, String::new(), None)).collect()),
        }
    }
}

/// Run all batches using a shared work-stealing queue: each worker pulls the next
/// (heaviest-remaining) batch when it finishes, so there is no idle time.
pub fn run_workers(
    batches: Vec<Batch>,
    num_workers: usize,
    output_dir: &std::path::Path,
    spec: &RunSpec,
) -> Vec<WorkerResult> {
    let total_files: usize = batches.iter().map(|b| b.files.len()).sum();
    let total_batches = batches.len();

    let queue: Arc<Mutex<Vec<Batch>>> = Arc::new(Mutex::new(batches));
    let progress = Arc::new(Progress::new(total_files, total_batches, num_workers));
    let results: Arc<Mutex<Vec<WorkerResult>>> = Arc::new(Mutex::new(Vec::new()));

    let dash_progress = Arc::clone(&progress);
    let _dash = thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(30));
        print_dashboard(&dash_progress);
    });

    let handles: Vec<_> = (0..num_workers)
        .map(|worker_id| {
            let output_dir = output_dir.to_path_buf();
            let queue = Arc::clone(&queue);
            let progress = Arc::clone(&progress);
            let results = Arc::clone(&results);
            let spec = spec.clone();
            thread::spawn(move || {
                let result = run_worker_loop(worker_id, &queue, &progress, &output_dir, &spec);
                results.lock().unwrap().push(result);
            })
        })
        .collect();

    for handle in handles {
        let _ = handle.join();
    }
    print_dashboard(&progress);

    let elapsed = progress.start_time.elapsed().as_secs_f64();
    let done_files = progress.completed_files.load(Ordering::Relaxed);
    eprintln!(
        "\n[progress] {done_files} files in {elapsed:.1}s ({:.1} files/s)",
        done_files as f64 / elapsed.max(0.001)
    );

    Arc::try_unwrap(results).unwrap().into_inner().unwrap()
}

fn print_dashboard(progress: &Progress) {
    let elapsed = progress.start_time.elapsed().as_secs_f64();
    let done_files = progress.completed_files.load(Ordering::Relaxed);
    let done_batches = progress.completed_batches.load(Ordering::Relaxed);
    let failed = progress.failed_files.load(Ordering::Relaxed);
    let remaining_files = progress.total_files.saturating_sub(done_files);
    let rate = if elapsed > 0.0 { done_files as f64 / elapsed } else { 0.0 };
    let eta = if rate > 0.1 { remaining_files as f64 / rate } else { 0.0 };

    eprintln!();
    eprintln!("┌──────────────── LIVE PROGRESS ────────────────┐");
    eprintln!(
        "│ elapsed {:>5.0}s │ files {:>4}/{:<4} │ batches {:>3}/{:<3} │",
        elapsed, done_files, progress.total_files, done_batches, progress.total_batches
    );
    eprintln!(
        "│ rate {:>5.1}/s │ failed {:>4} │ ETA {:>5.0}s          │",
        rate, failed, eta
    );
    eprintln!("└────────────────────────────────────────────────┘");
}

fn run_worker_loop(
    worker_id: usize,
    queue: &Mutex<Vec<Batch>>,
    progress: &Progress,
    output_dir: &std::path::Path,
    spec: &RunSpec,
) -> WorkerResult {
    let junit_path = output_dir.join(format!("worker_{worker_id}.xml"));
    let start = Instant::now();
    let mut overall_exit = 0;
    let mut files_done = 0;
    let mut batch_num = 0;

    write_empty_junit(&junit_path, worker_id);

    loop {
        // Batches are sorted heaviest-first, so remove(0) is the longest remaining.
        let batch = {
            let mut q = queue.lock().unwrap();
            if q.is_empty() {
                None
            } else {
                Some(q.remove(0))
            }
        };
        let batch = match batch {
            Some(b) => b,
            None => break,
        };

        batch_num += 1;
        let label = batch.label();
        let file_count = batch.files.len();
        eprintln!(
            "[w{worker_id}] {label}: {file_count} files, est {:.1}s",
            batch.est_ms as f64 / 1000.0
        );
        if let Ok(mut states) = progress.worker_state.lock() {
            if worker_id < states.len() {
                states[worker_id] = (files_done, label.clone(), Some(Instant::now()));
            }
        }

        let batch_junit = output_dir.join(format!("worker_{worker_id}_b{batch_num}.xml"));
        let exit_code = run_single_batch(worker_id, &label, &batch.files, &batch_junit, spec);
        if exit_code != 0 {
            overall_exit = 1;
            progress.failed_files.fetch_add(file_count, Ordering::Relaxed);
        }
        files_done += file_count;
        progress.completed_files.fetch_add(file_count, Ordering::Relaxed);
        progress.completed_batches.fetch_add(1, Ordering::Relaxed);
        merge_junit_into(&batch_junit, &junit_path);
        eprintln!(
            "[w{worker_id}] {label} done (exit {exit_code}, {files_done} files, {:.1}s elapsed)",
            start.elapsed().as_secs_f64()
        );
    }

    if let Ok(mut states) = progress.worker_state.lock() {
        if worker_id < states.len() {
            states[worker_id] = (files_done, String::new(), None);
        }
    }
    WorkerResult {
        worker_id,
        exit_code: overall_exit,
        duration_ms: start.elapsed().as_millis() as u64,
        files_run: files_done,
        junit_path,
    }
}

fn run_single_batch(
    worker_id: usize,
    label: &str,
    files: &[SpecFile],
    junit_path: &std::path::Path,
    spec: &RunSpec,
) -> i32 {
    if files.is_empty() {
        return 0;
    }
    let (program, base_args) = match spec.exec.split_first() {
        Some((p, rest)) => (p.clone(), rest.to_vec()),
        None => return 1,
    };

    let mut cmd = Command::new(&program);
    cmd.args(&base_args);
    cmd.args(["--format", "documentation"]);
    cmd.args(["--format", "RspecJunitFormatter"]);
    cmd.arg("--out");
    cmd.arg(junit_path);
    if let Some(t) = &spec.tag {
        cmd.args(["--tag", t]);
    }
    if let Some(t) = &spec.exclude_tag {
        cmd.args(["--tag", &format!("~{t}")]);
    }
    if let Some(s) = spec.seed {
        cmd.args(["--seed", &s.to_string()]);
    }
    for f in files {
        cmd.arg(&f.path);
    }

    // Per-worker env: globals + templated worker vars (`{w}` -> worker index).
    let mut overrides: Vec<(String, String)> = spec.extra_env.clone();
    let w = worker_id.to_string();
    for (k, v) in &spec.worker_env {
        overrides.push((k.clone(), v.replace("{w}", &w)));
    }
    config::apply_host_env_owned(&mut cmd, &overrides);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let start = Instant::now();
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[w{worker_id}] Failed to spawn `{program}` for {label}: {e}");
            return 1;
        }
    };

    let prefix = format!("[w{worker_id}:{label}] ");
    let stderr_prefix = prefix.clone();
    let stdout_handle = child.stdout.take().map(|s| {
        thread::spawn(move || {
            for line in BufReader::new(s).lines().map_while(Result::ok) {
                eprintln!("{prefix}{line}");
            }
        })
    });
    let stderr_handle = child.stderr.take().map(|s| {
        thread::spawn(move || {
            for line in BufReader::new(s).lines().map_while(Result::ok) {
                eprintln!("{stderr_prefix}{line}");
            }
        })
    });

    let timeout = Duration::from_secs(spec.timeout_secs);
    let exit_code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(1),
            Ok(None) => {
                if start.elapsed() > timeout {
                    eprintln!("[w{worker_id}] Timeout after {}s, killing {label}...", spec.timeout_secs);
                    let _ = child.kill();
                    let _ = child.wait();
                    break 124;
                }
                thread::sleep(Duration::from_millis(200));
            }
            Err(_) => break 1,
        }
    };
    let _ = stdout_handle.map(|h| h.join());
    let _ = stderr_handle.map(|h| h.join());
    exit_code
}

/// Boot the test environment once (loading one spec via `--dry-run`, which
/// compiles but runs nothing) to warm shared on-disk caches before N workers
/// cold-start together.
pub fn prewarm(sample: &std::path::Path, spec: &RunSpec) {
    eprintln!("[prewarm] Warming caches with a single dry-run boot...");
    let start = Instant::now();
    let (program, base_args) = match spec.exec.split_first() {
        Some((p, rest)) => (p.clone(), rest.to_vec()),
        None => return,
    };
    let mut cmd = Command::new(&program);
    cmd.args(&base_args);
    cmd.args(["--dry-run"]);
    cmd.arg(sample);
    let mut overrides: Vec<(String, String)> = spec.extra_env.clone();
    for (k, v) in &spec.worker_env {
        overrides.push((k.clone(), v.replace("{w}", "0")));
    }
    config::apply_host_env_owned(&mut cmd, &overrides);
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    let _ = cmd.status();
    eprintln!("[prewarm] done in {:.1}s", start.elapsed().as_secs_f64());
}

fn write_empty_junit(path: &std::path::Path, worker_id: usize) {
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites>
<testsuite tests="0" failures="0" errors="0" skipped="0" time="0.0" name="worker_{worker_id}"></testsuite>
</testsuites>"#
    );
    let _ = std::fs::write(path, content);
}

fn merge_junit_into(batch_xml: &std::path::Path, worker_xml: &std::path::Path) {
    let batch_content = match std::fs::read_to_string(batch_xml) {
        Ok(c) => c,
        Err(_) => return,
    };
    let worker_content = match std::fs::read_to_string(worker_xml) {
        Ok(c) => c,
        Err(_) => return,
    };
    let batch_suites = extract_testsuites(&batch_content);
    if batch_suites.is_empty() {
        return;
    }
    let updated = if let Some(pos) = worker_content.rfind("</testsuites>") {
        let mut s = worker_content[..pos].to_string();
        s.push_str(&batch_suites);
        s.push_str("</testsuites>\n");
        s
    } else {
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites>\n{batch_suites}</testsuites>\n")
    };
    let _ = std::fs::write(worker_xml, updated);
}

fn extract_testsuites(content: &str) -> String {
    let mut result = String::new();
    let mut in_suite = false;
    for line in content.lines() {
        if line.contains("<testsuite ") || line.contains("<testsuite>") {
            in_suite = true;
        }
        if in_suite {
            result.push_str(line);
            result.push('\n');
        }
        if line.contains("</testsuite>") {
            in_suite = false;
        }
    }
    result
}
