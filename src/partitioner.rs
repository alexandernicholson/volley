use crate::cache::TimingCache;
use crate::discovery::SpecFile;

/// A set of spec files run together in one runner process.
#[derive(Debug, Clone)]
pub struct Batch {
    pub id: usize,
    pub files: Vec<SpecFile>,
    pub est_ms: u64,
}

impl Batch {
    pub fn label(&self) -> String {
        format!("batch-{:03}", self.id)
    }
}

/// LPT bin-pack all specs into balanced batches, each bounded by `max_batch_ms`
/// and `max_batch_files`, so the work-stealing queue has many evenly-sized units
/// and no single batch becomes a straggler.
pub fn build_batches(
    specs: &[SpecFile],
    cache: &TimingCache,
    max_batch_ms: u64,
    max_batch_files: usize,
) -> Vec<Batch> {
    let mut weighted: Vec<(SpecFile, u64)> = specs
        .iter()
        .map(|f| (f.clone(), cache.estimate_ms(&f.relative_path, f.line_count)))
        .collect();
    if weighted.is_empty() {
        return Vec::new();
    }
    let total_ms: u64 = weighted.iter().map(|(_, e)| e).sum();
    let count = weighted.len();

    let bins_by_ms = if max_batch_ms == 0 {
        1
    } else {
        total_ms.div_ceil(max_batch_ms).max(1) as usize
    };
    let bins_by_files = if max_batch_files == 0 {
        1
    } else {
        count.div_ceil(max_batch_files)
    };
    let num_bins = bins_by_ms.max(bins_by_files).clamp(1, count);

    // LPT: heaviest first into the lightest bin.
    weighted.sort_by(|a, b| b.1.cmp(&a.1));
    let mut bin_files: Vec<Vec<SpecFile>> = vec![Vec::new(); num_bins];
    let mut bin_ms = vec![0u64; num_bins];
    for (f, est) in weighted {
        let i = bin_ms
            .iter()
            .enumerate()
            .min_by_key(|(_, &m)| m)
            .map(|(i, _)| i)
            .unwrap_or(0);
        bin_files[i].push(f);
        bin_ms[i] += est;
    }

    let mut batches: Vec<Batch> = bin_files
        .into_iter()
        .zip(bin_ms)
        .filter(|(files, _)| !files.is_empty())
        .enumerate()
        .map(|(id, (files, est_ms))| Batch {
            id: id + 1,
            files,
            est_ms,
        })
        .collect();
    // Heaviest first so workers pick up the long poles immediately (LPT scheduling).
    batches.sort_by(|a, b| b.est_ms.cmp(&a.est_ms));
    batches
}

pub fn print_batches(batches: &[Batch]) {
    let total_files: usize = batches.iter().map(|b| b.files.len()).sum();
    let total_ms: u64 = batches.iter().map(|b| b.est_ms).sum();
    eprintln!(
        "[partition] {} batches, {total_files} files, est {:.1}s sequential:",
        batches.len(),
        total_ms as f64 / 1000.0
    );
    for b in batches.iter().take(15) {
        eprintln!(
            "  {:<12} {} files, est {:.1}s",
            b.label(),
            b.files.len(),
            b.est_ms as f64 / 1000.0
        );
    }
    if batches.len() > 15 {
        eprintln!("  ... and {} more", batches.len() - 15);
    }
}
