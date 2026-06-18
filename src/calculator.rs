use crate::cache;
use crate::config;
use rusqlite::Connection;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Deserialize)]
struct TimingsJson {
    #[allow(dead_code)]
    run_id: String,
    #[allow(dead_code)]
    git_sha: String,
    spec_files: Vec<TimingEntry>,
}

#[derive(Deserialize)]
struct TimingEntry {
    path: String,
    blob: String,
    duration_ms: u64,
    examples: usize,
    passed: usize,
    failed: usize,
}

pub fn run_calc(
    ingest_glob: &str,
    db_path: &Path,
    days: u32,
    do_commit: bool,
) -> Result<(), String> {
    let db_path = if db_path.is_absolute() {
        db_path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(db_path)
    };

    cache::init_db(&db_path);
    let conn = Connection::open(&db_path).map_err(|e| format!("SQLite: {e}"))?;
    cache::ensure_schema(&conn);

    let samples = collect_samples(ingest_glob);
    eprintln!("[calc] Collected {} timing samples from {} files", samples.len(), count_glob(ingest_glob));

    let aggregated = aggregate_samples(samples, days);
    eprintln!("[calc] Aggregated to {} unique spec files", aggregated.len());

    update_db(&conn, &aggregated);
    update_cache_stats(&conn)?;

    if do_commit {
        commit_db(&db_path)?;
    }

    eprintln!("[calc] Done. Timing database updated at {}", db_path.display());
    Ok(())
}

fn collect_samples(glob: &str) -> Vec<TimingEntry> {
    let mut samples = Vec::new();
    let paths = glob_paths(glob);
    for path in paths {
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[calc] Skipping {}: {e}", path.display());
                continue;
            }
        };
        match serde_json::from_str::<TimingsJson>(&content) {
            Ok(data) => samples.extend(data.spec_files),
            Err(e) => eprintln!("[calc] JSON parse error in {}: {e}", path.display()),
        }
    }
    samples
}

fn count_glob(glob: &str) -> usize {
    glob_paths(glob).len()
}

fn glob_paths(glob: &str) -> Vec<std::path::PathBuf> {
    let expanded = shellexpand::tilde(glob);
    if let Some(iter) = glob::glob(&expanded) {
        let paths: Vec<std::path::PathBuf> = iter.filter_map(|r| r.ok()).collect();
        if !paths.is_empty() {
            return paths;
        }
    }
    if std::path::Path::new(glob).is_dir() {
        if let Ok(entries) = std::fs::read_dir(glob) {
            return entries
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
                .map(|e| e.path())
                .collect();
        }
    }
    if std::path::Path::new(glob).is_file() {
        return vec![std::path::PathBuf::from(glob)];
    }
    Vec::new()
}

fn aggregate_samples(
    samples: Vec<TimingEntry>,
    _days: u32,
) -> HashMap<String, AggregatedTiming> {
    let mut by_file: HashMap<String, Vec<TimingEntry>> = HashMap::new();
    for s in samples {
        // Normalize to repo-relative form (strip "./") so DB keys match the
        // partitioner's lookups and so re-ingesting old artifacts is idempotent.
        let key = s.path.trim_start_matches("./").to_string();
        by_file.entry(key).or_default().push(s);
    }

    let mut result = HashMap::new();
    for (path, entries) in by_file {
        let mut durations: Vec<u64> = entries.iter().map(|e| e.duration_ms).collect();
        durations.sort();
        let n = durations.len();
        let median = if n == 0 {
            0
        } else if n % 2 == 1 {
            durations[n / 2]
        } else {
            (durations[n / 2 - 1] + durations[n / 2]) / 2
        };

        let mean = durations.iter().sum::<u64>() / n.max(1) as u64;
        let std_dev = if n > 1 {
            let variance = durations
                .iter()
                .map(|d| {
                    let diff = *d as f64 - mean as f64;
                    diff * diff
                })
                .sum::<f64>()
                / (n - 1) as f64;
            variance.sqrt()
        } else {
            0.0
        };

        let filtered: Vec<u64> = if std_dev > 0.0 && n > 2 {
            durations
                .iter()
                .filter(|d: &&u64| ((**d as f64 - mean as f64).abs()) <= 3.0 * std_dev)
                .copied()
                .collect()
        } else {
            durations.clone()
        };

        let final_duration = if filtered.is_empty() {
            median
        } else {
            filtered.iter().sum::<u64>() / filtered.len() as u64
        };

        let last = entries.last().unwrap();
        let blob = if !last.blob.is_empty() {
            last.blob.clone()
        } else {
            compute_blob_hash(&path).unwrap_or_default()
        };

        result.insert(
            path.clone(),
            AggregatedTiming {
                spec_file: path,
                file_blob: blob,
                duration_ms: final_duration,
                example_count: last.examples as i64,
                pass_count: last.passed as i64,
                fail_count: last.failed as i64,
                sample_count: n as i64,
            },
        );
    }
    result
}

struct AggregatedTiming {
    spec_file: String,
    file_blob: String,
    duration_ms: u64,
    example_count: i64,
    pass_count: i64,
    fail_count: i64,
    sample_count: i64,
}

fn update_db(conn: &Connection, timings: &HashMap<String, AggregatedTiming>) {
    let now = chrono_now();
    for t in timings.values() {
        let _ = conn.execute(
            "INSERT OR REPLACE INTO spec_timings
                (spec_file, file_blob, duration_ms, example_count, pass_count, fail_count, sample_count, last_run_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                t.spec_file,
                t.file_blob,
                t.duration_ms as i64,
                t.example_count,
                t.pass_count,
                t.fail_count,
                t.sample_count,
                now,
            ],
        );
    }
    eprintln!("[calc] Updated {} entries in spec_timings", timings.len());
}

fn update_cache_stats(conn: &Connection) -> Result<(), String> {
    let mut stmt = conn
        .prepare("SELECT spec_file, duration_ms FROM spec_timings")
        .map_err(|e| format!("SQLite: {e}"))?;
    let mut total_ms_per_line: f64 = 0.0;
    let mut count: i64 = 0;

    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
            ))
        })
        .map_err(|e| format!("SQLite: {e}"))?;

    let mut values: Vec<f64> = Vec::new();
    for row in rows.flatten() {
        if let Some(lc) = line_count_of_file(&row.0) {
            if lc > 0 {
                values.push(row.1 as f64 / lc as f64);
            }
        }
    }

    if !values.is_empty() {
        values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mid = values.len() / 2;
        total_ms_per_line = values[mid];
        count = values.len() as i64;
    }

    let now = chrono_now();
    let _ = conn.execute(
        "INSERT OR REPLACE INTO cache_stats (key, value) VALUES ('median_ms_per_line', ?1)",
        rusqlite::params![total_ms_per_line],
    );
    let _ = conn.execute(
        "INSERT OR REPLACE INTO cache_stats (key, value) VALUES ('total_known_files', ?1)",
        rusqlite::params![count as f64],
    );
    let _ = conn.execute(
        "INSERT OR REPLACE INTO cache_stats (key, value) VALUES ('generated_at', ?1)",
        rusqlite::params![now],
    );

    eprintln!(
        "[calc] cache_stats: median_ms_per_line={total_ms_per_line:.2}, known_files={count}"
    );
    Ok(())
}

fn line_count_of_file(path: &str) -> Option<usize> {
    std::fs::read_to_string(path).ok().map(|c| c.lines().count())
}

fn compute_blob_hash(path: &str) -> Option<String> {
    let mut cmd = std::process::Command::new("git");
    cmd.args(["hash-object", path]);
    config::apply_host_env(&mut cmd, &[]);
    let output = cmd.output().ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        None
    }
}

fn commit_db(db_path: &Path) -> Result<(), String> {
    let path = db_path.to_string_lossy();
    eprintln!("[calc] Staging {path}...");
    let mut cmd = std::process::Command::new("git");
    cmd.args(["add", &path]);
    config::apply_host_env(&mut cmd, &[]);
    let status = cmd.status().map_err(|e| format!("git add: {e}"))?;
    if !status.success() {
        return Err("git add failed".to_string());
    }

    let mut cmd = std::process::Command::new("git");
    cmd.args(["diff", "--cached", "--quiet"]);
    config::apply_host_env(&mut cmd, &[]);
    let diff = cmd.status().map_err(|e| format!("git diff: {e}"))?;
    if diff.success() {
        eprintln!("[calc] No changes to commit");
        return Ok(());
    }

    let mut cmd = std::process::Command::new("git");
    cmd.args(["rev-parse", "--abbrev-ref", "HEAD"]);
    config::apply_host_env(&mut cmd, &[]);
    let branch = cmd.output().map_err(|e| format!("git branch: {e}"))?;
    let branch_name = String::from_utf8_lossy(&branch.stdout).trim().to_string();
    eprintln!("[calc] On branch: {branch_name}");

    let mut cmd = std::process::Command::new("git");
    cmd.args(["pull", "--rebase", "origin", &branch_name]);
    config::apply_host_env(&mut cmd, &[]);
    let _ = cmd.status();

    let mut cmd = std::process::Command::new("git");
    cmd.args(["commit", "-m", "[skip ci] refresh test timings"]);
    config::apply_host_env(&mut cmd, &[]);
    let commit_status = cmd.status().map_err(|e| format!("git commit: {e}"))?;
    if !commit_status.success() {
        return Err("git commit failed".to_string());
    }

    let mut cmd = std::process::Command::new("git");
    cmd.args(["push", "origin", &branch_name]);
    config::apply_host_env(&mut cmd, &[]);
    let push_status = cmd.status();
    match push_status {
        Ok(s) if s.success() => {
            eprintln!("[calc] Pushed to {branch_name}");
        }
        _ => {
            eprintln!("[calc] First push failed, rebasing and retrying...");
            let mut cmd = std::process::Command::new("git");
            cmd.args(["pull", "--rebase", "origin", &branch_name]);
            config::apply_host_env(&mut cmd, &[]);
            let _ = cmd.status();
            let mut cmd = std::process::Command::new("git");
            cmd.args(["push", "origin", &branch_name]);
            config::apply_host_env(&mut cmd, &[]);
            let retry = cmd.status();
            match retry {
                Ok(s) if s.success() => eprintln!("[calc] Push succeeded on retry"),
                _ => return Err("git push failed after retry (not force-pushing)".to_string()),
            }
        }
    }

    Ok(())
}

fn chrono_now() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}", now.as_secs())
}

mod shellexpand {
    pub fn tilde(s: &str) -> String {
        if let Some(rest) = s.strip_prefix("~/") {
            if let Ok(home) = std::env::var("HOME") {
                return format!("{home}/{rest}");
            }
        }
        s.to_string()
    }
}

mod glob {
    pub fn glob(pattern: &str) -> Option<GlobIter> {
        let pattern = pattern.to_string();
        Some(GlobIter {
            pattern,
            idx: 0,
            results: None,
        })
    }

    pub struct GlobIter {
        pattern: String,
        idx: usize,
        results: Option<Vec<std::path::PathBuf>>,
    }

    impl Iterator for GlobIter {
        type Item = Result<std::path::PathBuf, std::convert::Infallible>;

        fn next(&mut self) -> Option<Self::Item> {
            if self.results.is_none() {
                self.results = Some(self.do_glob());
                self.idx = 0;
            }
            let results = self.results.as_ref()?;
            if self.idx < results.len() {
                let p = results[self.idx].clone();
                self.idx += 1;
                Some(Ok(p))
            } else {
                None
            }
        }
    }

    impl GlobIter {
        fn do_glob(&self) -> Vec<std::path::PathBuf> {
            let mut results = Vec::new();
            let parts: Vec<&str> = self.pattern.split('/').collect();
            let mut base = std::path::PathBuf::from("/");
            let mut start = 0;
            if self.pattern.starts_with('/') {
                start = 1;
            } else {
                base = std::env::current_dir().unwrap_or_default();
            }

            self.glob_recursive(&base, &parts[start..], &mut results);
            results
        }

        fn glob_recursive(
            &self,
            current: &std::path::Path,
            parts: &[&str],
            results: &mut Vec<std::path::PathBuf>,
        ) {
            if parts.is_empty() {
                if current.is_file() {
                    results.push(current.to_path_buf());
                }
                return;
            }
            let part = parts[0];
            let rest = &parts[1..];

            if part == "**" {
                if rest.is_empty() {
                    self.collect_all_files(current, results);
                } else {
                    self.glob_recursive(current, rest, results);
                    if let Ok(entries) = std::fs::read_dir(current) {
                        for entry in entries.flatten() {
                            if entry.path().is_dir() {
                                self.glob_recursive(&entry.path(), parts, results);
                            }
                        }
                    }
                }
                return;
            }

            if !part.contains('*') && !part.contains('?') && !part.contains('[') {
                let next = current.join(part);
                if next.exists() {
                    self.glob_recursive(&next, rest, results);
                }
                return;
            }

            if let Ok(entries) = std::fs::read_dir(current) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if matches_glob(part, &name) {
                        self.glob_recursive(&entry.path(), rest, results);
                    }
                }
            }
        }

        fn collect_all_files(&self, dir: &std::path::Path, results: &mut Vec<std::path::PathBuf>) {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        self.collect_all_files(&path, results);
                    } else {
                        results.push(path);
                    }
                }
            }
        }
    }

    fn matches_glob(pattern: &str, name: &str) -> bool {
        let pb: Vec<char> = pattern.chars().collect();
        let nb: Vec<char> = name.chars().collect();
        glob_match(&pb, &nb)
    }

    fn glob_match(p: &[char], s: &[char]) -> bool {
        if p.is_empty() {
            return s.is_empty();
        }
        match p[0] {
            '*' => {
                for i in 0..=s.len() {
                    if glob_match(&p[1..], &s[i..]) {
                        return true;
                    }
                }
                false
            }
            '?' => {
                if s.is_empty() {
                    false
                } else {
                    glob_match(&p[1..], &s[1..])
                }
            }
            c => {
                if !s.is_empty() && s[0] == c {
                    glob_match(&p[1..], &s[1..])
                } else {
                    false
                }
            }
        }
    }
}
