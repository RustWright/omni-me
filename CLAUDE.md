# Claude Code Instructions

This project follows the structured process defined in `../../setup_files/PROJECT_PROCESS.md` — the single canonical copy, in the `productive_learning` workspace. There is no per-project mirror; read it there. (Later mentions of `PROJECT_PROCESS.md § …` on this page mean that file.)

Sessions launch from the private overlay, `../omni-me-private/`, whose `CLAUDE.md` imports this
file and carries session management. The working trackers (`NEXT.md`, `tasks.md`,
`.omni/tasks.toml`) live there.

## Comments: route each one to where its reader is

Decided 2026-09-05. Comment lines run 15–22% of source, and the largest blocks are module
headers carrying architecture essays — documentation filed in the wrong place, not clutter.
The test is `context-not-chronicle`'s, applied to comments: **delete this line — does any
future decision change?**

Four destinations, and the bucket decides:

- **A trap at the edit site stays inline.** Anything phrased as a warning about what breaks if
  you change this line. These are load-bearing: the `tags:` inline-list note in
  `journal_template.rs` guards `is_complete`; the `frontendDist` note in the build scripts
  guards against shipping a mock-data APK, which already happened once. Shorten them, never
  relocate them.
- **Subsystem rationale moves to `docs/`** and leaves a one-line `//!` pointer. A module-header
  essay reaches only whoever opens that file; in the published docs it reaches someone
  deciding whether to adopt omni-me.
- **Narrative history moves to `docs/` or is dropped to git.** "The earlier importer silently
  skipped 41 statements" is chronicle.
- **Restating the code gets deleted.**

Be aggressive on chronicle and in-function narration, conservative on anything that reads as a
warning.

**Length and voice** (ruled in [0073], 2026-11-18). Routing alone left density at 22%: the
excess was prose, not facts.

- **One line per fact.** Explanation and rationale take at most three lines; past that they go
  to `docs/` and leave a pointer. A list of traps at the edit site takes one line per item, no
  narration (the payee sanitiser in `journal_file.rs` is the model: five cases, five lines).
- **Plain sentences.** No warning markers, no bold, no capitals for emphasis. Markers belong in
  `NEXT.md` and `tasks.md`, which are scanned; code is read in order.
- **No attribution or dates.** A line that encodes a product ruling cites it as
  `ruling N (RULINGS.md)`, which keeps the "do not simplify this" signal and points at where the
  ruling can change. A ruling cited in code but not in `RULINGS.md` gets added there.
  `scripts/check-rulings.py` fails CI on a citation whose number is gone.

The sweep is tiered: attribution, markers and bold codebase-wide first, then blocks of eight
lines or more crate by crate. Blocks of four to seven lines are fixed when their code is next
edited.

## Key Files

- `project.md` — Persistent tracker, decision summaries, session log
- `research.md` — Research findings (Session 2 output)
- `architecture.md` — Technical decisions with rationale (Session 3 output)
- `RULINGS.md` — Numbered product rulings, cited from code as `ruling N (RULINGS.md)`
- `reviews/` — Per-cycle code review findings (one file per perspective per cycle)
- `UI_WORKFLOW.md` — How to develop the UI (dx serve + Playwright MCP). Read before any UI work.
- `ui-checklist.md` — UI interaction checklist with test results
