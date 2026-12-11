# Queries that stay bounded

Every list in omni-me is a SurrealQL `SELECT … ORDER BY … LIMIT n`, and the size of `n` is
supposed to bound the memory the query takes. In SurrealDB 3.3 it does only when `n` is written
into the query as a number. A bound parameter, `LIMIT $limit`, quietly turns the bounded sort
into a full one.

## What the engine does with each

The 3.3 planner picks a heap of `n` rows for `ORDER BY … LIMIT n` only when the limit, and any
`START`, are literal integers (`get_effective_limit_literal`, `exec/planner/util/optimization.rs`;
upstream's own test `effective_limit_handles_literals_and_rejects_params` pins it). Anything else
falls back to `Sort`, which collects and decodes every row the `WHERE` lets through before
keeping `n`. The answer is identical either way, so no test notices. Only memory and time do.

The planner handles every read-only `SELECT` in omni-me. It refuses only DML, DDL, lightweight
relations and graph `MATCH`, and only then does the older executor run, which does use a heap.

## What it cost

The projection rebuild reads the event log in pages of 500, ordered by `received_at`. With a
bound limit, every page decoded every event after its cursor, payloads included, so the first
page held the whole log. On a 3.6 GB phone a rebuild owed after a sync reconcile climbed to
2 GB within 16 seconds. Android's low-memory killer then took Tailscale and the app, and the
next launch started the same rebuild again. How much of that 2 GB the full sort accounts for
is what the logging below measures. Memory also rose while the tables were cleared, before
the replay began.

The same shape sat in the server's sync pull, which pages the log for every device on every
pull, and in 16 other list queries.

## The rule

Write the number into the query: `format!("… LIMIT {limit}")`. A `u32` has nothing to escape.
Every other value stays bound. `scripts/check-query-limits.py` fails CI on a `LIMIT $` or
`START $` anywhere in Rust source.

A literal limit bounds the sort, not the scan: a query whose `WHERE` cannot use an index still
reads every row. The rebuild logs its resident memory (`rss_kb`) before clearing, after each
projection's clear, every 2,000 events and at the end, so a phone that still grows shows where.
