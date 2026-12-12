# Keeping the database bounded

Two things let a projection rebuild run a 3.6 GB phone out of memory, and each has its rule
here. A rebuild owed after a sync reconcile climbed to 2 GB within 16 seconds; Android's
low-memory killer took Tailscale and then the app, and the next launch started the same
rebuild again. Both causes are silent: every answer stays correct, so only memory and time
show them.

## A limit has to be a literal

In SurrealDB 3.3 the planner serves `ORDER BY … LIMIT n` with a heap of `n` rows only when the
limit, and any `START`, are literal integers (`get_effective_limit_literal`,
`exec/planner/util/optimization.rs`; upstream's test `effective_limit_handles_literals_and_rejects_params`
pins it). A bound parameter, `LIMIT $limit`, falls back to `Sort`, which decodes every row the
`WHERE` lets through before keeping `n`. The planner handles every read-only `SELECT` in
omni-me; only DML, DDL, lightweight relations and graph `MATCH` fall back to the older
executor, which does use a heap.

The rebuild reads the event log in pages of 500, so with a bound limit its first page held the
whole log, payloads included. The same shape sat in the server's sync pull and in 16 list
queries.

**The rule:** write the number into the query, `format!("… LIMIT {limit}")`. A `u32` has
nothing to escape, and every other value stays bound. `scripts/check-query-limits.py` fails CI
on a `LIMIT $` or `START $` anywhere in Rust source. A literal limit bounds the sort, not the
scan: a `WHERE` no index serves still reads every row.

## A full-text index lives only where it is searched

Fixing the limits left the phone peaking at 1.9 GB. Logging memory after each projection's
clear put 827 of the first 960 MB on clearing the notes tables, and dropping those tables with
`REMOVE TABLE`, a key-range delete that never visits a row, ran out of memory just as fast. The
cost was the keys under them.

An agent capped at 3.6 GB, replaying 3,003 journal autosaves of entries growing from 300 to
1,300 words, settled it with an A/B on the same log and code:

| | Peak memory | Replay | On disk |
|---|---|---|---|
| With the journal's full-text index | 843 MB | 276 s | 230 MB |
| Without it | 101 MB | 104 s | 46 MB |

Every autosave re-indexes every term of the entry, and the index keeps what each save wrote.
The phone's history held thousands of autosaves.

Only the agent runs assistant search, and the sync server matches transaction descriptions
for receipt hints. The app never runs a full-text query: its own searches are `CONTAINS`.

**The rule:** a projection declares its full-text indexes (`Projection::search_indexes`)
instead of defining them in `init_schema`, and each host's `ProjectionRunner` keeps only what
that host queries (`SearchIndexes`): the app none, the server the ledger's, the agent all. At
start a host removes any index it does not keep, which is how a store from before this rule
sheds its own. `ProjectionRunner::new` keeps all, so a host that forgets its policy keeps
today's behaviour rather than losing search. A missing index fails differently by query: a
search over an unindexed field returns nothing rather than an error, which is why the server's
one is tested.

## A store that already carries the bloat

Removing the indexes is cheap, a few MB each, but it does not shrink what years of re-indexing
left in the store. On the 3.6 GB test phone, with the indexes gone, a full rebuild over its old
store still spent 342 MB clearing notes and 925 MB on the first 1,000 events, and was killed.
After a reset and a resync of the same 13,345 events, on the same build, the same rebuild
spent 47 MB and 28 MB and finished at 401 MB. A device whose store predates this rule needs one
reset and resync; the rule keeps it from bloating again.

## Watching a rebuild

The rebuild logs its resident memory (`rss_kb`) before clearing, after each projection's clear,
every 500 events and at the end, and each index removal logs memory before and after. On a
phone that is the only view of where the memory went.
