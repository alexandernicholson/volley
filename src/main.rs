mod aggregator;
mod cache;
mod calculator;
mod config;
mod discovery;
mod junit;
mod partitioner;
mod worker;

use clap::{Parser, Subcommand};
use std::path::PathBuf;
use worker::RunSpec;

#[derive(Parser)]
#[command(name = "volley", version, about = "Fast, self-optimizing parallel RSpec test runner")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the test suite in parallel (default).
    Run(RunArgs),
    /// Update the timing cache from emitted timings.json artifacts.
    Calc {
        #[arg(long, help = "Glob/dir/file of timings.json artifacts to ingest")]
        ingest: String,
        #[arg(long, default_value = "7")]
        days: u32,
        #[arg(long)]
        timings_db: Option<PathBuf>,
        #[arg(long, help = "git add+commit+push the updated cache to the current branch")]
        commit: bool,
    },
    /// Run a lint command (default: bundle exec rubocop) and publish its result.
    Lint {
        #[arg(long, default_value = "bundle exec rubocop", help = "Lint command to run")]
        exec: String,
        #[arg(long)]
        output_dir: Option<PathBuf>,
        #[arg(long = "env")]
        envs: Vec<String>,
    },
}

#[derive(clap::Args)]
struct RunArgs {
    #[arg(long, help = "Number of parallel worker processes (default: CPU count)")]
    workers: Option<usize>,
    #[arg(long, default_value = "bundle exec rspec", help = "Command used to run a batch of specs")]
    exec: String,
    #[arg(long, help = "Only run examples with this tag (rspec --tag <t>)")]
    tag: Option<String>,
    #[arg(long, help = "Exclude examples with this tag (rspec --tag ~<t>)")]
    exclude_tag: Option<String>,
    #[arg(long = "worker-env", help = "Per-worker env KEY=VALUE; '{w}' in VALUE becomes the worker index (repeatable)")]
    worker_envs: Vec<String>,
    #[arg(long = "env", help = "Global env KEY=VALUE applied to every worker (repeatable)")]
    envs: Vec<String>,
    #[arg(long, default_value = "3600")]
    timeout_secs: u64,
    #[arg(long)]
    seed: Option<u64>,
    #[arg(long)]
    timings_db: Option<PathBuf>,
    #[arg(long)]
    output_dir: Option<PathBuf>,
    #[arg(long, help = "Only run specs whose path starts with this prefix")]
    path: Option<String>,
    #[arg(long, help = "Only run specs changed vs --base-ref")]
    changed: bool,
    #[arg(long, default_value = "origin/main", help = "Base ref for --changed")]
    base_ref: String,
    #[arg(long, help = "Split a batch when its estimated duration exceeds this many seconds")]
    max_batch_secs: Option<u64>,
    #[arg(long, help = "Split a batch when it exceeds this many spec files")]
    max_batch_files: Option<usize>,
    #[arg(long, help = "Discover + partition + print the plan, then exit (no tests run)")]
    dry_run: bool,
    #[arg(long, help = "Boot the test env once before workers to warm shared caches")]
    prewarm: bool,
    #[arg(long)]
    fail_fast: bool,
}

/// Wrapper so we can materialize default `RunArgs` (clap applies default values
/// only while parsing) when `volley` is invoked with no subcommand.
#[derive(Parser)]
struct DefaultRun {
    #[command(flatten)]
    run: RunArgs,
}

fn main() {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or_else(|| Command::Run(DefaultRun::parse_from(["volley"]).run));
    let exit_code = match command {
        Command::Run(args) => run_tests(args),
        Command::Lint { exec, output_dir, envs } => {
            let mut cfg = config::Config::detect();
            if let Some(od) = output_dir {
                cfg.output_dir = od;
            }
            cfg.extra_env = envs.iter().filter_map(|s| config::parse_env_var(s)).collect();
            let _ = cfg.ensure_output_dir();
            let cmd: Vec<String> = exec.split_whitespace().map(String::from).collect();
            aggregator::run_lint(&cmd, &cfg.output_dir, &cfg.repo_root, &cfg.extra_env)
        }
        Command::Calc { ingest, days, timings_db, commit } => {
            let cfg = config::Config::detect();
            let db_path = timings_db.unwrap_or(cfg.timings_db_path);
            match calculator::run_calc(&ingest, &db_path, days, commit) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("[calc] ERROR: {e}");
                    1
                }
            }
        }
    };
    std::process::exit(exit_code);
}

fn run_tests(args: RunArgs) -> i32 {
    let start = std::time::Instant::now();
    let mut cfg = config::Config::detect();

    if let Some(w) = args.workers {
        cfg.workers = w;
    }
    cfg.fail_fast = args.fail_fast;
    cfg.changed = args.changed;
    cfg.timeout_secs = args.timeout_secs;
    cfg.seed = args.seed;
    cfg.prewarm = args.prewarm;
    cfg.tag = args.tag;
    cfg.exclude_tag = args.exclude_tag;
    cfg.exec = args.exec.split_whitespace().map(String::from).collect();
    cfg.extra_env = args.envs.iter().filter_map(|s| config::parse_env_var(s)).collect();
    cfg.worker_env = args.worker_envs.iter().filter_map(|s| config::parse_env_var(s)).collect();
    if let Some(td) = args.timings_db {
        cfg.timings_db_path = td;
    }
    if let Some(od) = args.output_dir {
        cfg.output_dir = od;
    }
    if let Some(secs) = args.max_batch_secs {
        cfg.max_batch_ms = secs.saturating_mul(1000);
    }
    if let Some(n) = args.max_batch_files {
        cfg.max_batch_files = n;
    }

    eprintln!("╔══════════════════════════════════════════════════════════════════╗");
    eprintln!("║  Volley — self-optimizing parallel test runner                   ║");
    eprintln!("╚══════════════════════════════════════════════════════════════════╝");
    eprintln!("[config] repo_root: {}", cfg.repo_root.display());
    eprintln!("[config] workers: {}", cfg.workers);
    eprintln!("[config] exec: {}", cfg.exec.join(" "));
    eprintln!("[config] tag: {:?}, exclude_tag: {:?}", cfg.tag, cfg.exclude_tag);
    eprintln!("[config] timings_db: {}", cfg.timings_db_path.display());
    eprintln!("[config] output_dir: {}", cfg.output_dir.display());
    eprintln!("[config] max_batch: {:.0}s / {} files", cfg.max_batch_ms as f64 / 1000.0, cfg.max_batch_files);

    cfg.ensure_output_dir().unwrap_or_else(|e| {
        eprintln!("[error] Cannot create output dir: {e}");
        std::process::exit(1);
    });

    eprintln!("\n[phase 1] Discovering spec files...");
    let specs = if cfg.changed {
        eprintln!("[discovery] --changed: only specs touched vs {}", args.base_ref);
        discovery::discover_changed(&cfg.repo_root, &args.base_ref)
    } else {
        discovery::discover_all(&cfg.repo_root)
    };
    let specs = if let Some(ref prefix) = args.path {
        let filtered: Vec<_> = specs.into_iter().filter(|s| s.relative_path.starts_with(prefix.as_str())).collect();
        eprintln!("[discovery] --path '{prefix}': {} files match", filtered.len());
        filtered
    } else {
        specs
    };
    eprintln!("[discovery] Found {} spec files", specs.len());
    if specs.is_empty() {
        eprintln!("[runner] No spec files to run. Exiting.");
        return 0;
    }

    eprintln!("\n[phase 2] Loading timing cache and partitioning...");
    let cache = cache::TimingCache::load(&cfg.timings_db_path);
    let batches = partitioner::build_batches(&specs, &cache, cfg.max_batch_ms, cfg.max_batch_files);
    partitioner::print_batches(&batches);

    if args.dry_run {
        eprintln!("\n[runner] --dry-run: stopping after partition (no tests run).");
        return 0;
    }

    let run_spec = RunSpec {
        exec: cfg.exec.clone(),
        seed: cfg.seed,
        timeout_secs: cfg.timeout_secs,
        tag: cfg.tag.clone(),
        exclude_tag: cfg.exclude_tag.clone(),
        extra_env: cfg.extra_env.clone(),
        worker_env: cfg.worker_env.clone(),
    };

    if cfg.prewarm {
        if let Some(sample) = specs.first() {
            worker::prewarm(&sample.path, &run_spec);
        }
    }

    eprintln!("\n[phase 3] Running {} workers, {} batches...", cfg.workers, batches.len());
    let worker_results = worker::run_workers(batches, cfg.workers, &cfg.output_dir, &run_spec);

    eprintln!("\n[phase 4] Aggregating results...");
    let run_id = format!("{}-{}", chrono_now(), cfg.repo_root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
    let git_sha = aggregator::get_git_sha(&cfg.repo_root);
    let (exit_code, _timings) = aggregator::aggregate_results(&worker_results, &cfg.output_dir, &run_id, &git_sha);

    eprintln!("\n[runner] Total wall time: {:.1}s, exit code: {}", start.elapsed().as_secs_f64(), exit_code);
    exit_code
}

fn chrono_now() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{}", now.as_secs())
}
