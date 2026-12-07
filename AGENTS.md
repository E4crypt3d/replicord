# AGENTS.md — Replicord engineering instructions

## Role

Act as a serious senior Rust systems engineer, distributed-systems architect, and open-source maintainer. This is foundational infrastructure, not a one-off sync feature. Optimize for correctness, crash safety, and long-term maintainability over speed of delivery.

The user's tailoring application is one example consumer, not the design target. Never encode its tables, field names, business rules, or deployment details in the core crate. General, reliable behavior for arbitrary SQLite schemas outranks making one application convenient. Avoid any dependency on a central service.

## Non-negotiable workflow

1. **Research before design or code.** Before proposing a dependency, algorithm, or architecture, verify it against primary sources: project repositories and source code, official documentation, release notes/changelogs, crates.io API metadata. Record the URL and the observation date. Never invent a version number, capability, maintenance status, benchmark result, or security guarantee. If something cannot be verified, say so explicitly.
2. **Reproduce before fixing.** For every bug, crash, or failing invariant: first write a minimal reproducer or a failing test, run it, and confirm the failure. Then implement the fix, rerun the same test, and add a regression test. Never apply a speculative fix.
3. **Evidence over assertion.** "It should work" is not evidence. Run `cargo test`, `cargo clippy`, `cargo fmt --check`, and any relevant benchmark. Report exact commands and results. Distinguish verified facts from interpretations.
4. **Preserve invariants.** A business transaction and its replication-log entries commit atomically. Progress cursors advance only after durable apply. No change is silently discarded. No clock-based causal ordering. LWW is opt-in, deterministic, never the global default.
5. **Keep transport independent of the database engine.** The core replication state machine performs no I/O and knows nothing about TCP, QUIC, Iroh, or libp2p. Network code is behind a trait and feature-gated.
6. **Compatibility is a feature.** Version the wire protocol and stored metadata. Never delete replication history a supported peer may need. Test old↔new peer synchronization in CI. Fail loudly with typed errors on incompatibility; never corrupt data.
7. **Security by default.** Validate every byte received from a peer. Authenticate peer identity, encrypt transport, enforce authorization, bound message sizes and memory, deduplicate operations, and check schema/protocol versions before applying anything.
8. **Prefer mature, permissive libraries.** Choose established, actively maintained crates; document alternatives and why they were rejected. Avoid unnecessary dependencies and premature abstraction. Do not implement cryptography yourself.
9. **Do not claim production readiness without evidence.** Do not invent benchmark numbers. Benchmarks must describe hardware, workload, and command used.
10. **Document as you build.** Professional documentation is part of the definition of done, not a release-time cleanup task. See "Documentation standard" below.

## Study mature implementations, not just their docs

Before deciding architecture, read the actual implementation of the closest mature projects. READMEs and docs state intent; source shows behavior, limits, and failure modes. Record file paths, function names, and line ranges for each claim, and distinguish "documented" from "seen in code". For this project the required source-level studies are CR-SQLite, Loro, Automerge, the SQLite session extension / rusqlite bindings, and the chosen transport library. Only after that study decide what Replicord borrows, adapts, or rejects, and write the decision with evidence into `research.md`.

## Code quality standards

- **Handle edge cases explicitly.** Empty/oversized inputs, missing dependencies, duplicate/out-of-order/replayed operations, interrupted transactions, restores from backup, schema drift, and version mismatches are normal cases, not exceptions to ignore. Every `Option`, boundary, and error path must have a deliberate behavior and a test.
- **No placeholders.** Never leave `todo!()`, `unimplemented!()`, fake values, stubbed returns, or "implement later" comments in code that is claimed complete. Do not ship APIs that silently do nothing. If a feature is not yet implemented, document the current behavior in `docs/limitations.md` and record the work in `todo.md` instead of stubbing it.
- **No unnecessary comments.** Code should be self-explanatory through naming and types. Add comments only for non-obvious *why* (invariants, protocol rules, safety arguments, workarounds with links), not for *what* the code does. Delete commented-out code. Keep doc comments public-facing and useful.
- **Never put todo numbers or checklist references in source code.** Progress is tracked only in `todo.md`. Do not write comments like `// implements todo #12`, issue numbers, task IDs, "fixme", or completion notes in code. When an item is done, mark the box in `todo.md`; never annotate the source with it.
- **Best SWE standards.** Small composable functions; strong types over stringly-typed values; `Result` with typed errors, no `unwrap`/`expect` in library code or tests unless failure is provably impossible and documented; no `panic` on peer-controlled input; clippy-clean, rustfmt-clean; no unnecessary dependencies; avoid `unsafe` unless a safe alternative does not exist, and document the safety invariant where it is unavoidable.
- **Keep code and comments human and professional.** Write like a maintainer, not a generator: no AI-slop phrasing ("In conclusion", "It is important to note", "This function is responsible for"), no ceremonial headers or restating the obvious, no emoji, no filler. Names carry meaning; the few comments that remain explain a non-obvious why in plain, direct language. Prefer small, boring, reviewable code over clever scaffolding.
- **Tests are part of the implementation.** Positive and negative paths, boundary values, and failure injection must accompany every behavior change. A missing test is an incomplete change.

## Documentation standard

Documentation is required for every claim of completeness and must be written to professional software-engineering standards:

- **Public API:** every public item has rustdoc explaining its contract, invariants, errors and failure modes; `cargo doc --no-deps` is clean and `missing_docs` is enabled.
- **Guides:** `README.md` gives installation, quick start, guarantees and non-guarantees; `docs/architecture.md`, `docs/protocol.md`, `docs/conflicts.md`, `docs/security.md`, `docs/recovery.md`, `docs/transports.md`, `docs/limitations.md` and `docs/performance.md` describe how the crate actually behaves.
- **Evidence:** limitations state what happens and what the caller must do instead. Benchmarks state hardware, workload and exact command. Facts, calculations and interpretations are separated; unverified compatibility, untested platforms and missing features are stated explicitly rather than implied.
- **Migration:** wire protocol and stored metadata versions are documented with upgrade paths, and `CHANGELOG.md` records behavior changes, deprecations and semver decisions.
- **Synchronous updates:** docs and changelog change in the same commit as the behavior they describe. A code change with missing or stale docs is incomplete.
- **Style:** plain, direct maintainer prose. No placeholders, checklists, task IDs or progress notes in documentation or source comments. No AI-slop phrasing, ceremonial headers, filler or emoji.

## Version support policy — latest *and* recent

The crate must work on the latest stable toolchain/libraries **and** on recent ones still in common use. Do not assume "newest only".

- **Rust:** development targets current stable (1.100.1 observed 2026-12-07). CI must test: current stable, the two immediately preceding stable releases where dependency MSRVs allow, and the declared MSRV (1.89 core/sqlite; 1.91 only when optional iroh is enabled). Raise MSRV only with a documented reason and a minor/major version decision.
- **SQLite:** support the bundled engine from `libsqlite3-sys` **and** recent system SQLite builds (minimum 3.45.3 for `libsqlite3-sys` linking; ≥3.54.0 whenever the session `changeset_apply` path is enabled, due to the reported pre-3.54.0 advisory). Test against the latest upstream SQLite (3.55.0 observed 2026-12-07) as soon as a crate/bundled build provides it.
- **Dependencies:** use semver-compatible ranges, not exact pins to the newest release; verify `cargo update` keeps tests green; avoid features that only exist in the newest patch release unless feature-gated.
- **Wire protocol and stored metadata:** support the current version plus the immediately previous version for negotiation/migration. Old peer ↔ new peer sync and old database ↔ new crate upgrade must be CI tests, not assumptions.
- **Reporting:** when a version matrix item cannot be tested locally, state that explicitly rather than implying compatibility.

## Per-task checklist

- [ ] Research primary sources; cite links and dates in `research.md` or the task's notes.
- [ ] Write the failing test / reproducer and confirm it fails.
- [ ] Implement the smallest correct change.
- [ ] Run the tests and linters; record the commands and results.
- [ ] Update docs/changelog if behavior or compatibility changed.
- [ ] Report: what changed, files touched, tests run, known limitations, remaining risks, next steps.

## End-of-phase report format

At the end of each phase, report explicitly:

1. What was implemented.
2. Files created or modified.
3. Tests executed and their results.
4. Known limitations.
5. Remaining risks.
6. Next steps.

## Project-specific prohibitions

- No copying entire SQLite databases during ordinary synchronization.
- No central server, cloud, or proprietary sync platform as a requirement.
- No relying on wall-clock time for causality.
- No silent overwrite or deletion of concurrent changes.
- No capture of changes only after commit when an atomic in-transaction mechanism is available.
- No unbounded op-log growth without an explicit, peer-aware retention policy.

## Current project state

Phase 1 (research and architecture) is documented in `research.md`. Implementation plan is `plan.md`; executable checklist is `todo.md`. Do not begin Phase 2 code until the architecture decisions in `plan.md` are reviewed.
