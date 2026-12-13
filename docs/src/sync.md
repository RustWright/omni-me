# How devices stay in step

Every node (the server, each phone, the agent) keeps its own copy of the event log. Each event
carries two clocks: `timestamp`, the author's, which travels unchanged, and `received_at`, stamped
by whichever node stored that copy. Three readers walk the log by `received_at`, each asking for
"everything stamped after the last one I saw":

- a device's pull from the server (`/sync/pull`),
- a device's push of its own events (the push watermark),
- projection catch-up, on every node.

## Stamp order must be commit order

A cursor is only safe if no event can become visible with a stamp below one a reader has already
passed. Stamping inside the database broke that. `time::now()` ran when the insert ran, but other
readers saw the row only at commit. A 100-event push held its transaction open while a later
single event committed. A pull in between returned the later event, its cursor moved past the
whole batch, and the batch never reached that device.

Measured against a dev server image: four writers mixing 100-event batches with single events for
30 seconds, while one client pulled continuously the way a phone does. The client missed 1,051 of
2,824 events. With one writer it missed none, and with four writers sending only single events it
missed none. A device that misses an event never asks for it again, so the loss is permanent and
silent: a phone kept counting purged documents as due.

So every append takes one lock, stamps inside it, and holds it until the insert commits. A stamp
is always strictly later than the one before it, even if the clock steps back, so no two events
share one.

**Why process-wide, not per store:** the server builds a fresh `SurrealEventStore` per request,
and the importers and the purge route build their own, all over the same database. A lock on the
store value would serialise nothing.

**What it costs:** appends within a process run one at a time. Writes here are small and come
from one person's devices. Nothing measured was ever bound by append throughput.

**What it does not cover:**

- A second process writing the same database. None does today, because the database is embedded.
- A clock that steps back across a restart. The first stamp after the restart can fall below the
  last one before it.

## Recovering what was already lost

The lock stops new losses. It does not return events a device stepped over before it, in
either direction: the push watermark had the same race on each device. So each client
reconciles once (`RECONCILE_PASS`), right after its first pull:

1. It lists the server's event ids (`/sync/ids`) and fetches the ones it lacks
   (`/sync/events`), in log order, following any wipe among them.
2. It lists what the server holds of its own events and pushes the rest.
3. If anything was fetched, it rebuilds its projections. The fetched events are older than
   what the projections already folded; folds no longer depend on that order ("Edit-time
   order" below), so the rebuild is now a belt over them rather than the fix.

The rebuild is marked owed before the first fetched event is stored, so a kill mid-way still
ends in a rebuild. A server without the routes answers 404, and the pass is retried at the
next launch. The push leg has no rebuild: the server and every other device fold the pushed
events on arrival, which edit-time order makes safe.

## Edit-time order

Arrival order differs per node: a reconcile delivers events older than ones already folded,
and every node folds a pushed event when it arrives. So a fold lands a value only if it is
that value's latest edit, by the edit's own time, compared per field (ruling 140). Every node
then ends in the same state whatever order its events came in.

- **The key.** An event's edit key is its `timestamp` in UTC to the nanosecond, then its id,
  so a tie settles the same way everywhere. A device clock far off wins or loses by its error;
  ruling 140 leaves catching that to the screen.
- **The stamp.** Each guarded field keeps the key of the edit that set it in `edit_stamps`, one
  row per record and field, outside the projection's own rows so no reader or assistant query
  sees it. A rebuild clears a projection's stamps with its rows.
- **Creates.** A create's fields are edits dated at its creation, so an edit that folded first
  keeps its newer value. A write first makes sure its row exists, with defaults only where
  nothing is held. A guarded write on a missing row must never move the stamp, or the create
  arriving later would lose every field to an edit that never landed. Where a placeholder row
  would reach a screen (a person, a budget, a recurring pattern), the early edit leaves its
  value on its stamp instead, and the create starts from it.
- **Deletes are final** (ruling 142). A soft delete (`removed`, `superseded_by`, a purge) lands
  on a row it creates if missing, and nothing sets it back. A hard delete leaves a tombstone
  that a later create checks. A budget is keyed by its category, so setting one again after a
  removal is a new budget, not an edit of the removed one.
- **Ranked values** compare rank first, then edit time: a document field by its source, a
  document's text by its provenance, a proposal's decision by who made it (his decision above a
  server lapse or supersede, ruling 141), a mention's answer his above a guess.
- **Toggles** (a routine tick and its undo, an exclusion, a confirmed address, a calendar
  occurrence and its removal) share one stamp per key, so the later action stands.
- **Timers** fold step by step while steps arrive in order. A step older than one already
  folded replays that timer's steps from the log, in edit-time order.
- **Snapshots** (a hub index, a deadline feed) are one value per source: an older one never
  replaces a newer.
- **Appends** to a note are edits of its body, so one older than the body's last whole edit is
  dropped: there is no merge. The ids already folded still stop a replay appending twice.
- **The ledger file** renders each transaction from its budget row, so a create arriving after
  its delete or merge writes nothing.

A projection whose fold changed bumps its version, so every node rebuilds once into the new
shape.

## Each node stamps its own copy

A pulled event is stored with this node's stamp, and the projections are handed that stored copy,
not the server's. The projection bookmark is compared against local stamps, so a server stamp in
it mixes two clocks. A server clock running ahead could then move the bookmark past events this
device stored but had not yet projected.
