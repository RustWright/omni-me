# NEXT

⛔ **Next action, and what is blocked on him. Nothing else.** (His instruction, 2026-09-27.) Rulings
live in `RULINGS.md`, open work in `tasks.md` (ids `[NNNN]` = `.omni/tasks.toml`), rationale in
`docs/src/` and at the edit site. ⛔ If a line here could be derived from those, cut it.

## ▶ NEXT ACTION — move sessions to the overlay, before anything else (his call 12-12)
Plan and checklist: overlay `SESSION_HOME_MOVE.md`. Launch from here one last time to do it.
[0141]'s contacts guard is installed here (`dc58bcc`). The S9 is reset on 1.2.22-dev, synced
to a laptop hub (dev copy, now stopped); point it at dev's box :3001 when dev runs again.
⛔ Dev's server on the box stays stopped (12-08 outage): dev runs on laptop hubs under local Docker.
⛔ No contacts seed import before [0141]. Read `/feedback` on live at every session start; new
reports also become issues daily (`gh issue list -R RustWright/omni-me-private -l feedback`).
**Dev credits are approved per session**; ask before the first model run.
Dev runs: `~/omni-dev-tools/chat_rerun_dev.sh <agent tag> "<question>"|thread=<id>`. adb and the
box by tailnet IP (`tailscale status`): MagicDNS fails in WSL for adb.
⛔ Order: server before any client (`server/src/routes/sync.rs` refuses unknown event types).
Still to watch: [0118] when the next joined transfer's busy leg ages out
(`~/omni-dev-tools/ws_transfer_dupes_probe.py`). [0119] and [0120] wait for the next release (46).

⛔ Live is the pause: every live step waits for his go, one at a time.
⛔ **Never `cargo build`/`test` here** (`project-dev-machines-and-build-limits`); capped clippy/check and the mock demo are fine.

## ⛔ Waiting on him
- **[0149] his phone's one reset:** parked to release planning (his call 12-11); raise it there with
  the options (automatic on upgrade vs a guided manual step), not before.
- **[0128] live memory:** runs in the release's downtime (his call 12-11). Release order: review
  ([0148], his rule) → off-box compaction → server deploy → apps → his final test pass.
- **[0134] at the live release:** `zero_retention = true` on EVERY live seat he has checked, or [0145]
  refuses it (dev attests only interactive), and the contacts seed import (105).
- **[0127] Google Cloud setup, walked through live**: project, API and service account done 12-11
  (overlay `SETUP.md` § Google Calendar). His key and sharing wait for [0145], [0141] and the
  connector's service-account sign-in passing a dev test.
- **[0124] prompt texts:** the evening, weekly and monthly prompts in `planning/rituals.rs` are mine.
- **[0116] hub trial record (92):** how "acted" and "dismissed" are recorded is a design call.
- **[0123] on live:** his go to seed places and set Settings → Planning (`tasks.md` [0123]).
- **Public history:** an earlier public `NEXT.md` named part of his email and a contact. His call.
- **[0115]:** held until [0109] lands; then his go for the seed import, hook wiring, LEARN feed.
- [0013] is parked until a real blank delivery item appears in review; ask with it on screen.
- **Promoting ~11 general feedback notes to `~/.claude/rules/`:** the always-loaded tier is at 318 of
  320 lines, so promotion means compressing something. His call on what.
