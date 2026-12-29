// Phone-width layout sweep: drive every tab at a phone viewport and fail if the
// page can be scrolled sideways.
//
// Why this exists: the archive detail view shipped overflowing the screen and
// nothing caught it. The mechanism was a CSS grid item at its default
// `min-width: auto`, which refuses to shrink below its content — so the inner
// viewer's `overflow-auto` never engaged and the whole page panned instead.
// That class of bug is invisible in review and obvious in one measurement.
//
// Run against a served `--features mock` web build:
//   node tests/viewport-check.mjs http://127.0.0.1:8080
//
// Exit code 1 means something overflowed. Tap-target findings are reported but
// never fail the run: shrinking a control is a bug, enlarging one is a design
// decision, and only the first belongs in a gate.

import { chromium } from "playwright";

const BASE = process.argv[2] ?? "http://127.0.0.1:8080";

// Two real Android widths. 360 is the narrowest in common use and is where a
// layout that merely fits at 390 gives out.
const VIEWPORTS = [
  { name: "360x740", width: 360, height: 740 },
  { name: "390x844", width: 390, height: 844 },
];

// `as_key()` in main.rs; the drawer renders these as `data-tab`.
const TABS = [
  "journal",
  "notes",
  "assistant",
  "routines",
  "finances",
  "archive",
  "settings",
];

// Android's minimum touch target is 48dp and iOS's is 44pt. 44 is the lower of
// the two and the one worth reporting against — below it, misfires are the
// control's fault rather than the finger's.
const MIN_TAP_PX = 44;

/** A short, human-readable path to an element, for a report someone has to act on. */
function cssPathSource() {
  return `
    window.__omniPath = (el) => {
      const parts = [];
      while (el && el.nodeType === 1 && parts.length < 4) {
        let part = el.tagName.toLowerCase();
        if (el.id) { part += '#' + el.id; }
        else {
          const cls = (el.getAttribute('class') || '')
            .split(/\\s+/).filter(Boolean).slice(0, 3).join('.');
          if (cls) part += '.' + cls;
        }
        parts.unshift(part);
        el = el.parentElement;
      }
      return parts.join(' > ');
    };
  `;
}

/**
 * Elements sticking out past the right edge, and containers that scroll sideways.
 *
 * A container meant to scroll sideways (a CSV table, raw text) carries
 * `data-scroll-x` and excuses what is inside it. Nothing else does.
 */
async function overflowReport(page) {
  return page.evaluate(() => {
    const limit = window.innerWidth + 1; // 1px for sub-pixel rounding
    // Excused only by a container that clips, or one marked as meant to scroll
    // sideways. Any `overflow-y-auto` pane computes overflow-x to `auto`, so
    // excusing every scroller excused the whole page: the sweep was blind to the
    // content pane panning, which is the failure users see. Found 2026-10-01.
    const excused = (el) => {
      for (let p = el.parentElement; p; p = p.parentElement) {
        const o = getComputedStyle(p).overflowX;
        if (o === "hidden" || o === "clip") return true;
        if (p.hasAttribute("data-scroll-x")) return true;
      }
      return false;
    };
    // A container that actually scrolls sideways without being marked for it.
    const panners = [];
    for (const el of document.querySelectorAll("body *")) {
      const o = getComputedStyle(el).overflowX;
      if (o !== "auto" && o !== "scroll") continue;
      if (el.scrollWidth <= el.clientWidth + 1) continue;
      if (el.closest("[data-scroll-x]")) continue;
      // What pushes it: the widest descendants reaching past its visible edge.
      const edge = el.getBoundingClientRect().left + el.clientWidth + 1;
      const culprits = [...el.querySelectorAll("*")]
        .map((d) => ({ d, r: d.getBoundingClientRect() }))
        // Inside a marked scroller is that scroller's business, not this pane's.
        .filter(({ d, r }) => r.right > edge && r.width > 0 && !d.parentElement?.closest("[data-scroll-x]"))
        .sort((a, b) => b.r.right - a.r.right)
        .slice(0, 6)
        .map(({ d, r }) => `${Math.round(r.width)}px "${(d.textContent || "").trim().slice(0, 30)}" ${window.__omniPath(d)}`);
      // Follow the overflow down: at each level, the child with the widest scrollWidth.
      const chain = [];
      for (let n = el, i = 0; n && i < 12; i++) {
        const kids = [...n.children];
        if (!kids.length) break;
        n = kids.reduce((a, b) => (b.scrollWidth > a.scrollWidth ? b : a));
        const cs = getComputedStyle(n);
        chain.push(`${n.tagName.toLowerCase()}.${(n.getAttribute("class") || "").split(/\s+/).slice(0, 3).join(".")} ` +
          `offset=${n.offsetWidth} scroll=${n.scrollWidth} ox=${cs.overflowX} pos=${cs.position} minw=${cs.minWidth}`);
      }
      panners.push({ path: window.__omniPath(el), by: el.scrollWidth - el.clientWidth, culprits, chain });
    }
    const insideScroller = excused;
    const offenders = [];
    for (const el of document.querySelectorAll("body *")) {
      const r = el.getBoundingClientRect();
      if (r.width === 0 && r.height === 0) continue;
      if (r.right <= limit) continue;
      if (insideScroller(el)) continue;
      offenders.push({ path: window.__omniPath(el), right: Math.round(r.right) });
    }
    // The outermost offender explains the inner ones; keep a few, not hundreds.
    const seen = new Set();
    const unique = offenders.filter((o) => {
      if (seen.has(o.path)) return false;
      seen.add(o.path);
      return true;
    });
    const doc = document.scrollingElement;
    return {
      pans: doc.scrollWidth > doc.clientWidth + 1,
      scrollWidth: doc.scrollWidth,
      clientWidth: doc.clientWidth,
      offenders: unique.slice(0, 6),
      panners: panners.slice(0, 6),
    };
  });
}

/**
 * Whether the screen's content starts at the shell's gutter.
 *
 * The shell pads every page; a page that pads again sits one gutter further in
 * and reads as "narrower than everywhere else" (Archive and four Assistant
 * sub-screens, found on the phone 2026-10-11). Measured as the leftmost thing
 * actually painted: a large box with a background or border at its edge, or
 * text where its padding lets it start. Checked against the double-padded build
 * on the S9 before trusting it: it flagged exactly those screens and no others.
 *
 * Skipped: anything wider than the column (full-bleed on purpose, like the
 * Finances sub-nav), anything under half the column's width (an indented detail
 * is not a gutter), and anything inside a sticky or fixed bar (a bar at the edge
 * would otherwise mask misplaced content under it).
 */
async function gutterReport(page) {
  return page.evaluate(() => {
    const col = document.querySelector(".overflow-y-auto.pb-mobile-nav");
    if (!col) return { missing: true };
    const cs = getComputedStyle(col);
    const r = col.getBoundingClientRect();
    const left = r.left + parseFloat(cs.paddingLeft);
    const right = r.right - parseFloat(cs.paddingRight);
    const width = right - left;
    let min = null;
    let minPath = null;
    for (const el of col.querySelectorAll("*")) {
      const b = el.getBoundingClientRect();
      if (!b.width || !b.height) continue;
      if (b.left < left - 1 || b.width > width + 1 || b.width < 0.5 * width) continue;
      const s = getComputedStyle(el);
      if (s.visibility === "hidden" || s.opacity === "0") continue;
      const bg = s.backgroundColor;
      const boxed =
        (bg && bg !== "transparent" && !/rgba\(.*, 0\)$/.test(bg)) ||
        parseFloat(s.borderLeftWidth) > 0;
      const texted = [...el.childNodes].some(
        (n) => n.nodeType === 3 && n.textContent.trim(),
      );
      if (!boxed && !texted) continue;
      let pinned = false;
      for (let a = el; a && a !== col; a = a.parentElement) {
        const p = getComputedStyle(a).position;
        if (p === "sticky" || p === "fixed") {
          pinned = true;
          break;
        }
      }
      if (pinned) continue;
      const at = boxed ? b.left : b.left + parseFloat(s.paddingLeft);
      if (min === null || at < min) {
        min = at;
        minPath = window.__omniPath(el);
      }
    }
    if (min === null) return { empty: true };
    return { gutter: Math.round(left), startsAt: Math.round(min), path: minPath };
  });
}

/** Interactive controls smaller than a fingertip. Reported, never fatal. */
async function tapTargetReport(page, minPx) {
  return page.evaluate((min) => {
    const out = [];
    for (const el of document.querySelectorAll("button, a[href], [role=button]")) {
      const r = el.getBoundingClientRect();
      if (r.width === 0 && r.height === 0) continue;
      if (r.height >= min && r.width >= min) continue;
      out.push({
        path: window.__omniPath(el),
        label: (el.textContent || "").trim().slice(0, 32),
        w: Math.round(r.width),
        h: Math.round(r.height),
      });
    }
    return out.slice(0, 12);
  }, minPx);
}

/**
 * The drawer is always in the DOM — its visibility is class-toggled so the slide
 * can animate — so "is it open" is a class check, not a presence check.
 */
async function drawerOpen(page) {
  return page
    .locator("aside.fixed")
    .first()
    .evaluate((el) => el.className.includes("translate-x-0"))
    .catch(() => false);
}

async function openTab(page, tab) {
  // The SideNav is off-viewport at phone widths (`md:hidden` swap), so the drawer
  // is the only way in. ⛔ Clicking the hamburger while the drawer is already open
  // targets a button underneath it and times out against the panel intercepting
  // pointer events — which reads as "the app is broken" rather than "the script
  // is confused".
  if (!(await drawerOpen(page))) {
    await page.click('[aria-label="Open navigation"]');
  }
  await page.click(`aside [data-tab="${tab}"]`);
  // The drawer animates out over 200ms; measuring through it reports the
  // translating panel rather than the page.
  await page.waitForTimeout(400);
}

// Screens one tap inside a tab, by the text of what opens them and the text of
// what closes them. A sub-screen lays itself out too, so it pads itself too; the
// four that double-padded were all one level in. ⚠️ Add new sub-screens here.
const SUBSCREENS = {
  assistant: [
    { open: "What it believes about you", back: "Back" },
    { open: "What it may do without asking", back: "Back" },
    { open: "people questions", back: "Back" },
  ],
};

// Settings' group pages, by `data-settings-group` (the `Group` variants in
// `pages/settings.rs`). Add a group there and here together.
const SETTINGS_GROUPS = ["Device", "Look", "Money", "Planning", "Assistant", "Data"];

async function checkGutter(page, where) {
  const g = await gutterReport(page);
  if (g.missing || g.empty) {
    gutterFailures.push({ where, why: g.missing ? "no shell scroll column found" : "nothing rendered" });
    return;
  }
  // One pixel of rounding either way; anything more is a second gutter.
  if (Math.abs(g.startsAt - g.gutter) > 1) {
    gutterFailures.push({
      where,
      why: `content starts at ${g.startsAt}px, the gutter is ${g.gutter}px — ${g.path}`,
    });
  }
}

const failures = [];
const gutterFailures = [];
const notes = [];
// ⛔ What was actually measured, printed on success. A pass that does not say
// what it looked at is indistinguishable from a pass that looked at nothing —
// and the deep archive check, which covers the one screen that has really
// overflowed, is skipped silently when its fixture is missing.
const measured = [];
// An app error on a screen that still opened used to pass silently.
const appErrors = [];

const browser = await chromium.launch();
try {
  for (const vp of VIEWPORTS) {
    const page = await browser.newPage({
      viewport: { width: vp.width, height: vp.height },
    });

    // ⛔ Collected so a dead app names itself. When the wasm aborts — which it
    // does on the first tab switch if `editor.bundle.js` is missing — every
    // subsequent click times out against a page that has stopped responding, and
    // the bare Playwright error blames the selector. These lines carry the cause.
    // Two dx artifacts are filtered: the flapping hot-reload socket and its toast
    // helper, neither of which is an app fault.
    const pageErrors = [];
    const isDxNoise = (t) =>
      t.includes("_dioxus?build_id") || t.includes("showDXToast");
    page.on("pageerror", (e) => {
      if (!isDxNoise(String(e))) pageErrors.push(String(e));
    });
    page.on("console", (m) => {
      // A failed load is reported below with its URL; this line carries none.
      const t = m.text();
      if (m.type() === "error" && !isDxNoise(t) && !t.startsWith("Failed to load resource")) {
        pageErrors.push(t);
      }
    });
    page.on("response", (r) => {
      if (r.status() >= 400 && !isDxNoise(r.url())) pageErrors.push(`${r.status()} ${r.url()}`);
    });

    await page.addInitScript(cssPathSource());
    await page.goto(BASE, { waitUntil: "networkidle" });
    // The wasm bundle boots after load; without this the first measurement is
    // of an empty shell and passes for the wrong reason.
    await page.waitForSelector('[aria-label="Open navigation"]', { timeout: 30_000 });

    for (const tab of TABS) {
      const label = `${vp.name} ${tab}`;
      try {
        await openTab(page, tab);
      } catch (e) {
        // ⛔ Never swallowed into a pass. A tab the sweep could not open is a
        // screen it did not measure, and reporting "no overflow" for it would be
        // the false green this whole check exists to prevent.
        console.error(`\nCould not open ${label}: ${e.message.split("\n")[0]}`);
        if (pageErrors.length) {
          console.error("  the page had already failed:");
          for (const p of [...new Set(pageErrors)].slice(0, 5)) {
            console.error(`    ${p}`);
          }
        }
        failures.push({
          where: label,
          scrollWidth: 0,
          clientWidth: 0,
          offenders: [{ path: "(tab unreachable — not measured)", right: 0 }],
        });
        break;
      }
      const rep = await overflowReport(page);
      measured.push(label);
      await checkGutter(page, label);
      for (const sub of SUBSCREENS[tab] ?? []) {
        const opener = page.locator(`text=${sub.open}`).first();
        if (!(await opener.count())) {
          gutterFailures.push({ where: `${label} › ${sub.open}`, why: "could not open it" });
          continue;
        }
        await opener.click();
        await page.waitForTimeout(500);
        measured.push(`${label} › ${sub.open}`);
        await checkGutter(page, `${label} › ${sub.open}`);
        await page.locator(`button:has-text("${sub.back}")`).first().click();
        await page.waitForTimeout(400);
      }
      if (rep.pans || rep.offenders.length || rep.panners.length) {
        failures.push({ where: label, ...rep });
      }
      // Settings opens on a list of groups, each its own page. Every page is measured, and a
      // settings row shows its controls only when expanded (the accent list overflowed there
      // unmeasured), so each row on it is opened and checked in turn.
      if (tab === "settings") {
        let total = 0;
        for (const group of SETTINGS_GROUPS) {
          const where = `${label} › ${group}`;
          const opener = page.locator(`[data-settings-group="${group}"]`).first();
          if (!(await opener.count())) {
            failures.push({
              where,
              scrollWidth: 0,
              clientWidth: 0,
              offenders: [{ path: "(group row not found — not measured)", right: 0 }],
            });
            continue;
          }
          await opener.click();
          await page.waitForTimeout(400);
          const pageRep = await overflowReport(page);
          if (pageRep.pans || pageRep.offenders.length || pageRep.panners.length) {
            failures.push({ where, ...pageRep });
          }
          await checkGutter(page, where);
          const rows = page.locator("[data-config-row]");
          const n = await rows.count();
          for (let i = 0; i < n; i++) {
            const row = rows.nth(i);
            const key = await row.getAttribute("data-config-row");
            await row.click();
            await page.waitForTimeout(250);
            const open = await overflowReport(page);
            if (open.pans || open.offenders.length || open.panners.length) {
              failures.push({ where: `${where} › ${key}`, ...open });
            }
            await row.click();
            await page.waitForTimeout(150);
          }
          total += n;
          await page.locator('button:has-text("← Settings")').first().click();
          await page.waitForTimeout(300);
        }
        if (!total) {
          failures.push({
            where: `${label} › rows`,
            scrollWidth: 0,
            clientWidth: 0,
            offenders: [{ path: "(no [data-config-row] found — not measured)", right: 0 }],
          });
        }
        measured.push(`${label} › ${SETTINGS_GROUPS.length} groups, ${total} expanded rows`);
      }
      for (const t of await tapTargetReport(page, MIN_TAP_PX)) {
        notes.push({ where: label, ...t });
      }

      // One level deeper on Archive: the list is well-behaved and the detail
      // view is what actually broke. `doc-wide-statement` is the mock fixture
      // that exists to make this measurable.
      if (tab === "archive") {
        const doc = page.locator("text=chequing-2026-02-full-export_AllAccounts__20260228_000123456789.csv").first();
        if (await doc.count()) {
          await doc.click();
          await page.waitForTimeout(600);
          const deep = await overflowReport(page);
          measured.push(`${label} › detail (wide CSV)`);
          await checkGutter(page, `${label} › detail`);
          if (deep.pans || deep.offenders.length || deep.panners.length) {
            failures.push({ where: `${label} › detail`, ...deep });
          }
        } else {
          notes.push({
            where: label,
            label: "mock fixture doc-wide-statement not listed",
            w: 0,
            h: 0,
            path: "(the deep check did not run)",
          });
        }
      }
    }
    for (const e of new Set(pageErrors)) appErrors.push(`${vp.name}: ${e}`);
    await page.close();
  }
} finally {
  await browser.close();
}

if (notes.length) {
  console.log(`\nTap targets under ${MIN_TAP_PX}px (reported, not fatal):`);
  for (const n of notes) {
    console.log(`  ${n.where}: ${n.w}x${n.h} "${n.label}" — ${n.path}`);
  }
}

if (gutterFailures.length) {
  console.error("\nContent not at the shell's gutter (a page padding itself again?):");
  for (const g of gutterFailures) {
    console.error(`  ${g.where}: ${g.why}`);
  }
}

if (appErrors.length) {
  console.error("\nThe app logged errors while being measured:");
  for (const e of appErrors.slice(0, 20)) console.error(`  ${e}`);
  console.error(`\n${appErrors.length} app error(s). A screen that renders can still be broken.`);
  process.exit(1);
}

if (failures.length) {
  console.error("\nHorizontal overflow:");
  for (const f of failures) {
    console.error(`  ${f.where}: page ${f.scrollWidth}px wide in ${f.clientWidth}px`);
    for (const o of f.offenders) {
      console.error(`      reaches ${o.right}px — ${o.path}`);
    }
    for (const p of f.panners ?? []) {
      console.error(`      scrolls sideways by ${p.by}px — ${p.path}`);
      for (const c of p.culprits ?? []) console.error(`        pushed by ${c}`);
      for (const c of p.chain ?? []) console.error(`        ↳ ${c}`);
    }
  }
  console.error(`\n${failures.length} screen(s) overflow. Nothing should pan sideways.`);
  process.exit(1);
}
if (gutterFailures.length) {
  console.error(`\n${gutterFailures.length} screen(s) off the gutter.`);
  process.exit(1);
}

const deepRan = measured.filter((m) => m.includes("detail")).length;
console.log(`\nMeasured ${measured.length} screens:`);
for (const m of measured) console.log(`  ${m}`);
if (deepRan === 0) {
  // ⛔ Fatal, not a note. The archive detail view is the one screen that has
  // actually overflowed; a run that never reached it has checked everything
  // except the thing this was written for, and saying "no overflow" would be a
  // green built on an untested screen.
  console.error("\nThe archive detail view was never reached — nothing verified the case this exists for.");
  process.exit(1);
}
console.log("\nNo horizontal overflow at any checked width.");
