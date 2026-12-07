# Rust engineering standards

Status: adopted 2026-12-08. This document states the rules the codebase is
held to, the sources they come from, and where the code currently deviates.

## Sources

Primary, retrieved 2026-12-08:

- [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/) and its
  [checklist](https://rust-lang.github.io/api-guidelines/checklist.html).
- [Microsoft Pragmatic Rust Guidelines](https://microsoft.github.io/rust-guidelines/),
  version 2026.6.
- [The Rustonomicon](https://doc.rust-lang.org/nomicon/) and
  [the Rust Reference: behavior considered undefined](https://doc.rust-lang.org/reference/behavior-considered-undefined.html).
- [The Rust Performance Book](https://nnethercote.github.io/perf-book/),
  especially profiling, heap allocations, and type sizes.
- [Rust standard library documentation](https://doc.rust-lang.org/std/) for
  `Send`, `Sync`, `Read`, `Write`, `BTreeMap`, and allocation APIs.
- [SQLite documentation](https://sqlite.org/docs.html) for transactions,
  triggers, WAL, and `PRAGMA` behavior.
- [Miri README](https://github.com/rust-lang/miri) and the open FFI limitations
  ([miri#4647](https://github.com/rust-lang/miri/issues/4647)).

## Toolchain and compatibility

- MSRV is 1.89 for the core and SQLite crates, 1.91 only if an optional Iroh
  transport is ever enabled. Verified with `cargo +1.89.0 test --workspace
  --all-features`.
- Development is on current stable (1.99.1 observed 2026-12-08). CI must test
  current stable and the declared MSRV; older stable releases are added when
  their dependency MSRVs allow.
- Edition 2021. No nightly-only language features.
- SQLite: bundled 3.54.1 by default, system SQLite 3.45.3 or newer with
  `--no-default-features`. The runtime guard rejects older system libraries.

## Lints

Every crate root carries:

```rust
#![warn(missing_docs)]
#![forbid(unsafe_code)]
```

`#![forbid(unsafe_code)]` applies to our crates only. Dependencies
(`libsqlite3-sys`, `rusqlite`, `ring`, `rustls`) necessarily contain unsafe and
FFI; they are not modified.

The gate is:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo doc --workspace --no-deps --all-features
```

## API design

- Public functions take the narrowest useful type. Query parameters are
  borrowed (`&SqlValue`) rather than cloned into owned values.
- Errors are typed enums with `thiserror`; no stringly-typed failure paths.
  `Error` and the SQLite error type implement `std::error::Error`, `Send`,
  `Sync`, and `'static`.
- Public handles implement `Debug` without exposing keys, rows, or peer
  material. `Replica` prints its peer id and registered table names only.
- Report types and destructive maintenance calls are `#[must_use]` where
  ignoring them would hide work (`PruneReport`). Informational reports
  (`ApplyReport`, `SyncReport`) are not, so tests and callers can ignore them.
- `Send`/`Sync` assumptions are asserted at compile time in
  `crates/replicord/tests/api_contract.rs`. `Replica` is `Send` but not `Sync`,
  matching `rusqlite::Connection`.
- No public API takes `&mut self` for a read-only operation. `apply_ops`,
  `ops_after`, `conflicts`, and `summary` take `&self`; `unregister_table`
  takes `&mut self` because it changes the registered schema contract.

## Ownership and lifetimes

- The core state machine owns no I/O and borrows the store and stream for the
  duration of one session. No `Arc<Mutex<...>>` appears in the core.
- `Replica` owns one SQLite connection. It is intentionally not `Sync`: a single
  connection is not a concurrency strategy.
- Resolver contexts borrow the local and remote values. Resolvers return owned
  values only when they choose a replacement.
- Wire messages are decoded into owned values at the trust boundary; no borrowed
  data from a peer buffer survives the call.

## Concurrency

- The sync driver is blocking. There is no async runtime, executor, or hidden
  thread in the library. Callers run sessions on their own threads.
- One replica connection handles one session at a time. Concurrent sessions on
  the same connection are not supported; the `BEGIN IMMEDIATE` apply
  transaction and nested-transaction rejection fail loudly.
- The capture flag is an `AtomicBool` shared with SQLite user functions. Its
  ordering is `SeqCst`; the transition is per connection, and a stale value
  could suppress capture, so relaxed ordering is not worth the risk.
- No lock-free algorithms are used. Loom is not applicable to the current code
  because there is no custom synchronization primitive and no concurrent shared
  mutable state.

## Panic policy

- Library code must not panic on peer-controlled input. Frame decoding uses
  checked slices (`get`), length checks before allocation, and typed errors.
- A panic in a custom conflict resolver must not unwind through SQLite. The
  resolver call is being wrapped so a panic becomes a typed error and the apply
  transaction rolls back (tracked in `EDGE_CASE_CATALOG.md`, `RES-09`).
- Capture user functions return `rusqlite::Error` rather than panicking.
  Panicking across the SQLite C frame is not permitted.
- `ImmediateTx` and `CaptureOff` restore state in `Drop`, so an unwind out of
  apply leaves no open transaction and no disabled capture flag.
- `panic = "abort"` is not tested; applications that choose it lose the rollback
  guarantee only for process-level aborts, where the OS closes the database and
  SQLite's journal recovery applies.

## Memory

- Every peer-controlled collection has a bound: frame size, operation count,
  dependency count, summary entries, pending count and bytes, remembered peers,
  identifier length, row size, and value size.
- Export stops at a byte budget so a batch of large blobs cannot be materialized
  in full before encoding.
- Log and conflict growth are explicit. Pruning is opt-in and peer-aware;
  conflicts have paging and explicit dismissal.
- No custom allocator is used. Allocation counts are measured with a counting
  global allocator in `crates/replicord/examples/alloc_profile.rs`; results are
  in `MEMORY_AND_ALLOCATION_REPORT.md`.

## Unsafe and FFI

- Zero `unsafe` blocks in `replicord`, `replicord-core`, `replicord-sqlite`,
  `replicord-transport`, and `replicord-testing`. The only unsafe is in the
  development-only allocation profiler example, documented in
  `UNSAFE_CODE_AUDIT.md`.
- SQLite is reached through `rusqlite`'s safe API. Callback closures passed to
  `create_scalar_function` return `Result`; they do not use raw pointers.
- Miri cannot execute the SQLite FFI path (Miri does not support arbitrary
  foreign functions; see miri#4647). `cargo +nightly miri test -p
  replicord-core --lib` passes 19 tests; the SQLite integration is not covered
  by Miri, and that limitation is recorded rather than hidden.

## Documentation

- Every public item has rustdoc with its contract, errors, and invariants.
- Guides describe behavior, not aspirations. Planned work is marked as planned.
- Benchmarks state hardware, command, workload, and observed variance.
- A behavior change updates code, docs, changelog, and tests in the same commit.
