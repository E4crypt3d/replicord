//! Count allocations on the capture, export, and apply paths.
//!
//! Run with: `cargo run --release --example alloc_profile`
//!
//! Counts are process-wide and include SQLite's own allocations through
//! rusqlite. They are a regression signal, not a precise per-path attribution.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use replicord::{PeerId, Replica, ReplicaConfig, VersionVector};

struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards every call to the system allocator unchanged; only counters
// are updated. The counters are process-global and use relaxed atomics.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: `layout` is forwarded unchanged to the system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the pointer and layout came from `System.alloc`.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(new_size, Ordering::Relaxed);
        // SAFETY: the pointer, layout and new size are forwarded unchanged.
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn snapshot() -> (usize, usize) {
    (
        ALLOCATIONS.load(Ordering::Relaxed),
        BYTES.load(Ordering::Relaxed),
    )
}

fn report(label: &str, before: (usize, usize), operations: usize) {
    let after = snapshot();
    let allocations = after.0 - before.0;
    let bytes = after.1 - before.1;
    println!(
        "{label}: {allocations} allocations, {bytes} bytes, {:.1} allocations/op, {:.0} bytes/op",
        allocations as f64 / operations as f64,
        bytes as f64 / operations as f64
    );
}

fn rss_kib() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(value) = line.strip_prefix("VmRSS:") {
            return value.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

fn open(id: u8) -> Replica {
    let mut replica =
        Replica::open_in_memory(ReplicaConfig::new(PeerId::from_bytes([id; 32]))).expect("open");
    replica
        .connection()
        .execute_batch(
            "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL, payload BLOB)",
        )
        .expect("schema");
    replica.register_table("notes").expect("register");
    replica
}

fn main() {
    const ROWS: usize = 10_000;
    let source = open(1);
    let target = open(2);

    let before = snapshot();
    source.connection().execute_batch("BEGIN").expect("begin");
    for id in 0..ROWS {
        source
            .connection()
            .execute(
                "INSERT INTO notes (id, body, payload) VALUES (?1, ?2, ?3)",
                rusqlite::params![id as i64, "body text", vec![7u8; 64]],
            )
            .expect("insert");
    }
    source.connection().execute_batch("COMMIT").expect("commit");
    report("capture 10k rows", before, ROWS);

    let before = snapshot();
    let ops = source
        .ops_after(&VersionVector::new(), ROWS, usize::MAX)
        .expect("export");
    report("export 10k ops", before, ops.len());

    let before = snapshot();
    for batch in ops.chunks(512) {
        target.apply_ops(batch).expect("apply");
    }
    report("apply 10k ops", before, ops.len());

    if let Some(kib) = rss_kib() {
        println!("resident set after the run: {kib} KiB");
    }
    let retained: i64 = target
        .connection()
        .query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
        .expect("count");
    assert_eq!(retained as usize, ROWS);
}
