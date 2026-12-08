# Task activity lookup on PostgreSQL 15

The requested fix addresses pipeline 8595 failing during startup migration on
PostgreSQL 15.18. Reviewed the embedded original/replay SQL, migrations::run/apply,
normal startup and Docker entrypoint, activity feed/count/mark joins, historical
ID regressions, and migration-history checks before changing code. Reuse the
canonical lookup and migration runner; no alternate API or business path.

Preserve native integer spelling/range rules, NULL for malformed/overflow IDs,
IMMUTABLE/STRICT properties, index keys and partial predicate, event/recipient
rows, access, read boundaries, payloads, ordering and counts. No application write
hooks, audit events, jobs or business transaction behavior changes. Concurrent
index DDL remains outside transactions, with existing invalid-index recovery.

The old function calls pg_input_is_valid, introduced in PostgreSQL 16. The reported
index error was reproduced on 15.18 (42883). A portable EXCEPTION wrapper marked
PARALLEL SAFE also reproduces 25000 in a real parallel SELECT: entering its
exception block starts a subtransaction. PostgreSQL 15 therefore uses the native
cast with only invalid_text_representation/numeric_value_out_of_range handled,
marked PARALLEL UNSAFE. PostgreSQL 16+ retains the fast PARALLEL SAFE validator.
The 15 fallback retains indexed task lookups but does not permit parallel plans
that execute the function. PostgreSQL need not be upgraded.

Both pending historical migrations use the fixed SQL. A new compatibility replay
also repairs databases where both historical migration names are already recorded
(including empty histories where the original index could finish without calling
the unsupported function). Its down keeps the live-read conversion and the index
owned by the original migration. No data backfill/deletion is performed.

## Verification

- The real production Dockerfile builds successfully; startup migration checks
  use that release binary on isolated PostgreSQL 15.18 and 16.4 databases.
- Fresh startup applies all 29 migrations; repeated up is empty. The old shipped
  binary reproduces the reported failed index on 15.18. The fixed binary recovers
  that invalid index and completes both pending historical migrations and replay.
- A database with both historical names recorded receives only the new replay.
  A valid index with an obsolete definition is repaired. Replay down/up preserves
  the original index, compatible reads and all event/recipient rows.
- 22 inputs match each server's native integer conversion (signs, whitespace,
  bounds, overflow, malformed text, long zero prefixes and version-specific number
  spellings). Lookup plans use the expression index on both server versions.
- A 100,000-row aggregate succeeds with parallel plans requested: the 15 fallback
  is correctly serial, while 16 retains parallel workers. Function volatility and
  strictness are unchanged.
- All four migration regression tests pass on each version. Rustfmt and Clippy
  with warnings denied pass for all targets. CI now runs the existing suites on
  PostgreSQL 15.18 and 17. Deployment/history expectations are updated to 29.

No working or remote database was changed. No deployment or GitHub push was run.
Local reproduction scripts and evidence: output/erp989-pg15-compat in the workspace.
