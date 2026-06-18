use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct SpecFile {
    pub path: PathBuf,
    pub relative_path: String,
    pub line_count: usize,
}

/// Directory names that never contain runnable specs.
const SKIP_DIRS: &[&str] = &[
    ".git", "vendor", "node_modules", "tmp", "target", ".bundle", "log", "coverage",
];
/// Path fragments excluded from the spec set (helpers, fixtures, generated docs).
const SKIP_FRAGMENTS: &[&str] = &["/fixtures/", "/support/", "/factories/", "/docs/"];

/// Recursively discover every `*_spec.rb` under the project root.
pub fn discover_all(repo_root: &Path) -> Vec<SpecFile> {
    let mut specs = Vec::new();
    walk(repo_root, repo_root, &mut specs);
    specs.retain(|s| !SKIP_FRAGMENTS.iter().any(|frag| s.relative_path.contains(frag)));
    specs.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    specs
}

fn walk(repo_root: &Path, dir: &Path, specs: &mut Vec<SpecFile>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            walk(repo_root, &path, specs);
        } else if path
            .file_name()
            .map(|n| n.to_string_lossy().ends_with("_spec.rb"))
            .unwrap_or(false)
        {
            if let Some(spec) = parse_spec_file(repo_root, &path) {
                specs.push(spec);
            }
        }
    }
}

fn parse_spec_file(repo_root: &Path, path: &Path) -> Option<SpecFile> {
    let relative_path = path.strip_prefix(repo_root).ok()?.to_string_lossy().to_string();
    let line_count = std::fs::read_to_string(path).map(|c| c.lines().count()).unwrap_or(0);
    Some(SpecFile {
        path: path.to_path_buf(),
        relative_path,
        line_count,
    })
}

/// Discover only specs changed versus a base ref (default `origin/main`), falling
/// back to the working-tree diff, then to the full set.
pub fn discover_changed(repo_root: &Path, base_ref: &str) -> Vec<SpecFile> {
    let changed_files = git_changed_files(repo_root, base_ref);
    if changed_files.is_empty() {
        return discover_all(repo_root);
    }
    let changed: std::collections::HashSet<&str> = changed_files.iter().map(|s| s.as_str()).collect();
    discover_all(repo_root)
        .into_iter()
        .filter(|s| changed.contains(s.relative_path.as_str()))
        .collect()
}

fn git_changed_files(repo_root: &Path, base_ref: &str) -> Vec<String> {
    let run = |args: &[&str]| -> Option<Vec<String>> {
        let mut cmd = std::process::Command::new("git");
        cmd.args(args);
        cmd.current_dir(repo_root);
        crate::config::apply_host_env(&mut cmd, &[]);
        let out = cmd.output().ok()?;
        if out.status.success() {
            Some(String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect())
        } else {
            None
        }
    };
    run(&["diff", "--name-only", "--merge-base", base_ref])
        .filter(|v| !v.is_empty())
        .or_else(|| run(&["diff", "--name-only", "HEAD"]))
        .unwrap_or_default()
}
