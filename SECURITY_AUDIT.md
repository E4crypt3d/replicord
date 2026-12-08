# Security audit

Status: 2026-12-08. This is an internal review, not an independent third-party
audit. Scope and residual risks are in `THREAT_MODEL.md`; unsafe code is covered
in `UNSAFE_CODE_AUDIT.md`.

## Method

1. Enumerated trust boundaries and assets (`THREAT_MODEL.md`).
2. Reviewed every peer-input path: frame decode, handshake, operation
   validation, SQLite registration, apply.
3. Reviewed SQL construction for identifier and literal injection.
4. Reviewed transport authentication and identity binding.
5. Attempted adversarial inputs with proptest and targeted tests.
6. Checked dependency licenses in CI; no local advisory scanner is installed.

## Findings

| ID | Finding | Severity | Status |
|---|---|---|---|
| S-01 | The envelope decoder accepted trailing bytes after a valid message | Low (ambiguity, smuggling surface) | Fixed; strict `take_from_bytes`, regression test |
| S-02 | A duplicate operation with an extreme Lamport advanced the local clock | High (persistent denial of local writes) | Fixed; only applied/logged ops advance the clock, regression test |
| S-03 | A panicking custom resolver unwound through apply | Medium (cleanup relied on unwinding; no typed error) | Fixed; `catch_unwind` → `ResolverPanicked`, rollback test |
| S-04 | WebSocket bearer token used a non-constant-time comparison | Low (timing) | Fixed; constant-time comparison |
| S-05 | Pending usage rescanned the table for every buffered op | Medium (quadratic CPU with a large queue) | Fixed; cached usage per transaction |
| S-06 | WebSocket handshake read one byte at a time with no explicit header cap beyond 16 KiB | Low | Bounded at 16 KiB; socket timeout applies |
| S-07 | A new operation can carry an extreme Lamport value | Medium (authorized peer influence) | Mitigated: the clock saturates instead of failing local writes; ties remain deterministic, but the peer can win LWW ties. Recorded as R-01. |
| S-08 | A peer can lie about its acknowledged prefix and influence pruning | Medium | Accepted for authenticated peers; explicit operator action required. R-02. |
| S-09 | Public-CA TLS has no pinned replica identity | Medium | By design; documented, requires edge policy or bearer token |
| S-10 | Non-binary primary-key collation can split row identity | Medium (silent duplicate rows) | Fixed; rejected at registration, regression test |
| S-11 | No rate limiting for an authenticated peer | Low | Bounds limit per message; log growth is operator-controlled |
| S-12 | No at-rest encryption | Medium | Out of scope; documented |
| S-13 | Dependency advisories | Unknown | `cargo deny check advisories bans licenses sources` passed locally; CI runs it |
| S-14 | No fuzz target with `cargo-fuzz` | Unknown | Fixed; 60 s run, 1.53M inputs, no crash |
| S-15 | No evidence that expired certificates are rejected | Low | Fixed; `an_expired_server_certificate_is_rejected` |
| S-16 | Snapshot bytes are untrusted input | Medium (memory, SQL work, provenance) | Bounded decode, digest check, schema/target checks, row and stamp validation, one transaction; 38 tests |
| S-17 | A malicious snapshot can claim a large base vector or forged stamps | Medium (trusted-source assumption) | Import requires a fresh target; merge refuses a baseline and overlapping rows without provenance. The digest is not a signature, so the application must obtain snapshots from a trusted replica. Recorded in `THREAT_MODEL.md`. |

## Verified controls

- Frame size is checked before allocation; declared WebSocket lengths are checked
  before payload allocation.
- Message decoding is exact and bounded; operation, dependency, summary, value,
  row, identifier, pending, peer, and conflict-page limits are enforced.
- Protocol version, schema fingerprint, self-connection, and transport identity
  are checked before the first store transaction.
- Apply validates table registration, column membership, primary-key arity, and
  no-PK-update before writing.
- Identifiers reach SQL only through quoting of locally registered names;
  policy and table names are never taken from the wire for SQL interpolation.
- Mutual TLS pins certificates; the certificate hash must match the handshake id.
- Operation replay is idempotent by `(origin, counter)`.
- A business write and its log rows commit or roll back together.

## What this audit did not establish

- Resistance to a Byzantine authenticated peer beyond the explicit bounds.
- Absence of timing side channels.
- Safety of `rusqlite`, `libsqlite3-sys`, `ring`, or `rustls` internals.
- Correctness under power loss, disk failure, or filesystem corruption.
- Security of a deployed Cloudflare Worker, TLS terminator, or bearer-token
  distribution.

## Required follow-up

1. (Completed) Reject non-binary primary-key collations at registration.
2. Add `cargo-audit`/advisory checks and a fuzz target to CI.
3. Run an independent review before a 1.0 release.
4. Add a test for expired certificates and for a certificate rotation policy.
