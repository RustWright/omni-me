# NEXT

⛔ **Next action, and what is blocked on him. Nothing else.** (His instruction, 2026-09-27.) Rulings
live in `RULINGS.md`, open work in `tasks.md` (ids `[NNNN]` = `.omni/tasks.toml`), rationale in
`docs/src/` and at the edit site. ⛔ If a line here could be derived from those, cut it.

## ▶ NEXT ACTION — [0142] reproduce the retention mismatch on dev and the S9
⛔ Dev's server on the box stays stopped (live's 12-08 outage). His call 12-11: dev testing runs on a
laptop hub instead, the dev server image under local Docker with a throwaway data dir and the S9
over the tailnet (no cargo build here). His phone's state is not inspectable, so: read the pull
cursor for an out-of-order-commit race, then stress concurrent pushes and purges against pulls. Then [0143], [0144], and [0135] (release blocker), [0138], [0139].
His process (12-06): I stress-test on dev toward the complete product; his part is the final
testing pass before release (`project-he-tests-at-the-end-not-along-the-way`).
⛔ No contacts seed import before [0141]. Read `/feedback` on live at every session start.
**Dev credits are approved per session**; ask before the first model run.
Dev runs: `~/omni-dev-tools/chat_rerun_dev.sh <agent tag> "<question>"|thread=<id>`. adb and the
box by tailnet IP (`tailscale status`): MagicDNS fails in WSL for adb.
⛔ Order: server before any client (`server/src/routes/sync.rs` refuses unknown event types).
⚠️ The next live deploy restarts live into [0128]'s compaction loop; it waits for his fix slot.
Still to watch: [0118] when the next joined transfer's busy leg ages out
(`~/omni-dev-tools/ws_transfer_dupes_probe.py`). [0119] and [0120] wait for the next release (46).

⛔ Live is the pause: every live step waits for his go, one at a time.
⛔ **Never `cargo build`/`test` here** (`project-dev-machines-and-build-limits`); capped clippy/check and the mock demo are fine.

## ⛔ Waiting on him
- **[0128] live memory:** his choice is recorded (overlay log, 12-06); held until he picks the time.
- **[0134] at the live release:** `zero_retention = true` on live's interactive seat (his provider
  check, 107), and the contacts seed import (105).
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
