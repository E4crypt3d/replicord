//! Measures how a parked backlog affects unrelated batches, parking chunks,
//! and the final unblock. Operations 2..=N of one origin are parked (their
//! predecessor chain cannot be satisfied), batches from another origin are
//! timed, then operation 1 arrives and the backlog drains.
use std::time::Instant;

use replicord::{Op, PeerId, Replica, ReplicaConfig, TablePolicy, VersionVector};

fn peer(byte: u8) -> PeerId {
    PeerId::from_bytes([byte; 32])
}

const SCHEMA: &str = r#"
CREATE TABLE notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL,
    done INTEGER NOT NULL DEFAULT 0
);
"#;

const CHUNK: usize = 512;
const UNRELATED_BATCHES: usize = 10;

fn new_replica(byte: u8) -> Replica {
    let mut r = Replica::open_in_memory(ReplicaConfig::new(peer(byte))).expect("open");
    r.connection().execute_batch(SCHEMA).expect("schema");
    r.register_table_with_policy("notes", TablePolicy::report_only())
        .expect("register");
    r
}

fn make_ops(byte: u8, id_offset: i64, n: usize, prefix: &str) -> Vec<Op> {
    let src = new_replica(byte);
    let conn = src.connection();
    conn.execute_batch("BEGIN").expect("begin");
    {
        let mut stmt = conn
            .prepare("INSERT INTO notes(id, body) VALUES (?1, ?2)")
            .expect("prepare");
        for i in 0..n {
            let id = id_offset + i as i64 + 1;
            stmt.execute(rusqlite::params![id, format!("{prefix}{id}")])
                .expect("insert");
        }
    }
    conn.execute_batch("COMMIT").expect("commit");
    let ops = src
        .ops_after(&VersionVector::new(), n + 16, usize::MAX)
        .expect("ops_after");
    assert_eq!(ops.len(), n, "export len for peer {byte}");
    let origin = peer(byte);
    for (i, op) in ops.iter().enumerate() {
        let counter = i as u64 + 1;
        assert_eq!(op.id.origin, origin);
        assert_eq!(op.id.counter, counter);
        if counter == 1 {
            assert!(op.deps.is_empty(), "first op must have no deps");
        } else {
            assert_eq!(op.deps.len(), 1);
            assert_eq!(op.deps.get(&origin), counter - 1);
        }
    }
    ops
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).expect("times are finite"));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn run_scenario(label: &str, rep: usize, r_ops: Option<&[Op]>, u_ops: &[Op]) -> Vec<f64> {
    let target = new_replica(9);
    let mut n_parked_expected = 0usize;

    if let Some(ops) = r_ops.filter(|ops| ops.len() > 1) {
        let park_start = Instant::now();
        let mut buffered_total = 0usize;
        let mut chunk_times: Vec<f64> = Vec::new();
        for chunk in ops[1..].chunks(CHUNK) {
            let t = Instant::now();
            let report = target.apply_ops(chunk).expect("park apply");
            chunk_times.push(t.elapsed().as_secs_f64() * 1e3);
            buffered_total += report.buffered;
            assert_eq!(report.applied, 0, "parking applied something: {report:?}");
            assert_eq!(report.drained, 0, "parking drained something: {report:?}");
        }
        let pending = target.pending_count().expect("pending_count");
        println!(
            "PARK label={label} rep={rep} ops={} buffered_total={buffered_total} pending_after={pending} total_ms={:.1} chunks={} first_chunk_ms={:.2} last_chunk_ms={:.2}",
            ops.len(),
            park_start.elapsed().as_secs_f64() * 1e3,
            chunk_times.len(),
            chunk_times.first().copied().unwrap_or(0.0),
            chunk_times.last().copied().unwrap_or(0.0),
        );
        assert_eq!(pending, ops.len() - 1);
        assert_eq!(buffered_total, ops.len() - 1);
        n_parked_expected = ops.len() - 1;
    }

    let mut times: Vec<f64> = Vec::new();
    for b in 0..UNRELATED_BATCHES {
        let chunk = &u_ops[b * CHUNK..(b + 1) * CHUNK];
        let t = Instant::now();
        let report = target.apply_ops(chunk).expect("unrelated apply");
        let ms = t.elapsed().as_secs_f64() * 1e3;
        times.push(ms);
        let pending = target.pending_count().expect("pending");
        println!(
            "UNRELATED label={label} rep={rep} batch={b} ms={ms:.3} applied={} buffered={} drained={} duplicates={} conflicts={} pending_after={pending} parked_expected={n_parked_expected}",
            report.applied, report.buffered, report.drained, report.duplicates, report.conflicts
        );
        assert_eq!(
            report.applied, CHUNK,
            "unrelated batch not fully applied: {report:?}"
        );
        assert_eq!(
            report.drained, 0,
            "unrelated batch drained parked ops: {report:?}"
        );
        assert_eq!(
            pending, n_parked_expected,
            "pending changed during unrelated"
        );
    }

    if let Some(ops) = r_ops.filter(|ops| ops.len() > 1) {
        let t = Instant::now();
        let report = target.apply_ops(&ops[..1]).expect("unblock apply");
        let ms = t.elapsed().as_secs_f64() * 1e3;
        let pending = target.pending_count().expect("pending");
        let rows: i64 = target
            .connection()
            .query_row("SELECT count(*) FROM notes", [], |r| r.get(0))
            .expect("row count");
        println!(
            "UNBLOCK label={label} rep={rep} ms={ms:.3} applied={} drained={} buffered={} duplicates={} pending_after={pending} rows={rows} expected_rows={}",
            report.applied,
            report.drained,
            report.buffered,
            report.duplicates,
            ops.len() + UNRELATED_BATCHES * CHUNK
        );
        assert_eq!(
            report.applied,
            ops.len(),
            "applied includes drained: {report:?}"
        );
        assert_eq!(report.drained, ops.len() - 1);
        assert_eq!(pending, 0);
        assert_eq!(rows as usize, ops.len() + UNRELATED_BATCHES * CHUNK);
    }
    times
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let get = |flag: &str, default: usize| -> usize {
        args.windows(2)
            .find(|w| w[0] == flag)
            .and_then(|w| w[1].parse().ok())
            .unwrap_or(default)
    };
    let reps = get("--reps", 3);
    let large = get("--large", 20_000);
    let small = get("--small", 100);
    let unrelated_n = get("--unrelated", UNRELATED_BATCHES * CHUNK);
    println!(
        "CONFIG reps={reps} large={large} small={small} unrelated={unrelated_n} chunk={CHUNK} batches={}",
        unrelated_n / CHUNK
    );

    let t_setup = Instant::now();
    let u_ops = make_ops(3, 1_000_000, unrelated_n, "u");
    let r_small = make_ops(1, 0, small, "r");
    let r_large = make_ops(1, 0, large, "r");
    println!("SETUP_OPS_MS={:.1}", t_setup.elapsed().as_secs_f64() * 1e3);

    let scenarios: [(&str, Option<&Vec<Op>>); 3] = [
        ("control-N0", None),
        ("B-N100", Some(&r_small)),
        ("A-N20000", Some(&r_large)),
    ];
    let mut medians: Vec<f64> = Vec::new();
    for (label, r) in scenarios {
        let mut all_times: Vec<f64> = Vec::new();
        let mut per_batch_med: Vec<f64> = Vec::new();
        for rep in 0..reps {
            let times = run_scenario(label, rep, r.map(|v| v.as_slice()), &u_ops);
            if !times.is_empty() {
                per_batch_med.push(median(times.clone()));
                all_times.extend(times);
            }
        }
        if !all_times.is_empty() {
            all_times.sort_by(|a, b| a.partial_cmp(b).expect("times are finite"));
            let med = median(all_times.clone());
            medians.push(med);
            println!(
                "SUMMARY label={label} reps_done={} batches={} median_all_ms={med:.3} min_ms={:.3} max_ms={:.3} mean_ms={:.3} per_batch_ms={:.4} median_of_per_batch_medians_ms={:.3}",
                per_batch_med.len(),
                all_times.len(),
                all_times.first().expect("times"),
                all_times.last().expect("times"),
                all_times.iter().sum::<f64>() / all_times.len() as f64,
                med / CHUNK as f64,
                median(per_batch_med),
            );
        }
    }
    if medians.len() == 3 {
        println!(
            "RATIOS B_over_control={:.2} A_over_control={:.2}",
            medians[1] / medians[0],
            medians[2] / medians[0]
        );
    }
    println!("DONE");
}
