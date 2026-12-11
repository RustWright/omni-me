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
   what the projections already folded, and applying an old edit after a newer one would
   overwrite it.

The rebuild is marked owed before the first fetched event is stored, so a kill mid-way still
ends in a rebuild. A server without the routes answers 404, and the pass is retried at the
next launch.

## Each node stamps its own copy

A pulled event is stored with this node's stamp, and the projections are handed that stored copy,
not the server's. The projection bookmark is compared against local stamps, so a server stamp in
it mixes two clocks. A server clock running ahead could then move the bookmark past events this
device stored but had not yet projected.
