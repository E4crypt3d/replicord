# Unsafe code audit

Status: 2026-12-08. Scope: the five Replicord crates in this workspace, their
FFI boundary through rusqlite, and development examples.

## Result

```text
$ grep -rn "unsafe" crates/ --include='*.rs'
crates/replicord/examples/alloc_profile.rs: ... counting global allocator ...
```

There are **zero** `unsafe` blocks in the library crates:

- `replicord`
- `replicord-core`
- `replicord-sqlite`
- `replicord-transport`
- `replicord-testing`

Every library crate root now carries `#![forbid(unsafe_code)]`, so adding one
fails compilation.

The only unsafe in the workspace is the development-only example
`crates/replicord/examples/alloc_profile.rs`. It installs a counting global
allocator:

| Item | Safety argument |
|---|---|
| `unsafe impl GlobalAlloc for Counting` | Every method forwards its arguments unchanged to `System`; only relaxed atomic counters are updated. |
| `alloc` | `Layout` is passed through unchanged. |
| `dealloc` | The pointer and layout are those returned by `System.alloc`. |
| `realloc` | The pointer, old layout, and new size are passed through unchanged. |

The example is not part of the library surface and is not used by tests. It does
not change allocator behavior.

## FFI boundary

SQLite is reached exclusively through `rusqlite`'s safe API. The only calls from
SQLite back into Rust are scalar functions registered with
`Connection::create_scalar_function`:

- `replicord_capture_enabled()` returns an `i64` from an `AtomicBool`.
- `replicord_encode_value()` and `replicord_encode_row()` read `ValueRef`s and
  return encoded bytes or a typed error.

These closures do not use raw pointers, do not retain borrowed data, and return
`rusqlite::Error` instead of panicking. Panicking across an FFI frame is not
permitted; the encoding helpers return `Result` and the capture trigger propagates
the error as a failed SQL statement, which rolls back the business write.

`rusqlite`, `libsqlite3-sys`, `rustls`, `ring`, and `rustls-native-certs`
contain unsafe and FFI internally. They are mature dependencies and are not
modified. They are outside this audit except for the contract we rely on:
`Connection` is `Send`, not `Sync`, and the callback ABI is handled by
`rusqlite`.

## Sanitizers, Miri, and concurrency tools

| Tool | Availability | Result / limitation |
|---|---|---|
| `cargo clippy -D warnings` | installed | clean |
| `cargo miri` | installed; needs nightly | SQLite FFI is not supported by Miri (foreign functions); only `replicord-core` is a candidate |
| AddressSanitizer / ThreadSanitizer | no nightly toolchain; not run | not measured |
| Loom | not applicable | no custom synchronization primitive and no shared mutable state |
| `cargo-geiger` | not installed | unsafe count verified by grep and `forbid` |
| `cargo-audit` | not installed | dependency advisories not checked here |
| Valgrind / heaptrack / DHAT | not installed | allocation counts measured with a counting allocator instead |

Miri status: `cargo +nightly miri test -p replicord-core --lib` passes 19 tests
on nightly 1.102.0 (2026-12-06). `replicord-core` has no FFI, so this is
evidence for the wire/state-machine code only. It is not
evidence for the SQLite integration. The Miri issue
[rust-lang/miri#4647](https://github.com/rust-lang/miri/issues/4647) documents
that memory allocated by native code cannot be fully checked from Rust; SQLite
returns pointers into its own memory, so a native run is required.

## Soundness conclusions

- Safe Rust is used throughout the library. No `Send`/`Sync` implementation is
  written by hand; no `transmute`; no raw pointers; no unchecked indexing on
  peer input.
- Frame decoding uses `get`, length checks, and `try_from`; the one place where
  indexing is direct is guarded by a length check and is not reachable from a
  short frame.
- Transaction and capture-flag cleanup use `Drop`, so an unwind rolls back and
  restores capture.
- The remaining soundness dependency is the correctness of `rusqlite` and
  SQLite, which is outside this codebase.

## Required follow-up

1. (Completed) `cargo miri test -p replicord-core --lib`: 19 passed.
2. Add `cargo-audit` or `cargo-deny advisories` to CI.
3. Run ASan on a nightly build of the SQLite tests where the toolchain permits.
4. Fuzz `Message::decode` with `cargo-fuzz` in addition to the proptest corpus.
5. Keep `#![forbid(unsafe_code)]` on every library crate; any exception needs a
   documented safety argument and a separate review.
