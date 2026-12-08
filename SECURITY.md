# Security policy

Replicord is pre-1.0 and has not had an independent security audit. Do not
describe it as audited or production-ready. The current assessment, findings,
and residual risks are in `SECURITY_AUDIT.md` and `THREAT_MODEL.md`.

## Reporting a vulnerability

Use the repository's private security advisory feature (GitHub: Security →
Advisories → Report a vulnerability). Do not open a public issue for a suspected
vulnerability, and do not include exploit details in a public discussion.

Include:

- affected version or commit,
- the feature and transport involved,
- a minimal reproducer or the exact commands,
- the impact you believe it has,
- whether the issue is already public.

There is no bug bounty and no guaranteed response time. Reports that affect data
integrity, peer authentication, memory safety, or denial of service are
prioritized.

## Supported versions

Only the current `master` is supported while the crate is pre-1.0. Once a 1.0
release exists, this section will name the supported minor versions.

## Scope

In scope:

- The `replicord`, `replicord-core`, `replicord-sqlite`, and
  `replicord-transport` crates.
- Capture triggers, apply, conflict resolution, pruning, metadata migrations.
- TLS, WebSocket, TCP, Unix-socket, and stdio transports.
- The Cloudflare Worker example.

Out of scope:

- Vulnerabilities in SQLite, `rusqlite`, `rustls`, `ring`, or other
  dependencies. Report those upstream; tell us if Replicord's use makes them
  worse.
- Misconfiguration of TLS termination, bearer tokens, or a deployed Worker.
- Applications that use plaintext transports or share a replica identity.
- Denial of service by an authenticated peer that stays within the documented
  resource bounds.
- Data loss caused by copying a live database file or restoring mismatched
  backups.

## What we already know

- Report-only does not converge conflicting writes; it records them.
- A peer that has applied an operation's prefix can lie about it and influence
  pruning.
- A peer can choose a maximal Lamport value. Local writes continue by
  saturating the clock, but the peer can win LWW ties.
- A custom resolver must be deterministic; this cannot be enforced.
- There is no at-rest encryption and no certificate revocation list.
- Snapshot import is for a fresh target. There is no merge into a replica with
  existing rows. A peer behind a snapshot's base gets `HistoryPruned`.
