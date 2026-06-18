use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct Config {
    pub repo_root: PathBuf,
    pub workers: usize,
    pub fail_fast: bool,
    pub changed: bool,
    pub timeout_secs: u64,
    pub seed: Option<u64>,
    pub timings_db_path: PathBuf,
    pub output_dir: PathBuf,
    /// Max estimated duration (ms) for a single batch before it is split further.
    pub max_batch_ms: u64,
    /// Max number of spec files in a single batch before it is split further.
    pub max_batch_files: usize,
    /// Boot the test environment once before workers start, to warm any shared
    /// on-disk caches (e.g. bootsnap) so N cold workers don't all recompile at once.
    pub prewarm: bool,
    /// Command used to run a batch of spec files, e.g. ["bundle", "exec", "rspec"].
    pub exec: Vec<String>,
    /// Only run examples with this tag (passed to the runner as `--tag <t>`).
    pub tag: Option<String>,
    /// Exclude examples with this tag (passed to the runner as `--tag ~<t>`).
    pub exclude_tag: Option<String>,
    /// Global env vars applied to every worker process (KEY=VALUE).
    pub extra_env: Vec<(String, String)>,
    /// Per-worker env templates; `{w}` in the value is replaced by the worker
    /// index. Use this to isolate per-worker resources without volley needing to
    /// know your stack, e.g. `--worker-env 'TEST_DATABASE=myapp_test_{w}'`.
    pub worker_env: Vec<(String, String)>,
}

/// Captured login-shell environment (loads RVM/rbenv/asdf/chruby setup).
/// Computed once, reused by all worker processes so they find the right Ruby.
static SHELL_ENV: OnceLock<HashMap<String, String>> = OnceLock::new();

pub fn shell_env() -> &'static HashMap<String, String> {
    SHELL_ENV.get_or_init(|| {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
        let output = std::process::Command::new(&shell)
            .args(["-l", "-c", "env"])
            .output();

        let env_map = match output {
            Ok(o) if o.status.success() => {
                let mut map = HashMap::new();
                for line in String::from_utf8_lossy(&o.stdout).lines() {
                    if let Some((key, value)) = line.split_once('=') {
                        map.insert(key.to_string(), value.to_string());
                    }
                }
                if map.is_empty() {
                    std::env::vars().collect()
                } else {
                    map
                }
            }
            _ => std::env::vars().collect(),
        };

        eprintln!(
            "[config] Captured {} env vars from login shell ({shell})",
            env_map.len()
        );
        env_map
    })
}

impl Config {
    pub fn detect() -> Self {
        let repo_root = find_repo_root();
        let timings_db_path = repo_root.join(".volley/timings.db");
        let output_dir = repo_root.join("outputs");

        Self {
            repo_root,
            workers: detect_workers(),
            fail_fast: false,
            changed: false,
            timeout_secs: 3600,
            seed: None,
            timings_db_path,
            output_dir,
            max_batch_ms: 180_000,
            max_batch_files: 50,
            prewarm: false,
            exec: vec!["bundle".into(), "exec".into(), "rspec".into()],
            tag: None,
            exclude_tag: None,
            extra_env: Vec::new(),
            worker_env: Vec::new(),
        }
    }

    pub fn ensure_output_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.output_dir)
    }
}

/// Walk up from the current directory to find the project root (the directory
/// containing a Gemfile). Falls back to the current directory.
fn find_repo_root() -> PathBuf {
    let mut dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let start = dir.clone();
    loop {
        if dir.join("Gemfile").exists() || dir.join(".git").exists() {
            return dir;
        }
        match dir.parent() {
            Some(parent) => dir = parent.to_path_buf(),
            None => return start,
        }
    }
}

fn detect_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}

/// Injects the full host (login-shell) environment into a `Command`, then applies
/// any overrides on top. Use this for every spawned process so it inherits the
/// developer's Ruby version manager / PATH / GEM_HOME, etc.
pub fn apply_host_env(cmd: &mut std::process::Command, overrides: &[(&str, &str)]) {
    cmd.env_clear();
    for (key, value) in shell_env() {
        cmd.env(key, value);
    }
    for (key, value) in overrides {
        cmd.env(key, value);
    }
}

/// Same as `apply_host_env` but takes owned `String` overrides.
pub fn apply_host_env_owned(cmd: &mut std::process::Command, overrides: &[(String, String)]) {
    cmd.env_clear();
    for (key, value) in shell_env() {
        cmd.env(key, value);
    }
    for (key, value) in overrides {
        cmd.env(key, value);
    }
}

/// Parse a `KEY=VALUE` string into a tuple, returning None if malformed.
pub fn parse_env_var(s: &str) -> Option<(String, String)> {
    s.split_once('=').map(|(k, v)| (k.to_string(), v.to_string()))
}
