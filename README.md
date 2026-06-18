# Volley

**A fast, self-optimizing parallel test runner for large RSpec suites.**

Volley discovers your specs, packs them into balanced batches using a committed
timing cache, and runs them across many worker processes with a work-stealing
queue — then merges the results into a single JUnit report. It is stack-agnostic:
Volley never assumes anything about your database or services. You tell it how to
run a batch (`--exec`) and how to isolate per-worker resources (`--worker-env`),
and it handles the parallelism.

```
volley run --workers 16 --worker-env 'TEST_DATABASE=myapp_test_{w}'
```

---

## Why

A big RSpec suite running serially is slow, and naive parallelism (splitting by
directory, or one job per package) leaves workers idle while one straggler batch
runs for 30 minutes. Volley addresses both:

- **Balanced batches.** Files are bin-packed by their *real measured duration*
  (LPT — longest-processing-time-first), so every batch is about the same size.
- **No stragglers.** Workers pull from a shared, heaviest-first queue. When a
  worker finishes, it grabs the next-heaviest remaining batch — so the slowest
  thing running at the end is always the shortest remaining work.
- **Self-optimizing.** Each run emits per-file timings; a `calc` step folds those
  into a committed cache so future partitions get steadily more accurate. New or
  changed files fall back to a line-count heuristic and never break the run.

## How it works

```
 discover ─▶ partition ─▶ run (work-stealing) ─▶ aggregate ─▶ timings.json
 *_spec.rb   LPT bin-pack   N worker processes     merge JUnit   (feeds `calc`)
             (timing cache) each pulls next batch   + summary
```

1. **Discover** — recursively finds every `*_spec.rb`, skipping vendor/tmp/
   fixtures/support/factories/etc.
2. **Partition** — reads the committed timing cache and LPT bin-packs all specs
   into batches bounded by `--max-batch-secs` and `--max-batch-files`. Unknown
   files use a `line_count × median_ms_per_line` cold-start estimate.
3. **Run** — spawns `--workers` processes sharing one heaviest-first queue. Each
   worker runs a batch via your `--exec` command with its own templated env, and
   pulls the next batch when done.
4. **Aggregate** — merges every worker's JUnit XML into `outputs/results.xml`,
   prints a pass/fail summary, and writes `outputs/timings.json` (the input to
   `calc`).

## Install

Requires a Rust toolchain. Build the static binary:

```bash
git clone https://github.com/alexandernicholson/volley
cd volley
cargo build --release
# binary at target/release/volley
```

Drop `target/release/volley` on your `PATH`, or copy it into your CI image.

## Usage

Run from your project root (the directory containing your `Gemfile`):

```bash
# Run the whole suite across CPU-count workers
volley run

# Isolate a per-worker database (the {w} placeholder becomes the worker index)
volley run --worker-env 'TEST_DATABASE=myapp_test_{w}'

# Use a custom runner command and a global env var
volley run --exec 'bundle exec rspec' --env 'RAILS_ENV=test'

# Only run specs changed vs a base branch
volley run --changed --base-ref origin/main

# Inspect the batching plan without running anything
volley run --dry-run

# Tag filtering (mirrors `rspec --tag`)
volley run --exclude-tag slow          # skip examples tagged :slow
volley run --tag integration           # only examples tagged :integration
```

### Per-worker isolation (`--worker-env`)

Parallel test processes must not share mutable state. Volley stays out of your
stack by letting *you* declare the per-worker variables; `{w}` is replaced with
the worker index (`0`, `1`, …):

```bash
# Each worker gets its own database / namespace / key prefix:
volley run \
  --worker-env 'TEST_DATABASE=myapp_test_{w}' \
  --worker-env 'CACHE_NAMESPACE=test_{w}'
```

Provision the actual backing services however you like (a CI service container,
`docker compose`, a local server) — Volley only needs the env that points each
worker at its own slice.

### Key flags

| Flag | Default | Description |
|------|---------|-------------|
| `--workers N` | CPU count | Parallel worker processes |
| `--exec "…"` | `bundle exec rspec` | Command used to run a batch of specs |
| `--worker-env K=V` | — | Per-worker env; `{w}` → worker index (repeatable) |
| `--env K=V` | — | Global env applied to every worker (repeatable) |
| `--tag T` / `--exclude-tag T` | — | Include/exclude examples by RSpec tag |
| `--max-batch-secs S` | `180` | Split a batch above this estimated duration |
| `--max-batch-files N` | `50` | Split a batch above this many files |
| `--changed` / `--base-ref` | `origin/main` | Run only specs changed vs a ref |
| `--path PREFIX` | — | Restrict to specs under a path prefix |
| `--timings-db PATH` | `.volley/timings.db` | Committed timing cache |
| `--output-dir PATH` | `outputs` | Where JUnit + timings.json are written |
| `--prewarm` | off | Boot the env once before workers (warms shared caches) |
| `--seed N` | random | RSpec seed |
| `--timeout-secs S` | `3600` | Per-batch timeout |

## The timing cache

Volley's partitioning is only as good as its timing data. The cache
(`.volley/timings.db`, a small committed SQLite file) is **read-only at run
time** — runs never write to it. Instead, a separate `calc` step folds the
`timings.json` artifacts emitted by recent runs into the cache:

```bash
# After collecting timings.json artifacts from CI runs into ./ingest/
volley calc --ingest './ingest/*.json' --days 7

# Optionally commit the refreshed cache (e.g. nightly on your main branch)
volley calc --ingest './ingest/*.json' --commit
```

`calc` takes a rolling average per file (rejecting outliers), prunes deleted
specs, and recomputes the cold-start constant. Committing the cache makes every
CI run partition from the same, reviewable snapshot.

## CI example

One job runs the whole suite in parallel. Provide your database/services as you
normally would, and isolate per worker with `--worker-env`:

```yaml
test:
  steps:
    - run: cargo build --release            # or use a prebuilt volley binary
    - run: |
        ./target/release/volley run \
          --worker-env 'TEST_DATABASE=myapp_test_{w}' \
          --output-dir outputs
    # publish outputs/results.xml (JUnit) and archive outputs/timings.json
```

Baking the `volley` binary and a committed `timings.db` into your CI image makes
this a single fast step instead of many manually-split jobs.

## Requirements

- A Rust toolchain to build (no runtime dependencies — single static-ish binary).
- A test command that accepts file paths and emits JUnit XML. Volley targets
  RSpec with the [`rspec_junit_formatter`](https://github.com/sj26/rspec_junit_formatter)
  gem (`--format RspecJunitFormatter --out …`), which it wires up automatically.
- `git` on `PATH` for `--changed` and for `calc --commit`.

## License

MIT — see [LICENSE](LICENSE).
