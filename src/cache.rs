use rusqlite::Connection;
use std::collections::HashMap;
use std::path::Path;

pub struct TimingCache {
    /// spec file relative path -> rolling-average duration in ms.
    pub timings: HashMap<String, u64>,
    pub median_ms_per_line: f64,
}

impl TimingCache {
    pub fn load(db_path: &Path) -> Self {
        let conn = match Connection::open(db_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[cache] No timing database at {}: {e}", db_path.display());
                return Self::empty();
            }
        };

        ensure_schema(&conn);

        let mut timings = HashMap::new();
        let mut stmt = match conn.prepare("SELECT spec_file, duration_ms FROM spec_timings") {
            Ok(s) => s,
            Err(_) => return Self::empty(),
        };
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        });
        if let Ok(rows) = rows {
            for row in rows.flatten() {
                // Normalize legacy keys that may carry a "./" prefix so lookups
                // (which use repo-relative paths without "./") match.
                let key = row.0.trim_start_matches("./").to_string();
                timings.insert(key, row.1 as u64);
            }
        }

        let median_ms_per_line: f64 = conn
            .query_row(
                "SELECT value FROM cache_stats WHERE key = 'median_ms_per_line'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(8.0);

        let count = timings.len();
        eprintln!("[cache] Loaded {count} timing entries, median_ms_per_line={median_ms_per_line:.2}");

        Self {
            timings,
            median_ms_per_line,
        }
    }

    pub fn empty() -> Self {
        Self {
            timings: HashMap::new(),
            median_ms_per_line: 8.0,
        }
    }

    pub fn estimate_ms(&self, relative_path: &str, line_count: usize) -> u64 {
        let key = relative_path.trim_start_matches("./");
        if let Some(&duration_ms) = self.timings.get(key) {
            return duration_ms;
        }
        (line_count as f64 * self.median_ms_per_line) as u64
    }
}

pub fn ensure_schema(conn: &Connection) {
    let _ = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS spec_timings (
            spec_file     TEXT NOT NULL,
            file_blob     TEXT NOT NULL,
            duration_ms   INTEGER NOT NULL,
            example_count INTEGER DEFAULT 0,
            pass_count    INTEGER DEFAULT 0,
            fail_count    INTEGER DEFAULT 0,
            sample_count  INTEGER DEFAULT 0,
            last_run_at   TEXT NOT NULL,
            PRIMARY KEY (spec_file, file_blob)
        );
        CREATE INDEX IF NOT EXISTS idx_spec_file ON spec_timings(spec_file);
        CREATE TABLE IF NOT EXISTS spec_history (
            spec_file    TEXT NOT NULL,
            duration_ms  INTEGER NOT NULL,
            run_at       TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_history_file ON spec_history(spec_file, run_at);
        CREATE TABLE IF NOT EXISTS cache_stats (
            key   TEXT PRIMARY KEY,
            value REAL NOT NULL
        );",
    );
}

pub fn init_db(db_path: &Path) {
    if let Some(parent) = db_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = match Connection::open(db_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[cache] Failed to create {}: {e}", db_path.display());
            return;
        }
    };
    ensure_schema(&conn);
    let _: rusqlite::Result<usize> = conn.execute(
        "INSERT OR IGNORE INTO cache_stats (key, value) VALUES ('median_ms_per_line', 8.0)",
        [],
    );
    eprintln!("[cache] Initialized timing database at {}", db_path.display());
}
