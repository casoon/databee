//! A large table is exported with bounded memory (see `DATABEE_TEST_PG_URL`).
//!
//! The test binary has a counting global allocator and holds this one test only, so the peak of
//! live heap bytes while the export runs is the memory of the export alone (Rust heap of this
//! process; the server and the kernel's socket buffers are not part of it). The table has
//! 300,000 rows of about 140 bytes in two formats, about 80 MB of output. A buffering export
//! would need at least that much; the bound below is 8 MiB, the measured peak is in the order
//! of a few hundred KiB.

#[path = "../../../tests/common/pg.rs"]
mod pg;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use databee_core::{ExportRequest, PullRequest, init, pull, run_export};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grow(by: usize) {
    let live = LIVE.fetch_add(by, Ordering::Relaxed) + by;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

// SAFETY: forwards every call to the system allocator and only counts the sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size >= layout.size() {
            grow(new_size - layout.size());
        } else {
            LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const ROWS: u64 = 300_000;
const LIMIT: usize = 8 * 1024 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_table_of_300k_rows_is_exported_with_bounded_memory() {
    let Some(db) = pg::TestDb::create("export_streaming").await else {
        return;
    };
    db.run_script(
        "CREATE TABLE big (id int PRIMARY KEY, payload text NOT NULL, at timestamptz NOT NULL);
         INSERT INTO big
         SELECT g, repeat(md5(g::text), 3) || ' ' || g, '2024-01-01 00:00:00+00'::timestamptz + g * interval '1 second'
         FROM generate_series(1, 300000) g;",
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let config = tmp.path().join("config");
    init(&dir, Some("big")).unwrap();
    pull(PullRequest {
        project_dir: &dir,
        config_dir: &config,
        connection: None,
        url: Some(&db.url),
        schemas: &[],
    })
    .await
    .unwrap();
    std::fs::create_dir_all(dir.join("exports")).unwrap();
    std::fs::write(
        dir.join("exports/big.toml"),
        "[[data]]\nentities = [\"public.big\"]\nformat = \"ndjson\"\n[[data]]\nentities = [\"public.big\"]\nformat = \"sql-insert\"\n",
    )
    .unwrap();

    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let report = run_export(ExportRequest {
        project_dir: &dir,
        config_dir: &config,
        profile: "big",
        connection: None,
        url: Some(&db.url),
        output: None,
        confined: false,
        strict: false,
        mask_key: None,
    })
    .await
    .unwrap();
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(baseline);

    assert!(report.written, "{:?}", report.diagnostics);
    let bytes: u64 = report.files.iter().map(|f| f.bytes).sum();
    assert!(report.files.iter().all(|f| f.rows == Some(ROWS)));
    assert!(bytes > 60_000_000, "the export is large: {bytes} bytes");
    eprintln!("export of {bytes} bytes: peak heap above baseline {peak} bytes");
    assert!(
        peak < LIMIT,
        "peak heap {peak} bytes for {bytes} bytes of output; limit {LIMIT}"
    );
}
