//! The Tauri IPC boundary: one `invoke_*` wrapper per command, plus a `mock` twin for browsers.
//! A macro was declined: the bulk is hand-written mock fixtures, not wrappers. Split the mock
//! half out when the file next needs restructuring anyway.
//! The mock's `thread_local!` stores re-implement backend semantics, and nothing catches
//! behavioural drift. Mirror any backend change behind them in the same commit, or delete them
//! and leave those flows device-only.

use wasm_bindgen::prelude::*;

/// Marker string compiled into the WASM binary whenever the `mock` feature is
/// on, so packaging can refuse to ship a mock build.
///
/// A sentinel, not `compile_error!`: the mock APK that shipped was a debug build copied from
/// the wrong directory, which no compile-time flag sees. `scripts/assert-no-mock.sh` greps the
/// bundle for it; `#[used]` and `#[no_mangle]` keep it from being optimised away.
#[cfg(feature = "mock")]
#[used]
#[unsafe(no_mangle)]
pub static OMNI_MOCK_BUILD_SENTINEL: &[u8; 32] = b"OMNI_MOCK_BUILD__DO_NOT_SHIP__!!";

use crate::types::{
    AccountSummaryView, AccountTagBreakdownView, AutoImportSourceView, BalanceCheckView,
    BudgetProgress, BudgetRow, CapturePageInput, CommitBatchResult, CompletionEntry,
    DashboardSummaryView, DocumentItem, DraftCorrectionInput, ExportPreview, ExtractedDraft,
    GenericNoteItem, ImportStatementResult, JournalDayStat, JournalEntryItem, LlmResult,
    MatchCandidateView, NetWorthSeriesView, PendingBatchView, PendingShareCapture, PurgePreview,
    PurgeReport, ReconciliationTxnPreview, RecurringPattern, RoutineGroup, RoutineItem,
    ScanRecurringResult, SyncInfo, SyncStatus, SyncStatusSnapshot, TimezoneInfo,
    TransactionFormDraft, TransactionView, TxnFilter,
};
#[cfg(feature = "mock")]
use crate::types::{
    AccountTagGroupView, AttachmentRef, CommodityBalanceView, ExtractedPostingView,
    MonthlyTrendBucketView, NetWorthPointView, RecurringObligationView, SkippedLineView,
    TaskResult,
};

// Tauri IPC
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["window", "__TAURI__", "core"], js_name = invoke)]
    pub fn tauri_invoke(cmd: &str, args: JsValue) -> js_sys::Promise;

    // Subscribe to a backend-emitted Tauri event. Resolves to an unlisten fn we
    // deliberately drop (see `listen_backend_event`).
    #[wasm_bindgen(js_namespace = ["window", "__TAURI__", "event"], js_name = listen)]
    fn tauri_listen(event: &str, handler: &js_sys::Function) -> js_sys::Promise;
}

/// Subscribe to a backend Tauri event (e.g. `sync:applied`) as a "something changed" nudge,
/// payload ignored ([`listen_backend_event_count`] reads it). The closure is leaked: one
/// listener per session, at the app root. No-op under `mock`.
pub fn listen_backend_event(event: &str, on_event: impl FnMut() + 'static) {
    #[cfg(feature = "mock")]
    {
        let _ = (event, on_event);
    }
    #[cfg(not(feature = "mock"))]
    {
        let mut on_event = on_event;
        let cb =
            Closure::wrap(Box::new(move |_evt: JsValue| on_event()) as Box<dyn FnMut(JsValue)>);
        let _ = tauri_listen(event, cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

/// Subscribe to a backend event with a numeric payload (e.g. `sync:restoring`); a non-number
/// arrives as `None`. The value is the handler object's `payload` field: reading the wrong field
/// makes every emit `None`, silently. Lifetime as [`listen_backend_event`].
pub fn listen_backend_event_count(event: &str, on_event: impl FnMut(Option<f64>) + 'static) {
    #[cfg(feature = "mock")]
    {
        let _ = (event, on_event);
    }
    #[cfg(not(feature = "mock"))]
    {
        let mut on_event = on_event;
        let cb = Closure::wrap(Box::new(move |evt: JsValue| {
            let payload = js_sys::Reflect::get(&evt, &JsValue::from_str("payload"))
                .ok()
                .and_then(|v| v.as_f64());
            on_event(payload);
        }) as Box<dyn FnMut(JsValue)>);
        let _ = tauri_listen(event, cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

/// Subscribe to a DOM window event, which fires wherever the frontend runs (Playwright can
/// dispatch it). Used for `omni:back`, which MainActivity sends on a back press. The closure
/// is leaked, as in [`listen_backend_event`].
pub fn listen_window_event(event: &str, on_event: impl FnMut() + 'static) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let mut on_event = on_event;
    let cb = Closure::wrap(Box::new(move |_evt: web_sys::Event| on_event()) as Box<dyn FnMut(_)>);
    let _ = window.add_event_listener_with_callback(event, cb.as_ref().unchecked_ref());
    cb.forget();
}

/// Publish the current "can the app go back within its own nav?" state to
/// `window.__omniCanGoBack`. The Android back handler reads this flag
/// synchronously (`evaluateJavascript`) to decide whether to dispatch
/// `omni:back` (pop an in-app level) or background the app. No-op off the web
/// (no `window`). Cheap enough to call from the reactive effect that watches
/// drawer / page-depth / tab state.
pub fn set_can_go_back(can: bool) {
    if let Some(window) = web_sys::window() {
        let _ = js_sys::Reflect::set(
            &window,
            &JsValue::from_str("__omniCanGoBack"),
            &JsValue::from_bool(can),
        );
    }
}

/// Set the editor body font size, in px, as a CSS variable on `:root`.
///
/// `None` clears it, falling back to the stylesheet's own 16px. Applied as a
/// variable rather than by rebuilding the CodeMirror theme because recreating
/// the editor to restyle it would discard the undo history and caret position.
pub fn set_editor_font_px(px: Option<u32>) {
    use wasm_bindgen::JsCast;
    let Some(root) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
    else {
        return;
    };
    let Some(style) = root.dyn_ref::<web_sys::HtmlElement>().map(|e| e.style()) else {
        return;
    };
    match px {
        Some(px) => {
            let _ = style.set_property("--editor-font-size", &format!("{px}px"));
        }
        None => {
            let _ = style.remove_property("--editor-font-size");
        }
    }
}

/// Whether the OS is asking for a dark UI.
///
/// Defaults to dark when the query can't be answered, matching the app's own
/// default so an unsupported WebView lands on the theme it has always had.
pub fn os_prefers_dark() -> bool {
    web_sys::window()
        .and_then(|w| {
            w.match_media("(prefers-color-scheme: light)")
                .ok()
                .flatten()
        })
        .map(|mq| !mq.matches())
        .unwrap_or(true)
}

/// Stamp the resolved theme onto `<html data-theme>`.
///
/// `system` is resolved to a concrete value here, never passed through. That
/// keeps one rule for every consumer downstream: the CSS token blocks and
/// `editor.js` both only ever see `dark` or `light`, so neither needs its own
/// copy of the preference logic (and neither can disagree with the other about
/// what "system" meant at that instant).
pub fn apply_theme(theme: &str) {
    let resolved = match theme {
        "light" => "light",
        "system" => {
            if os_prefers_dark() {
                "dark"
            } else {
                "light"
            }
        }
        _ => "dark",
    };
    set_root_attribute("data-theme", resolved);
}

/// Stamp the chosen accent hue onto `<html data-accent>`.
///
/// No resolution step, unlike the theme: an accent is whatever was picked, and
/// the CSS pairs it with the active `data-theme` itself.
pub fn apply_accent(accent: &str) {
    set_root_attribute("data-accent", accent);
}

fn set_root_attribute(name: &str, value: &str) {
    let Some(root) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
    else {
        return;
    };
    let _ = root.set_attribute(name, value);
}

/// Call `on_change` whenever the OS light/dark preference flips.
///
/// The handler is deliberately leaked with `forget()`: it is installed once at
/// the app root and must outlive every component, so there is nothing to drop it
/// against. Un-forgetting it would free the closure while the browser still
/// holds the callback.
pub fn on_os_theme_change(on_change: impl FnMut() + 'static) {
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    let Some(mq) = web_sys::window().and_then(|w| {
        w.match_media("(prefers-color-scheme: light)")
            .ok()
            .flatten()
    }) else {
        return;
    };
    let cb = Closure::<dyn FnMut()>::new(on_change);
    mq.set_onchange(Some(cb.as_ref().unchecked_ref()));
    cb.forget();
}

/// Drop focus from whatever currently holds it.
///
/// For the nav drawer, which is not a real modal: a focused CodeMirror paints its caret through
/// the scrim. Blurs the active element rather than the editor, so it needs no JS export and
/// covers any focused input.
pub fn blur_active_element() {
    use wasm_bindgen::JsCast;
    if let Some(el) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
    {
        let _ = el.blur();
    }
}

/// Inject a bundled script (once) and resolve when `global_name` is a callable
/// on `window`. `false` if it never appeared within the polling window.
///
/// Polls rather than awaiting `script.onload`, which can never resolve in an embedded webview;
/// one path for every build mode. Keep the window generous: a cold first launch can take well
/// over 5 s to define the global, and a 5 s cap stranded the editor on "Initializing…".
pub async fn ensure_js_bundle(src: &str, global_name: &str, max_attempts: u16) -> bool {
    const POLL_INTERVAL_MS: i32 = 100;

    // A demo page is served under `dx --base-path`, not at the site root. Normal
    // builds have no base path and keep `src` as given.
    let src = &match dioxus::cli_config::base_path() {
        Some(base) if !base.trim_matches('/').is_empty() => {
            format!("/{}{src}", base.trim_matches('/'))
        }
        _ => src.to_string(),
    };

    let Some(window) = web_sys::window() else {
        return false;
    };
    let Some(document) = window.document() else {
        return false;
    };

    // Dedupe by `src` so repeated mounts (and any warm-up call) don't stack
    // copies of the bundle.
    let existing = document
        .query_selector(&format!("script[src='{src}']"))
        .ok()
        .flatten();
    if existing.is_none() {
        let inject = || -> Option<()> {
            let script = document.create_element("script").ok()?;
            script.set_attribute("src", src).ok()?;
            script.set_attribute("async", "").ok()?;
            document.body()?.append_child(&script).ok()?;
            Some(())
        };
        if inject().is_none() {
            return false;
        }
    }

    for _ in 0..max_attempts {
        let defined = js_sys::Reflect::get(&window, &JsValue::from_str(global_name))
            .ok()
            .and_then(|val| val.dyn_ref::<js_sys::Function>().map(|_| ()))
            .is_some();
        if defined {
            return true;
        }

        let timeout = js_sys::Promise::new(&mut |resolve, _| {
            let _ = window
                .set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, POLL_INTERVAL_MS);
        });
        if wasm_bindgen_futures::JsFuture::from(timeout).await.is_err() {
            return false;
        }
    }

    web_sys::console::error_1(&JsValue::from_str(&format!(
        "{global_name} still undefined after polling — {src} likely failed to load \
         (check the Network tab for a 404 or MIME error)."
    )));
    false
}

// CodeMirror interop
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = createEditor)]
    pub fn js_create_editor(
        element_id: &str,
        initial_content: &str,
        on_change: Option<&js_sys::Function>,
        options: JsValue,
    );
    // The four below are `catch`: the editor bundle loads lazily, and an uncaught call before it
    // has defined them throws into wasm and kills the app (leaving Journal early did). An `Err`
    // means there is no editor yet, so nothing to update, destroy or flush.
    #[wasm_bindgen(js_name = setEditorContent, catch)]
    pub fn js_set_editor_content(content: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = destroyEditor, catch)]
    pub fn js_destroy_editor() -> Result<(), JsValue>;
    // #344: stamp the final in-progress journal line right now and return the
    // resulting content. Called from the app's background/page-hide handler so a
    // written-but-never-left line is stamped + persisted before a swiped-away
    // app is killed (blur/destroy don't fire reliably on Android background).
    #[wasm_bindgen(js_name = flushEditorTimestamps, catch)]
    pub fn js_flush_editor_timestamps() -> Result<String, JsValue>;
    #[wasm_bindgen(js_name = markClean, catch)]
    pub fn js_mark_editor_clean() -> Result<(), JsValue>;
    // Sticky "user has edited this editor instance" — survives autosave's
    // markClean, unlike `isDirty`. `catch` so a call before the editor bundle
    // has defined `window.editorEvents` returns Err (→ treated as false) instead
    // of throwing. Used to freeze live sync-refresh once the user starts editing.
    #[wasm_bindgen(js_namespace = ["window", "editorEvents"], js_name = everDirty, catch)]
    pub fn js_editor_ever_dirty() -> Result<bool, JsValue>;
}

// --- Internal Invoke Helpers ---

// Every backend call funnels through the three helpers below, so their `Err` paths alone
// feed `diagnostics::record_invoke_failure`. Mock builds record nothing (they never reach
// these). A failed `submit_feedback` records itself and a retry carries it; the ring bounds it.

/// How long the helpers keep retrying a call the backend was not yet ready for.
///
/// A deadline, not an attempt count: `setup()` reaching `manage(AppState)` scales with the event
/// log. 10 s is far past a healthy boot yet bounded, so a dead backend still fails open.
#[cfg(not(feature = "mock"))]
const BOOT_RETRY_DEADLINE_MS: f64 = 10_000.0;

/// A rejected invoke as the text the backend sent. Tauri rejects with the command's error
/// string; debug-formatting it wrapped every message the user saw in `JsValue("…")`.
#[cfg(not(feature = "mock"))]
fn invoke_error(e: wasm_bindgen::JsValue) -> String {
    e.as_string().unwrap_or_else(|| format!("{e:?}"))
}

/// Tauri refused before dispatch because `AppState` is not managed yet, so the command provably
/// never ran: that is what makes a retry safe even for a mutating command (see [`invoke_timed`]).
#[cfg(not(feature = "mock"))]
fn backend_not_ready(err: &str) -> bool {
    err.contains("state not managed")
}

/// Backoff for the next boot retry, or `None` once the deadline has passed.
/// 50ms doubling to a 800ms ceiling — short enough that winning the race early
/// costs almost nothing, capped so a long boot does not spin.
#[cfg(not(feature = "mock"))]
fn next_boot_retry_delay(attempt: u32, started_ms: f64) -> Option<i32> {
    if js_sys::Date::now() - started_ms >= BOOT_RETRY_DEADLINE_MS {
        return None;
    }
    Some(50 << attempt.min(4))
}

#[cfg(not(feature = "mock"))]
async fn invoke<T: serde::de::DeserializeOwned>(
    cmd: &str,
    args: &impl serde::Serialize,
) -> Result<T, String> {
    let started = js_sys::Date::now();
    let mut attempt = 0u32;
    loop {
        let result: Result<T, String> = async {
            let args_js =
                serde_wasm_bindgen::to_value(args).map_err(|e| format!("serialize args: {e}"))?;
            let promise = tauri_invoke(cmd, args_js);
            let result = wasm_bindgen_futures::JsFuture::from(promise)
                .await
                .map_err(invoke_error)?;
            serde_wasm_bindgen::from_value(result).map_err(|e| format!("deserialize result: {e}"))
        }
        .await;

        match result {
            Ok(value) => {
                if attempt > 0 {
                    crate::diagnostics::record_invoke_recovery(
                        cmd,
                        attempt,
                        js_sys::Date::now() - started,
                    );
                }
                return Ok(value);
            }
            Err(e) => {
                if backend_not_ready(&e)
                    && let Some(delay) = next_boot_retry_delay(attempt, started)
                {
                    attempt += 1;
                    crate::timer::sleep_ms(delay).await;
                    continue;
                }
                crate::diagnostics::record_invoke_failure(cmd, &e);
                return Err(e);
            }
        }
    }
}

#[cfg(not(feature = "mock"))]
async fn invoke_unit(cmd: &str, args: &impl serde::Serialize) -> Result<(), String> {
    let started = js_sys::Date::now();
    let mut attempt = 0u32;
    loop {
        let result: Result<(), String> = async {
            let args_js =
                serde_wasm_bindgen::to_value(args).map_err(|e| format!("serialize args: {e}"))?;
            let promise = tauri_invoke(cmd, args_js);
            wasm_bindgen_futures::JsFuture::from(promise)
                .await
                .map_err(invoke_error)?;
            Ok(())
        }
        .await;

        match result {
            Ok(()) => {
                if attempt > 0 {
                    crate::diagnostics::record_invoke_recovery(
                        cmd,
                        attempt,
                        js_sys::Date::now() - started,
                    );
                }
                return Ok(());
            }
            Err(e) => {
                if backend_not_ready(&e)
                    && let Some(delay) = next_boot_retry_delay(attempt, started)
                {
                    attempt += 1;
                    crate::timer::sleep_ms(delay).await;
                    continue;
                }
                crate::diagnostics::record_invoke_failure(cmd, &e);
                return Err(e);
            }
        }
    }
}

/// `invoke`, but bounded: resolves to `Err` if the promise has not settled
/// within `timeout_ms`.
///
/// Use it for anything fired during boot: an invoke sent before the native IPC handler is
/// ready is dropped and never settles, which has hung boot and frozen the timezone at UTC.
/// Racing a `setTimeout` turns that into an ordinary `Err` to retry or fail open on.
#[cfg(not(feature = "mock"))]
async fn invoke_timed<T: serde::de::DeserializeOwned>(
    cmd: &str,
    args: &impl serde::Serialize,
    timeout_ms: i32,
) -> Result<T, String> {
    let started = js_sys::Date::now();
    let mut attempt = 0u32;
    loop {
        let outcome: Result<T, String> = async {
            let args_js =
                serde_wasm_bindgen::to_value(args).map_err(|e| format!("serialize args: {e}"))?;
            let invoke_promise = tauri_invoke(cmd, args_js);

            // A promise that rejects once `timeout_ms` elapses. `once_into_js` keeps
            // the callback alive until it fires exactly once (no `forget` leak).
            let timeout_promise = js_sys::Promise::new(&mut |_resolve, reject| {
                let cb = Closure::once_into_js(move || {
                    let _ = reject.call1(&JsValue::NULL, &JsValue::from_str("__ipc_timeout__"));
                });
                if let Some(win) = web_sys::window() {
                    let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(
                        cb.unchecked_ref(),
                        timeout_ms,
                    );
                }
            });

            // Whichever settles first wins; a never-settling invoke loses to the timeout.
            let race =
                js_sys::Promise::race(&js_sys::Array::of2(&invoke_promise, &timeout_promise));
            let result = wasm_bindgen_futures::JsFuture::from(race)
                .await
                .map_err(invoke_error)?;
            serde_wasm_bindgen::from_value(result).map_err(|e| format!("deserialize result: {e}"))
        }
        .await;

        match outcome {
            Ok(value) => {
                if attempt > 0 {
                    crate::diagnostics::record_invoke_recovery(
                        cmd,
                        attempt,
                        js_sys::Date::now() - started,
                    );
                }
                return Ok(value);
            }
            Err(e) => {
                // Both signatures are the same boot race seen from either side of the
                // window: `state not managed` is Tauri refusing before dispatch,
                // `__ipc_timeout__` is the invoke being dropped before the native IPC
                // handler existed. Retrying `__ipc_timeout__` is safe here and only
                // here — this helper is documented as boot-only and its callers are
                // reads. A timeout does not prove the command did not run, so the
                // untimed helpers deliberately do not retry on it.
                if (backend_not_ready(&e) || e.contains("__ipc_timeout__"))
                    && let Some(delay) = next_boot_retry_delay(attempt, started)
                {
                    attempt += 1;
                    crate::timer::sleep_ms(delay).await;
                    continue;
                }
                // A timeout that outlives the deadline surfaces as `__ipc_timeout__`
                // in the buffer, which is the signature of the boot-race this helper
                // exists for — worth recognising on sight in a report.
                crate::diagnostics::record_invoke_failure(cmd, &e);
                return Err(e);
            }
        }
    }
}

// -----------------------------------------------------------------------------
// Journal entries (date-keyed, one-per-day)
// -----------------------------------------------------------------------------

pub async fn invoke_create_journal_entry(
    date: &str,
    raw_text: &str,
) -> Result<JournalEntryItem, String> {
    #[cfg(feature = "mock")]
    {
        let now = chrono::Utc::now().to_rfc3339();
        Ok(JournalEntryItem {
            id: date.to_string(),
            journal_id: format!("mock-journal-{date}"),
            date: date.to_string(),
            raw_text: raw_text.to_string(),
            tags: vec![],
            summary: None,
            closed: false,
            complete: false,
            created_at: now.clone(),
            updated_at: now,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            date: &'a str,
            raw_text: &'a str,
            legacy_properties: Option<serde_json::Value>,
        }
        invoke(
            "create_journal_entry",
            &Args {
                date,
                raw_text,
                legacy_properties: None,
            },
        )
        .await
    }
}

pub async fn invoke_update_journal_entry(journal_id: &str, raw_text: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (journal_id, raw_text);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            journal_id: &'a str,
            raw_text: &'a str,
        }
        invoke_unit(
            "update_journal_entry",
            &Args {
                journal_id,
                raw_text,
            },
        )
        .await
    }
}

pub async fn invoke_close_journal_entry(journal_id: &str, trigger: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (journal_id, trigger);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            journal_id: &'a str,
            trigger: &'a str,
        }
        invoke_unit(
            "close_journal_entry",
            &Args {
                journal_id,
                trigger,
            },
        )
        .await
    }
}

pub async fn invoke_reopen_journal_entry(journal_id: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = journal_id;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            journal_id: &'a str,
        }
        invoke_unit("reopen_journal_entry", &Args { journal_id }).await
    }
}

pub async fn invoke_get_journal_by_date(date: &str) -> Result<Option<JournalEntryItem>, String> {
    #[cfg(feature = "mock")]
    {
        let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
        if date == today {
            let now = chrono::Utc::now().to_rfc3339();
            Ok(Some(JournalEntryItem {
                id: today.clone(),
                journal_id: "mock-journal-today".to_string(),
                date: today,
                raw_text: "# Today\n\nFeeling productive. Working on the Blue Topaz UI shell."
                    .to_string(),
                tags: vec!["journal".to_string()],
                summary: None,
                closed: false,
                complete: false,
                created_at: now.clone(),
                updated_at: now,
            }))
        } else {
            Ok(None)
        }
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            date: &'a str,
        }
        invoke("get_journal_by_date", &Args { date }).await
    }
}

pub async fn invoke_list_journal_day_stats(
    from_date: &str,
    to_date: &str,
) -> Result<Vec<JournalDayStat>, String> {
    #[cfg(feature = "mock")]
    {
        let _ = (from_date, to_date);
        // Four recent days, chosen to exercise every channel the calendar
        // encodes so a mock run can actually show the design: fill intensity
        // (word volume), the complete glyph, and the closed ring.
        let today = chrono::Utc::now().date_naive();
        let day = |n: u64| {
            (today - chrono::Days::new(n))
                .format("%Y-%m-%d")
                .to_string()
        };
        let words = |n: usize| "word ".repeat(n);
        Ok(vec![
            // Today: light fill, no glyph — started writing, nothing finished.
            JournalDayStat {
                date: day(0),
                complete: false,
                closed: false,
                raw_text: words(120),
            },
            // Complete AND closed, heavy fill — the healthy finished day.
            JournalDayStat {
                date: day(1),
                complete: true,
                closed: true,
                raw_text: words(600),
            },
            // Complete but still OPEN on a past day — the anomaly the ring
            // exists to surface (auto-close should have caught this one).
            JournalDayStat {
                date: day(2),
                complete: true,
                closed: false,
                raw_text: words(300),
            },
            // Mid fill, nothing finished.
            JournalDayStat {
                date: day(3),
                complete: false,
                closed: false,
                raw_text: words(260),
            },
        ])
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            from_date: &'a str,
            to_date: &'a str,
        }
        invoke("list_journal_day_stats", &Args { from_date, to_date }).await
    }
}

// -----------------------------------------------------------------------------
// Generic notes (id-keyed, user-titled, free-form)
// -----------------------------------------------------------------------------

pub async fn invoke_create_generic_note(
    title: &str,
    raw_text: &str,
) -> Result<GenericNoteItem, String> {
    #[cfg(feature = "mock")]
    {
        let now = chrono::Utc::now().to_rfc3339();
        Ok(GenericNoteItem {
            id: "mock-new".to_string(),
            title: title.to_string(),
            raw_text: raw_text.to_string(),
            tags: vec![],
            summary: None,
            created_at: now.clone(),
            updated_at: now,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            title: &'a str,
            raw_text: &'a str,
            legacy_properties: Option<serde_json::Value>,
        }
        invoke(
            "create_generic_note",
            &Args {
                title,
                raw_text,
                legacy_properties: None,
            },
        )
        .await
    }
}

pub async fn invoke_update_generic_note(note_id: &str, raw_text: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (note_id, raw_text);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            note_id: &'a str,
            raw_text: &'a str,
        }
        invoke_unit("update_generic_note", &Args { note_id, raw_text }).await
    }
}

pub async fn invoke_rename_generic_note(note_id: &str, title: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (note_id, title);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            note_id: &'a str,
            title: &'a str,
        }
        invoke_unit("rename_generic_note", &Args { note_id, title }).await
    }
}

pub async fn invoke_get_generic_note(id: &str) -> Result<GenericNoteItem, String> {
    #[cfg(feature = "mock")]
    {
        let _ = id;
        let now = chrono::Utc::now().to_rfc3339();
        Ok(GenericNoteItem {
            id: id.to_string(),
            title: "Mock Note".to_string(),
            raw_text: "# Mock\n\nFetched by id.".to_string(),
            tags: vec![],
            summary: None,
            created_at: now.clone(),
            updated_at: now,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            id: &'a str,
        }
        invoke("get_generic_note", &Args { id }).await
    }
}

pub async fn invoke_list_generic_notes() -> Result<Vec<GenericNoteItem>, String> {
    #[cfg(feature = "mock")]
    {
        let now = chrono::Utc::now().to_rfc3339();
        Ok(vec![
            GenericNoteItem {
                id: "n1".into(),
                title: "UI Workflow".into(),
                raw_text: "## Workflow Notes\n- dx serve + Playwright MCP\n- mock feature flag"
                    .into(),
                tags: vec!["process".into()],
                summary: Some("UI development workflow for Cycle 2.".into()),
                created_at: now.clone(),
                updated_at: now.clone(),
            },
            GenericNoteItem {
                id: "n2".into(),
                title: "Meeting Ideas".into(),
                raw_text: "Random thoughts captured during standup.".into(),
                tags: vec![],
                summary: None,
                created_at: now.clone(),
                updated_at: now,
            },
        ])
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_generic_notes", &Args {}).await
    }
}

pub async fn invoke_search_generic_notes(query: &str) -> Result<Vec<GenericNoteItem>, String> {
    #[cfg(feature = "mock")]
    {
        if query.trim().is_empty() {
            return Ok(vec![]);
        }
        let q = query.to_lowercase();
        let notes = invoke_list_generic_notes().await?;
        Ok(notes
            .into_iter()
            .filter(|n| {
                n.title.to_lowercase().contains(&q) || n.raw_text.to_lowercase().contains(&q)
            })
            .collect())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            query: &'a str,
        }
        invoke("search_generic_notes", &Args { query }).await
    }
}

// -----------------------------------------------------------------------------
// LLM processing (routes via aggregate_id — works for either journal or generic)
// -----------------------------------------------------------------------------

// Retained intentionally: the "AI Analyze" button UI was removed
// but the backend `process_note_llm` effect is kept for a future non-button
// analysis trigger. `allow(dead_code)` until that new surface calls it.
#[allow(dead_code)]
pub async fn invoke_process_note_llm(aggregate_id: &str) -> Result<LlmResult, String> {
    #[cfg(feature = "mock")]
    {
        let _ = aggregate_id;
        Ok(LlmResult {
            tags: vec!["derived-tag".into(), "ai-insight".into()],
            tasks: vec![TaskResult {
                description: "This is a mock task from AI".into(),
                priority: "high".into(),
            }],
            dates: vec![],
            expenses: vec![],
            summary: Some("This is a mock AI summary of your note.".into()),
            warnings: vec![],
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            aggregate_id: &'a str,
        }
        invoke("process_note_llm", &Args { aggregate_id }).await
    }
}

// -----------------------------------------------------------------------------
// Routine groups
// -----------------------------------------------------------------------------

pub async fn invoke_list_routine_groups() -> Result<Vec<RoutineGroup>, String> {
    #[cfg(feature = "mock")]
    {
        let now = chrono::Utc::now().to_rfc3339();
        Ok(vec![
            RoutineGroup {
                id: "rg1".into(),
                name: "Morning Ritual".into(),
                frequency: "daily".into(),
                order_num: 0,
                removed: false,
                created_at: now.clone(),
                updated_at: now.clone(),
            },
            RoutineGroup {
                id: "rg2".into(),
                name: "Weekly Review".into(),
                frequency: "weekly".into(),
                order_num: 1,
                removed: false,
                created_at: now.clone(),
                updated_at: now,
            },
        ])
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_routine_groups", &Args {}).await
    }
}

pub async fn invoke_create_routine_group(
    name: &str,
    frequency: &str,
    order: u32,
) -> Result<RoutineGroup, String> {
    #[cfg(feature = "mock")]
    {
        let now = chrono::Utc::now().to_rfc3339();
        Ok(RoutineGroup {
            id: "new-mock".into(),
            name: name.into(),
            frequency: frequency.into(),
            order_num: order as i64,
            removed: false,
            created_at: now.clone(),
            updated_at: now,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            name: &'a str,
            frequency: &'a str,
            order: u32,
        }
        invoke(
            "create_routine_group",
            &Args {
                name,
                frequency,
                order,
            },
        )
        .await
    }
}

pub async fn invoke_reorder_routine_groups(orderings: &serde_json::Value) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = orderings;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            orderings: &'a serde_json::Value,
        }
        invoke_unit("reorder_routine_groups", &Args { orderings }).await
    }
}

pub async fn invoke_remove_routine_group(group_id: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = group_id;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            group_id: &'a str,
        }
        invoke_unit("remove_routine_group", &Args { group_id }).await
    }
}

// -----------------------------------------------------------------------------
// Routine items
// -----------------------------------------------------------------------------

pub async fn invoke_list_routine_items(group_id: &str) -> Result<Vec<RoutineItem>, String> {
    #[cfg(feature = "mock")]
    {
        let gid = group_id.to_string();
        Ok(vec![
            RoutineItem {
                id: "i1".into(),
                group_id: gid.clone(),
                name: "Glass of water".into(),
                estimated_duration_min: 1,
                order_num: 0,
                removed: false,
            },
            RoutineItem {
                id: "i2".into(),
                group_id: gid,
                name: "Meditation".into(),
                estimated_duration_min: 10,
                order_num: 1,
                removed: false,
            },
        ])
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            group_id: &'a str,
        }
        invoke("list_routine_items", &Args { group_id }).await
    }
}

pub async fn invoke_add_routine_item(
    group_id: &str,
    name: &str,
    duration_min: u32,
    order: u32,
) -> Result<RoutineItem, String> {
    #[cfg(feature = "mock")]
    {
        Ok(RoutineItem {
            id: "new-item".into(),
            group_id: group_id.to_string(),
            name: name.into(),
            estimated_duration_min: duration_min as i64,
            order_num: order as i64,
            removed: false,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            group_id: &'a str,
            name: &'a str,
            duration_min: u32,
            order: u32,
        }
        invoke(
            "add_routine_item",
            &Args {
                group_id,
                name,
                duration_min,
                order,
            },
        )
        .await
    }
}

pub async fn invoke_modify_routine_item(
    item_id: &str,
    changes: &serde_json::Value,
) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (item_id, changes);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            item_id: &'a str,
            changes: &'a serde_json::Value,
        }
        invoke_unit("modify_routine_item", &Args { item_id, changes }).await
    }
}

pub async fn invoke_remove_routine_item(item_id: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = item_id;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            item_id: &'a str,
        }
        invoke_unit("remove_routine_item", &Args { item_id }).await
    }
}

// -----------------------------------------------------------------------------
// Completions and undos
// -----------------------------------------------------------------------------

pub async fn invoke_complete_routine_item(
    item_id: &str,
    group_id: &str,
    date: &str,
) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (item_id, group_id, date);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            item_id: &'a str,
            group_id: &'a str,
            date: &'a str,
        }
        invoke_unit(
            "complete_routine_item",
            &Args {
                item_id,
                group_id,
                date,
            },
        )
        .await
    }
}

pub async fn invoke_undo_completion(item_id: &str, date: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (item_id, date);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            item_id: &'a str,
            date: &'a str,
        }
        invoke_unit("undo_completion", &Args { item_id, date }).await
    }
}

pub async fn invoke_skip_routine_item(
    item_id: &str,
    group_id: &str,
    date: &str,
    reason: Option<&str>,
) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (item_id, group_id, date, reason);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            item_id: &'a str,
            group_id: &'a str,
            date: &'a str,
            reason: Option<&'a str>,
        }
        invoke_unit(
            "skip_routine_item",
            &Args {
                item_id,
                group_id,
                date,
                reason,
            },
        )
        .await
    }
}

pub async fn invoke_undo_skip(item_id: &str, date: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (item_id, date);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            item_id: &'a str,
            date: &'a str,
        }
        invoke_unit("undo_skip", &Args { item_id, date }).await
    }
}

pub async fn invoke_get_completions_for_date(
    group_id: &str,
    date: &str,
) -> Result<Vec<CompletionEntry>, String> {
    #[cfg(feature = "mock")]
    {
        let _ = (group_id, date);
        Ok(vec![CompletionEntry {
            id: "c1".into(),
            item_id: "i1".into(),
            group_id: group_id.to_string(),
            date: date.to_string(),
            skipped: false,
            reason: None,
            inferred: Some(true),
            source_line: Some("07:40 meditated for ten minutes".into()),
        }])
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            group_id: &'a str,
            date: &'a str,
        }
        invoke("get_completions_for_date", &Args { group_id, date }).await
    }
}

pub async fn invoke_get_routine_history(
    group_id: &str,
    days: u32,
) -> Result<Vec<CompletionEntry>, String> {
    #[cfg(feature = "mock")]
    {
        let _ = (group_id, days);
        Ok(vec![])
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            group_id: &'a str,
            days: u32,
        }
        invoke("get_routine_history", &Args { group_id, days }).await
    }
}

// -----------------------------------------------------------------------------
// Destructive wipe
// -----------------------------------------------------------------------------

pub async fn invoke_wipe_all_data(confirmation: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = confirmation;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            confirmation: &'a str,
        }
        invoke_unit("wipe_all_data", &Args { confirmation }).await
    }
}

// -----------------------------------------------------------------------------
// Sync and settings
// -----------------------------------------------------------------------------

pub async fn invoke_get_sync_info() -> Result<SyncInfo, String> {
    #[cfg(feature = "mock")]
    {
        Ok(SyncInfo {
            server_url: "https://demo.example.com".into(),
            device_id: "DEMO-DEVICE-01".into(),
            has_server_token: true,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("get_sync_info", &Args {}).await
    }
}

pub async fn invoke_trigger_sync() -> Result<SyncStatus, String> {
    #[cfg(feature = "mock")]
    {
        Ok(SyncStatus {
            pulled: 5,
            pushed: 2,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("trigger_sync", &Args {}).await
    }
}

pub async fn invoke_update_server_url(server_url: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = server_url;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            server_url: &'a str,
        }
        invoke_unit("update_server_url", &Args { server_url }).await
    }
}

/// Dry run for the Obsidian export — the files it would overwrite.
pub async fn invoke_preview_obsidian_export(target: &str) -> Result<ExportPreview, String> {
    #[cfg(feature = "mock")]
    {
        Ok(ExportPreview {
            target: target.to_string(),
            would_overwrite: vec![
                "journal/2026-08-01.md".into(),
                "notes/Reading List.md".into(),
            ],
            overwrite_count: 2,
            total_files: 12,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            target: &'a str,
        }
        invoke("preview_obsidian_export", &Args { target }).await
    }
}

/// Set (or clear, with an empty string) this device's bearer token for the box.
pub async fn invoke_update_server_token(server_token: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = server_token;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            server_token: &'a str,
        }
        invoke_unit("update_server_token", &Args { server_token }).await
    }
}

/// Track D (Phase 2.6) background sync status — returns the full
/// `SyncStatusSnapshot` as surfaced by `core::sync::StatusReporter`.
/// Mock path returns the default (Idle, 0 retries, no error).
pub async fn invoke_get_sync_status() -> Result<SyncStatusSnapshot, String> {
    #[cfg(feature = "mock")]
    {
        Ok(SyncStatusSnapshot::default())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("get_sync_status", &Args {}).await
    }
}

// -----------------------------------------------------------------------------
// Timezone
// -----------------------------------------------------------------------------

pub async fn invoke_get_timezone() -> Result<TimezoneInfo, String> {
    #[cfg(feature = "mock")]
    {
        Ok(TimezoneInfo {
            timezone: "UTC".to_string(),
            is_override: false,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("get_timezone", &Args {}).await
    }
}

pub async fn invoke_update_timezone(timezone: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = timezone;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            timezone: &'a str,
        }
        invoke_unit("update_timezone", &Args { timezone }).await
    }
}

/// Read the persisted continuity blob; empty means nothing persisted (always, under mock).
/// Bounded by `timeout_ms` for [`invoke_timed`]'s dropped-invoke reason: unbounded, this was
/// the fresh-install "Loading…" hang.
pub async fn invoke_get_workspace_timed(timeout_ms: i32) -> Result<String, String> {
    #[cfg(feature = "mock")]
    {
        let _ = timeout_ms;
        Ok(String::new())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke_timed("get_workspace", &Args {}, timeout_ms).await
    }
}

/// The user's timezone, bounded like `invoke_get_workspace_timed`.
///
/// Fired during boot, so it is exposed to the dropped-invoke race described on
/// `invoke_timed`. Using the plain `invoke` here is what left `tz_signal` at
/// `Tz::UTC` for the whole session on Android and filed every evening journal
/// entry under tomorrow's date.
pub async fn invoke_get_timezone_timed(timeout_ms: i32) -> Result<TimezoneInfo, String> {
    #[cfg(feature = "mock")]
    {
        let _ = timeout_ms;
        Ok(TimezoneInfo {
            timezone: "UTC".to_string(),
            is_override: false,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke_timed("get_timezone", &Args {}, timeout_ms).await
    }
}

/// Persist the continuity-store blob to disk (1.8a). Mock is a no-op.
pub async fn invoke_save_workspace(json: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = json;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            json: &'a str,
        }
        invoke_unit("save_workspace", &Args { json }).await
    }
}

/// Base currency used by dashboard / accounts FX aggregation (Phase 7.3).
pub async fn invoke_get_runtime_profile() -> Result<crate::types::RuntimeProfile, String> {
    #[cfg(feature = "mock")]
    {
        // Mock builds are non-production by definition — there is no backend at
        // all — so the banner shows in UI-development runs too. That is wanted:
        // a screenshot taken from a mock build should be self-identifying.
        Ok(crate::types::RuntimeProfile {
            non_production: true,
            data_dir: "(mock build — no backend)".to_string(),
            server_url: "(none)".to_string(),
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("get_runtime_profile", &Args {}).await
    }
}

/// Build + installation identity for the capture modal's context list.
pub async fn invoke_get_app_context() -> Result<crate::types::AppContext, String> {
    #[cfg(feature = "mock")]
    {
        Ok(crate::types::AppContext {
            app_version: "0.0.0-mock".to_string(),
            platform: "web".to_string(),
            device_id: "mock-device".to_string(),
            server_url: "(none)".to_string(),
            non_production: true,
            data_dir: "(mock build — no backend)".to_string(),
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("get_app_context", &Args {}).await
    }
}

/// File one problem report. Returns its id.
///
/// The context arguments are exactly the fields the frontend alone can know.
/// Build, device and sync target are filled in by the backend, which cannot be
/// stale about them in the way a long-open frontend can.
pub async fn invoke_submit_feedback(
    body: &str,
    screen: Option<&str>,
    screen_ref: Option<&str>,
    screen_data: Option<&str>,
    recent_errors: &[String],
) -> Result<String, String> {
    #[cfg(feature = "mock")]
    {
        // Deliberately does NOT accumulate reports: the mock is for looking at
        // the UI, and a fake report list would be state the browser loop invents
        // and the device does not have — the behavioural-drift trap this file's
        // header warns about.
        let _ = (body, screen, screen_ref, screen_data, recent_errors);
        Ok("01MOCKFEEDBACKID0000000000".to_string())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            body: &'a str,
            screen: Option<&'a str>,
            screen_ref: Option<&'a str>,
            screen_data: Option<&'a str>,
            recent_errors: &'a [String],
        }
        invoke(
            "submit_feedback",
            &Args {
                body,
                screen,
                screen_ref,
                screen_data,
                recent_errors,
            },
        )
        .await
    }
}

pub async fn invoke_get_base_currency() -> Result<String, String> {
    #[cfg(feature = "mock")]
    {
        Ok("CAD".to_string())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("get_base_currency", &Args {}).await
    }
}

pub async fn invoke_update_base_currency(currency: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = currency;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            currency: &'a str,
        }
        invoke_unit("update_base_currency", &Args { currency }).await
    }
}

// -----------------------------------------------------------------------------
// Configuration — the shared (event-sourced) and per-device layers
// -----------------------------------------------------------------------------

use crate::types::{ConfigEntry, ConfigValue};

/// `get_config`, bounded — the boot-path variant.
///
/// Fired during boot, so exposed to [`invoke_timed`]'s dropped-invoke race: unbounded,
/// `features_ready` stays false and the splash never lifts (the desktop post-update hang).
pub async fn invoke_get_config_timed(timeout_ms: i32) -> Result<Vec<ConfigEntry>, String> {
    #[cfg(feature = "mock")]
    {
        let _ = timeout_ms;
        invoke_get_config().await
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke_timed("get_config", &Args {}, timeout_ms).await
    }
}

pub async fn invoke_get_config() -> Result<Vec<ConfigEntry>, String> {
    #[cfg(feature = "mock")]
    {
        use crate::types::{ConfigGroup, ConfigLayer};
        const CHECK_IN_PROMPT: &str = "Review anything you concluded about me that is now due \
            for re-examination, and tell me what still holds and what does not. Judge each \
            against what I have written since you concluded it, most recent first. For each \
            one that no longer holds, propose retiring it. Do not draw new conclusions.";
        // Every key at its built-in default — the state a fresh install is in,
        // which is also the state the headless UI checks should render.
        // `on` is a parameter rather than a constant so a browser session can
        // represent a switched-off feature: flip one to `false` here to see the
        // hidden-tab and hidden-section states without a backend.
        let feature = |key: &str, label: &str, on: bool| ConfigEntry {
            key: key.to_string(),
            label: label.to_string(),
            group: ConfigGroup::Features,
            effective: ConfigValue::Bool(on),
            layer: if on {
                ConfigLayer::Default
            } else {
                ConfigLayer::Global
            },
            global: (!on).then_some(ConfigValue::Bool(false)),
            device: None,
            default: ConfigValue::Bool(true),
            applies_immediately: false,
            choices: None,
            int_range: None,
        };
        // The keys the Settings home summarises, at their defaults.
        let plain = |key: &str, label: &str, group: ConfigGroup, value: ConfigValue| ConfigEntry {
            key: key.to_string(),
            label: label.to_string(),
            group,
            effective: value.clone(),
            layer: ConfigLayer::Default,
            global: None,
            device: None,
            default: value,
            applies_immediately: true,
            choices: None,
            int_range: None,
        };
        Ok(vec![
            plain(
                "notify.quiet_start",
                "Quiet hours start (hour)",
                ConfigGroup::Notifications,
                ConfigValue::Int(22),
            ),
            plain(
                "notify.quiet_end",
                "Quiet hours end (hour)",
                ConfigGroup::Notifications,
                ConfigValue::Int(8),
            ),
            plain(
                "planning.bedtime",
                "Bedtime",
                ConfigGroup::Planning,
                ConfigValue::Text("23:30".to_string()),
            ),
            plain(
                "assistant.check_in",
                "Daily check-in",
                ConfigGroup::Assistant,
                ConfigValue::Bool(false),
            ),
            plain(
                "assistant.check_in_hour",
                "Check-in hour",
                ConfigGroup::Assistant,
                ConfigValue::Int(7),
            ),
            plain(
                "assistant.max_turns",
                "Assistant turn budget",
                ConfigGroup::Assistant,
                ConfigValue::Int(15),
            ),
            feature("feature.journal", "Journal", true),
            feature("feature.notes", "Notes", true),
            feature("feature.routines", "Routines", true),
            feature("feature.finances", "Finances", true),
            feature("feature.auto_import", "Auto-import", true),
            feature("feature.llm", "LLM", true),
            ConfigEntry {
                key: "appearance.theme".to_string(),
                label: "Theme".to_string(),
                group: ConfigGroup::Appearance,
                effective: ConfigValue::Text("dark".to_string()),
                layer: ConfigLayer::Default,
                global: None,
                device: None,
                default: ConfigValue::Text("dark".to_string()),
                applies_immediately: true,
                choices: Some(vec![
                    "dark".to_string(),
                    "light".to_string(),
                    "system".to_string(),
                ]),
                int_range: None,
            },
            ConfigEntry {
                key: "appearance.accent".to_string(),
                label: "Accent".to_string(),
                group: ConfigGroup::Appearance,
                effective: ConfigValue::Text("blue".to_string()),
                layer: ConfigLayer::Default,
                global: None,
                device: None,
                default: ConfigValue::Text("blue".to_string()),
                applies_immediately: true,
                choices: Some(
                    ["blue", "violet", "teal", "green", "amber", "rose"]
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect(),
                ),
                int_range: None,
            },
            // A long free-text value, so the viewport sweep can see a row that
            // once made Settings three screens wide on the phone.
            ConfigEntry {
                key: "assistant.check_in_prompt".to_string(),
                label: "Check-in prompt".to_string(),
                group: ConfigGroup::Assistant,
                effective: ConfigValue::Text(CHECK_IN_PROMPT.to_string()),
                layer: ConfigLayer::Default,
                global: None,
                device: None,
                default: ConfigValue::Text(CHECK_IN_PROMPT.to_string()),
                applies_immediately: true,
                choices: None,
                int_range: None,
            },
        ])
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("get_config", &Args {}).await
    }
}

/// Set the shared value for one key. `None` clears it back to the built-in
/// default.
pub async fn invoke_set_global_config(key: &str, value: Option<ConfigValue>) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (key, value);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            key: &'a str,
            value: Option<ConfigValue>,
        }
        invoke_unit("set_global_config", &Args { key, value }).await
    }
}

/// Set this device's override for one key. `None` clears it, so the device goes
/// back to following the shared layer.
pub async fn invoke_set_device_override(
    key: &str,
    value: Option<ConfigValue>,
) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (key, value);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            key: &'a str,
            value: Option<ConfigValue>,
        }
        invoke_unit("set_device_override", &Args { key, value }).await
    }
}

// -----------------------------------------------------------------------------
// Record types — the declared shape of a record
// -----------------------------------------------------------------------------

use crate::types::RecordType;

/// Fetch one record type's declaration.
///
/// Called at use-time, not from a boot snapshot: a property the user just added
/// should appear without a relaunch.
pub async fn invoke_get_record_type(name: &str) -> Result<RecordType, String> {
    #[cfg(feature = "mock")]
    {
        use crate::types::{Identity, PropertyDecl, PropertyKind};
        // The reflective preset — what an install that predates record types
        // falls back to, and therefore what the headless UI checks should draw.
        let prop = |key: &str, label: &str| PropertyDecl {
            key: key.to_string(),
            label: label.to_string(),
            kind: PropertyKind::Text,
            required: true,
        };
        Ok(RecordType {
            name: name.to_string(),
            identity: Identity::Date,
            auto_close: true,
            properties: vec![
                prop("homework_for_life", "Homework for life"),
                prop("grateful_for", "Grateful for"),
                prop("learnt_today", "Learnt today"),
            ],
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            name: &'a str,
        }
        invoke("get_record_type", &Args { name }).await
    }
}

// -----------------------------------------------------------------------------
// Obsidian import / export
// -----------------------------------------------------------------------------

use crate::types::{AcceptedImportRow, ExportSummary, ImportCommitSummary, ImportPreviewSummary};

pub async fn invoke_preview_import(root: &str) -> Result<ImportPreviewSummary, String> {
    #[cfg(feature = "mock")]
    {
        use crate::types::ImportPreviewRow;
        let _ = root;
        Ok(ImportPreviewSummary {
            root: root.to_string(),
            rows: vec![
                ImportPreviewRow {
                    path: "/mock/vault/Daily/2026-04-21.md".into(),
                    relative_path: "Daily/2026-04-21.md".into(),
                    kind: "journal".into(),
                    key: "2026-04-21".into(),
                    tags: vec!["daily_note".into()],
                    body_preview: "yesterday was a great day".into(),
                    body_len: 128,
                    has_legacy_properties: false,
                    error: None,
                },
                ImportPreviewRow {
                    path: "/mock/vault/Notes/Ideas.md".into(),
                    relative_path: "Notes/Ideas.md".into(),
                    kind: "generic".into(),
                    key: "Ideas".into(),
                    tags: vec!["brainstorm".into()],
                    body_preview: "ideas worth trying".into(),
                    body_len: 200,
                    has_legacy_properties: true,
                    error: None,
                },
            ],
            journal_count: 1,
            generic_count: 1,
            error_count: 0,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            root: &'a str,
        }
        invoke("preview_import", &Args { root }).await
    }
}

pub async fn invoke_commit_import(
    rows: Vec<AcceptedImportRow>,
) -> Result<ImportCommitSummary, String> {
    #[cfg(feature = "mock")]
    {
        let journal_created = rows.iter().filter(|r| r.kind == "journal").count();
        let generic_created = rows.iter().filter(|r| r.kind == "generic").count();
        Ok(ImportCommitSummary {
            journal_created,
            generic_created,
            errors: vec![],
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            rows: Vec<AcceptedImportRow>,
        }
        invoke("commit_import", &Args { rows }).await
    }
}

pub async fn invoke_export_obsidian(target: &str) -> Result<ExportSummary, String> {
    #[cfg(feature = "mock")]
    {
        Ok(ExportSummary {
            target: target.to_string(),
            journal_written: 42,
            generic_written: 17,
            errors: vec![],
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            target: &'a str,
        }
        invoke("export_obsidian", &Args { target }).await
    }
}

// -----------------------------------------------------------------------------
// Capture / document extraction (Phase 3.1+)
// -----------------------------------------------------------------------------

/// Send a captured document (photo / PDF / email body bytes) through to the
/// server-side extractor. `hint` mirrors `core::extraction::ExtractionHint`
/// serialised snake_case (`"receipt"`, `"bank_statement"`, ...).
///
/// `filename` is `None` for a pasted email body. The mock fakes a ~1.2 s round trip, and
/// answers `paystub` with a failing draft so the confirm form's warning panel is reachable.
pub async fn invoke_extract_document(
    bytes: Vec<u8>,
    mime: &str,
    hint: &str,
    filename: Option<&str>,
    propose: bool,
) -> Result<ExtractedDraft, String> {
    #[cfg(feature = "mock")]
    {
        let size = bytes.len() as u64;
        let _ = bytes;
        let name = filename.unwrap_or("mock-receipt").to_string();
        // Simulate network + LLM latency so the UI's wait state is visible.
        crate::timer::sleep_ms(1200).await;
        let unverified = hint == "paystub";
        Ok(ExtractedDraft {
            date: Some("2026-05-17".into()),
            description: Some("Greenfield — Groceries".into()),
            postings: vec![
                ExtractedPostingView {
                    account_hint: Some("Expenses:Groceries".into()),
                    commodity: "CAD".into(),
                    amount: "42.18".into(),
                    line_label: Some("Subtotal".into()),
                },
                ExtractedPostingView {
                    account_hint: Some("Assets:Northwind:Cash".into()),
                    commodity: "CAD".into(),
                    amount: "-42.18".into(),
                    line_label: None,
                },
            ],
            total: Some("42.18".into()),
            confidence: if unverified { 0.41 } else { 0.91 },
            model: "mock-extractor".into(),
            attachment: Some(AttachmentRef {
                sha256: "0".repeat(64),
                filename: name,
                mime_type: mime.to_string(),
                size,
                document_id: None,
            }),
            warnings: if unverified {
                vec![
                    "line items sum to 42.18, but the document's total is 51.02".into(),
                    "1 line item(s) discarded — the model gave an unusable amount".into(),
                ]
            } else {
                Vec::new()
            },
            needs_review: unverified,
            // The mock reads everything as a receipt.
            proposed_batch_id: propose.then(|| "01HXMOCKCAPTURE0000000001".into()),
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            bytes: Vec<u8>,
            mime: &'a str,
            hint: &'a str,
            filename: Option<&'a str>,
            propose: bool,
        }
        invoke(
            "extract_document",
            &Args {
                bytes,
                mime,
                hint,
                filename,
                propose,
            },
        )
        .await
    }
}

/// Several photos of one document: read together, archived by the server as one
/// PDF. One page goes through [`invoke_extract_document`] unchanged.
pub async fn invoke_extract_document_pages(
    pages: Vec<CapturePageInput>,
    hint: &str,
    propose: bool,
) -> Result<ExtractedDraft, String> {
    #[cfg(feature = "mock")]
    {
        let first = pages.first().ok_or("no pages")?;
        let mut draft = invoke_extract_document(
            first.bytes.clone(),
            "application/pdf",
            hint,
            Some("mock-capture.pdf"),
            propose,
        )
        .await?;
        if let Some(att) = draft.attachment.as_mut() {
            att.size = pages.iter().map(|p| p.bytes.len() as u64).sum();
        }
        Ok(draft)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            pages: Vec<CapturePageInput>,
            hint: &'a str,
            propose: bool,
        }
        invoke(
            "extract_document_pages",
            &Args {
                pages,
                hint,
                propose,
            },
        )
        .await
    }
}

/// Persist a manually-entered or confirmed-draft transaction by appending a
/// `TransactionRecorded` event. The backend returns the projected
/// `TransactionRow`; the frontend doesn't need it (Phase 4 list will reload
/// independently), so we discard and only surface success/failure.
pub async fn invoke_record_transaction(draft: TransactionFormDraft) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        // Fake a short round-trip so the UI's saving state is visible.
        let _ = draft;
        crate::timer::sleep_ms(400).await;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            draft: TransactionFormDraft,
        }
        invoke_unit("record_transaction", &Args { draft }).await
    }
}

/// Mock fixture set used by every Phase-4 read path under `--features mock`.
/// Four transactions covering the visual variety the list/detail screens need
/// to render meaningfully: mixed categories, mixed tags (with `food` and
/// `recurring` each appearing twice so tag filters return >1 row), one
/// uncategorized transfer (so empty-category state is visible), one image
/// attachment (whose bytes are served by `invoke_fetch_attachment` below).
#[cfg(feature = "mock")]
const GREENFIELD_RECEIPT_SHA256: &str =
    "0000000000000000000000000000000000000000000000000000000000000001";

#[cfg(feature = "mock")]
const GREENFIELD_RECEIPT_BYTES: &[u8] = include_bytes!("mocks/receipt-greenfield.png");
/// A stand-in for a photographed page, so the archive's image branch renders
/// something real rather than a broken-image icon during UI work.
#[cfg(feature = "mock")]
const SCAN_PAGE_BYTES: &[u8] = include_bytes!("mocks/scan-page.jpg");
/// A two-page stand-in so the PDF branch — the corpus's 765 files — can be
/// rendered during UI work rather than only reasoned about.
#[cfg(feature = "mock")]
const NOTICE_PDF_BYTES: &[u8] = include_bytes!("mocks/notice.pdf");

#[cfg(feature = "mock")]
fn mock_transactions() -> Vec<TransactionView> {
    fn posting(account: &str, amount: &str, commodity: &str) -> serde_json::Value {
        serde_json::json!({
            "account": account,
            "amount": amount,
            "commodity": commodity,
            "tags": [],
        })
    }
    fn attachment(filename: &str, mime: &str, size: u64) -> serde_json::Value {
        serde_json::json!({
            "sha256": GREENFIELD_RECEIPT_SHA256,
            "filename": filename,
            "mime_type": mime,
            "size": size,
        })
    }

    vec![
        TransactionView {
            id: "mock-greenfield".into(),
            date: "2026-05-18".into(),
            description: "Greenfield — weekly groceries".into(),
            postings: serde_json::Value::Array(vec![
                posting("Expenses:Groceries", "42.18", "CAD"),
                posting("Assets:Northwind:Cash", "-42.18", "CAD"),
            ]),
            attachment: Some(attachment(
                "greenfield-2026-05-18.png",
                "image/png",
                GREENFIELD_RECEIPT_BYTES.len() as u64,
            )),
            category: Some("groceries".into()),
            tags_top: vec!["food".into(), "recurring".into()],
            cleared: true,
            statement_source: Some("gmail_personal".into()),
            cleared_date: Some("2026-05-19".into()),
        },
        TransactionView {
            id: "mock-wholefoods".into(),
            date: "2026-05-15".into(),
            description: "Whole Foods — produce run".into(),
            postings: serde_json::Value::Array(vec![
                posting("Expenses:Groceries", "31.04", "CAD"),
                posting("Liabilities:Visa", "-31.04", "CAD"),
            ]),
            attachment: None,
            category: Some("groceries".into()),
            tags_top: vec!["food".into()],
            cleared: true,
            statement_source: Some("summit_statement".into()),
            cleared_date: Some("2026-05-16".into()),
        },
        TransactionView {
            id: "mock-indigo".into(),
            date: "2026-05-14".into(),
            description: "Indigo — Rust for Rustaceans".into(),
            postings: serde_json::Value::Array(vec![
                posting("Expenses:Books", "57.49", "CAD"),
                posting("Liabilities:Visa", "-57.49", "CAD"),
            ]),
            attachment: None,
            category: Some("books".into()),
            tags_top: vec!["learning".into()],
            cleared: false,
            statement_source: None,
            cleared_date: None,
        },
        TransactionView {
            id: "mock-spotify".into(),
            date: "2026-05-10".into(),
            description: "Spotify Premium".into(),
            postings: serde_json::Value::Array(vec![
                posting("Expenses:Subscriptions", "11.30", "CAD"),
                posting("Liabilities:Visa", "-11.30", "CAD"),
            ]),
            attachment: None,
            category: None,
            tags_top: vec!["recurring".into()],
            cleared: true,
            statement_source: Some("summit_statement".into()),
            cleared_date: Some("2026-05-11".into()),
        },
    ]
}

/// Mirror of the backend's WHERE-clause behavior: AND across set axes;
/// account match is case-insensitive substring; tag/category are exact;
/// date_from/date_to are inclusive ISO-string compares.
#[cfg(feature = "mock")]
fn mock_apply_filter(rows: Vec<TransactionView>, filter: &TxnFilter) -> Vec<TransactionView> {
    rows.into_iter()
        .filter(|t| {
            if let Some(df) = filter.date_from.as_deref().filter(|s| !s.is_empty())
                && t.date.as_str() < df
            {
                return false;
            }
            if let Some(dt) = filter.date_to.as_deref().filter(|s| !s.is_empty())
                && t.date.as_str() > dt
            {
                return false;
            }
            if let Some(cat) = filter.category.as_deref().filter(|s| !s.is_empty())
                && t.category.as_deref() != Some(cat)
            {
                return false;
            }
            if let Some(tag) = filter.tag.as_deref().filter(|s| !s.is_empty())
                && !t.tags_top.iter().any(|x| x == tag)
            {
                return false;
            }
            if let Some(acc) = filter.account.as_deref().filter(|s| !s.is_empty()) {
                let needle = acc.to_lowercase();
                let postings = t.postings.as_array().cloned().unwrap_or_default();
                let any_match = postings.iter().any(|p| {
                    p.get("account")
                        .and_then(|a| a.as_str())
                        .map(|s| s.to_lowercase().contains(&needle))
                        .unwrap_or(false)
                });
                if !any_match {
                    return false;
                }
            }
            true
        })
        .collect()
}

/// List committed transactions, newest first. Hidden rows (`removed=true` or
/// `superseded_by IS NOT NONE`) are filtered server-side. The optional
/// `filter` narrows by date range / account substring / tag / category;
/// blank strings inside are treated as unset.
pub async fn invoke_list_transactions(
    filter: TxnFilter,
    limit: u32,
    offset: u32,
) -> Result<Vec<TransactionView>, String> {
    #[cfg(feature = "mock")]
    {
        let filtered = mock_apply_filter(mock_transactions(), &filter);
        let start = offset as usize;
        let end = (start + limit as usize).min(filtered.len());
        Ok(filtered.into_iter().skip(start).take(end - start).collect())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            filter: TxnFilter,
            limit: u32,
            offset: u32,
        }
        invoke(
            "list_transactions",
            &Args {
                filter,
                limit,
                offset,
            },
        )
        .await
    }
}

/// R2 ad-hoc query (Phase 7.2): send a DSL string to the host engine and get
/// back the filtered, paginated transaction page. Real evaluation lives in
/// `omni_me_core::query`; the mock branch does a light account/desc substring
/// approximation so `dx serve --features mock` stays interactive without a
/// backend (it intentionally does *not* reproduce segment-prefix / amount / date
/// semantics — those are covered by the core engine's own tests).
pub async fn invoke_run_transaction_query(
    dsl: &str,
    limit: u32,
    offset: u32,
) -> Result<Vec<TransactionView>, String> {
    #[cfg(feature = "mock")]
    {
        let filtered = mock_apply_dsl(mock_transactions(), dsl);
        let start = offset as usize;
        let end = (start + limit as usize).min(filtered.len());
        Ok(filtered
            .into_iter()
            .skip(start)
            .take(end.saturating_sub(start))
            .collect())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            dsl: &'a str,
            limit: u32,
            offset: u32,
        }
        invoke("run_transaction_query", &Args { dsl, limit, offset }).await
    }
}

/// Mock-only, deliberately loose DSL approximation: handles `account:` and
/// `desc:` substring terms (case-insensitive), ANDs them (or ORs if the query
/// contains a bare `OR`), and ignores every other field. Enough to make the
/// builder feel live under `dx serve --features mock`.
#[cfg(feature = "mock")]
fn mock_apply_dsl(rows: Vec<TransactionView>, dsl: &str) -> Vec<TransactionView> {
    let use_any = dsl.split_whitespace().any(|t| t == "OR");
    let terms: Vec<(String, String)> = dsl
        .split_whitespace()
        .filter(|t| *t != "OR" && *t != "AND")
        .filter_map(|t| {
            t.split_once(':')
                .map(|(f, v)| (f.to_lowercase(), v.to_string()))
        })
        .filter(|(f, _)| matches!(f.as_str(), "account" | "acct" | "desc" | "description"))
        .map(|(f, v)| (f, v.trim_matches('"').trim_end_matches('$').to_lowercase()))
        .collect();
    if terms.is_empty() {
        return rows;
    }
    rows.into_iter()
        .filter(|t| {
            let results: Vec<bool> = terms
                .iter()
                .map(|(field, val)| match field.as_str() {
                    "account" | "acct" => t
                        .postings
                        .as_array()
                        .map(|ps| {
                            ps.iter().any(|p| {
                                p.get("account")
                                    .and_then(|a| a.as_str())
                                    .map(|s| s.to_lowercase().contains(val.as_str()))
                                    .unwrap_or(false)
                            })
                        })
                        .unwrap_or(false),
                    _ => t.description.to_lowercase().contains(val.as_str()),
                })
                .collect();
            if use_any {
                results.into_iter().any(|x| x)
            } else {
                results.into_iter().all(|x| x)
            }
        })
        .collect()
}

/// Set (or clear) the LLM-derived category for a transaction. Empty string
/// clears it. Backend appends a `TransactionCategorized` event; the
/// projection writes `category` on the row. Used by inline-edit chips in
/// the Phase 4.1 list and Phase 4.2 detail views.
pub async fn invoke_categorize_transaction(txn_id: &str, category: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (txn_id, category);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            txn_id: &'a str,
            category: &'a str,
        }
        invoke_unit("categorize_transaction", &Args { txn_id, category }).await
    }
}

/// Amend a committed transaction. `changes` is a partial object of fields to
/// overwrite — `{ date, description, postings }` from the edit form. The backend
/// `TransactionUpdated` event re-renders the entry in `budget.journal` in place,
/// so journal-derived balances stay correct after the edit.
pub async fn invoke_update_transaction(
    txn_id: &str,
    changes: serde_json::Value,
) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (txn_id, changes);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            txn_id: &'a str,
            changes: serde_json::Value,
        }
        invoke_unit("update_transaction", &Args { txn_id, changes }).await
    }
}

/// What saving these postings would price (ruling 132, RULINGS.md): `Some` sentence when a
/// two-currency entry gets an inferred rate, `None` when nothing would be priced.
pub async fn invoke_preview_postings(
    postings: Vec<serde_json::Value>,
) -> Result<Option<String>, String> {
    #[cfg(feature = "mock")]
    {
        let _ = postings;
        Ok(None)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            postings: Vec<serde_json::Value>,
        }
        invoke("preview_postings", &Args { postings }).await
    }
}

/// Soft-delete a committed transaction. The `TransactionDeleted` event marks the
/// projection row `removed` and drops the entry from `budget.journal`.
pub async fn invoke_delete_transaction(txn_id: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = txn_id;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            txn_id: &'a str,
        }
        invoke_unit("delete_transaction", &Args { txn_id }).await
    }
}

/// Replace the top-level tag set for a transaction. The full vector is the
/// new state — to add a tag, send `current_tags + [new]`; to remove, send
/// the filtered vector. Backend's `on_transaction_tagged` projection sets
/// `tags_top = $tags`, so this is a complete-replacement op.
pub async fn invoke_tag_transaction(txn_id: &str, tags: Vec<String>) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (txn_id, tags);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            txn_id: &'a str,
            tags: Vec<String>,
        }
        invoke_unit("tag_transaction", &Args { txn_id, tags }).await
    }
}

/// Fetch a single transaction by id. Returns `None` if the row is missing,
/// removed, or has been superseded by a merge (the projection hides those).
pub async fn invoke_get_transaction(txn_id: &str) -> Result<Option<TransactionView>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_transactions().into_iter().find(|t| t.id == txn_id))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            txn_id: &'a str,
        }
        invoke("get_transaction", &Args { txn_id }).await
    }
}

/// Fetch attachment bytes by content-address. Cache-first inside Tauri;
/// on miss, the backend round-trips to the server's `/blobs/{sha256}` and
/// populates the local LRU. Used by the Phase 4.2 detail-view attachment
/// viewer.
pub async fn invoke_fetch_attachment(sha256: &str) -> Result<Vec<u8>, String> {
    #[cfg(feature = "mock")]
    {
        if sha256 == GREENFIELD_RECEIPT_SHA256 {
            Ok(GREENFIELD_RECEIPT_BYTES.to_vec())
        } else if let Some(bytes) = mock_document_bytes(sha256) {
            Ok(bytes)
        } else {
            Err(format!("mock attachment not found: {sha256}"))
        }
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            sha256: &'a str,
        }
        invoke("fetch_attachment", &Args { sha256 }).await
    }
}

/// Bytes to view an image: the server's small preview, falling back to the
/// original. See `commands::attachments::fetch_attachment_preview`.
pub async fn invoke_fetch_attachment_preview(sha256: &str) -> Result<Vec<u8>, String> {
    #[cfg(feature = "mock")]
    {
        invoke_fetch_attachment(sha256).await
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            sha256: &'a str,
        }
        invoke("fetch_attachment_preview", &Args { sha256 }).await
    }
}

// -----------------------------------------------------------------------------
// Account summaries (Phase 4.4 — Accounts screen)
// -----------------------------------------------------------------------------

/// Fetch per-account balance summaries for the Accounts screen. Backend reads
/// the local journal in-process via `core::balances::account_summaries`,
/// converts to base currency at the latest available rate, and merges
/// declared-account metadata.
pub async fn invoke_account_summaries(
    base_currency: Option<&str>,
) -> Result<Vec<AccountSummaryView>, String> {
    #[cfg(feature = "mock")]
    {
        let _ = base_currency;
        Ok(mock_account_summaries())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            base_currency: Option<&'a str>,
            as_of: Option<&'a str>,
        }
        invoke(
            "account_summaries",
            &Args {
                base_currency,
                as_of: None,
            },
        )
        .await
    }
}

#[cfg(feature = "mock")]
fn mock_account_summaries() -> Vec<AccountSummaryView> {
    let base = vec![
        AccountSummaryView {
            account: "Assets:Northwind:Cash".into(),
            display_name: Some("Northwind Cash".into()),
            balances: vec![CommodityBalanceView {
                commodity: "CAD".into(),
                quantity: "4287.42".into(),
                value_in_base: Some("4287.42".into()),
            }],
            total_in_base: Some("4287.42".into()),
        },
        AccountSummaryView {
            account: "Assets:Globepay:CAD".into(),
            display_name: Some("Globepay multi-currency".into()),
            balances: vec![
                CommodityBalanceView {
                    commodity: "CAD".into(),
                    quantity: "812.50".into(),
                    value_in_base: Some("812.50".into()),
                },
                CommodityBalanceView {
                    commodity: "EUR".into(),
                    quantity: "120.00".into(),
                    value_in_base: Some("180.50".into()),
                },
                CommodityBalanceView {
                    commodity: "USD".into(),
                    quantity: "45.00".into(),
                    value_in_base: Some("61.65".into()),
                },
            ],
            total_in_base: Some("1054.65".into()),
        },
        AccountSummaryView {
            account: "Assets:Meridian:AED".into(),
            display_name: Some("Meridian AED".into()),
            balances: vec![CommodityBalanceView {
                commodity: "AED".into(),
                quantity: "52400.00".into(),
                value_in_base: None,
            }],
            total_in_base: None,
        },
        AccountSummaryView {
            account: "Liabilities:Summit:CreditCard".into(),
            display_name: Some("Summit Rewards".into()),
            balances: vec![CommodityBalanceView {
                commodity: "CAD".into(),
                quantity: "-1450.18".into(),
                value_in_base: Some("-1450.18".into()),
            }],
            total_in_base: Some("-1450.18".into()),
        },
        AccountSummaryView {
            account: "Unmatched".into(),
            display_name: None,
            balances: vec![CommodityBalanceView {
                commodity: "CAD".into(),
                quantity: "-1.50".into(),
                value_in_base: Some("-1.50".into()),
            }],
            total_in_base: Some("-1.50".into()),
        },
    ];
    apply_mock_account_overrides(base)
}

/// Drill one account down by a posting tag (`institution` default, or
/// `product`), returning per-tag-value balance groups valued in base currency.
/// Backend runs `commands::budget::account_tag_breakdown`.
pub async fn invoke_account_tag_breakdown(
    account: &str,
    group_by: &str,
    base_currency: Option<&str>,
) -> Result<AccountTagBreakdownView, String> {
    #[cfg(feature = "mock")]
    {
        let _ = base_currency;
        Ok(mock_account_tag_breakdown(account, group_by))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            account: &'a str,
            group_by: &'a str,
            base_currency: Option<&'a str>,
            as_of: Option<&'a str>,
        }
        invoke(
            "account_tag_breakdown",
            &Args {
                account,
                group_by,
                base_currency,
                as_of: None,
            },
        )
        .await
    }
}

#[cfg(feature = "mock")]
fn mock_account_tag_breakdown(account: &str, group_by: &str) -> AccountTagBreakdownView {
    fn bal(commodity: &str, quantity: &str, base: Option<&str>) -> CommodityBalanceView {
        CommodityBalanceView {
            commodity: commodity.into(),
            quantity: quantity.into(),
            value_in_base: base.map(str::to_string),
        }
    }
    fn group(
        value: &str,
        total: Option<&str>,
        balances: Vec<CommodityBalanceView>,
    ) -> AccountTagGroupView {
        AccountTagGroupView {
            value: value.into(),
            balances,
            total_in_base: total.map(str::to_string),
        }
    }
    // Fictional institutions/products for the drill-down demo (privacy discipline).
    let groups = if group_by == "product" {
        vec![
            group(
                "chequing",
                Some("3000.00"),
                vec![bal("CAD", "3000.00", Some("3000.00"))],
            ),
            group(
                "savings",
                Some("1287.42"),
                vec![bal("CAD", "1287.42", Some("1287.42"))],
            ),
        ]
    } else {
        vec![
            group(
                "Globepay",
                Some("1561.65"),
                vec![
                    bal("CAD", "1500.00", Some("1500.00")),
                    bal("USD", "45.00", Some("61.65")),
                ],
            ),
            group(
                "Summit",
                Some("2500.00"),
                vec![bal("CAD", "2500.00", Some("2500.00"))],
            ),
            group(
                "(unassigned)",
                Some("287.42"),
                vec![bal("CAD", "287.42", Some("287.42"))],
            ),
        ]
    };
    AccountTagBreakdownView {
        account: account.into(),
        group_by: group_by.into(),
        groups,
    }
}

// --- Auto-detected accounts (3.9) -------------------------------------------

/// One auto-detected balance-bearing account + its override state, for the
/// Settings → Accounts section. Mirrors the backend `DetectedAccountView`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct DetectedAccountView {
    pub account: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub hidden: bool,
    /// 3.10: the user marked this account a liquid (spendable) asset.
    #[serde(default)]
    pub is_liquid: bool,
}

/// A per-account mock override: (display_name override, hidden, is_liquid).
#[cfg(feature = "mock")]
type MockAccountOverride = (Option<String>, bool, bool);

#[cfg(feature = "mock")]
thread_local! {
    /// account → override. Empty = no overrides yet.
    static MOCK_ACCOUNT_OVERRIDES: std::cell::RefCell<
        std::collections::HashMap<String, MockAccountOverride>,
    > = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Apply the mock override store to the static summaries: drop hidden accounts
/// and swap in renamed `display_name`s, so the mock Accounts screen reflects
/// Settings edits live (matches the real auto-include-by-type behaviour).
#[cfg(feature = "mock")]
fn apply_mock_account_overrides(base: Vec<AccountSummaryView>) -> Vec<AccountSummaryView> {
    MOCK_ACCOUNT_OVERRIDES.with(|o| {
        let overrides = o.borrow();
        base.into_iter()
            .filter_map(|mut s| match overrides.get(&s.account) {
                Some((_, true, _)) => None, // hidden
                Some((Some(name), false, _)) => {
                    s.display_name = Some(name.clone());
                    Some(s)
                }
                _ => Some(s),
            })
            .collect()
    })
}

/// Full account-name set for the `AccountInput` typeahead (3.9 data layer):
/// every account seen in the journal (all types) + ancestor segments.
pub async fn invoke_list_known_accounts() -> Result<Vec<String>, String> {
    #[cfg(feature = "mock")]
    {
        Ok([
            "Assets",
            "Assets:Northwind",
            "Assets:Northwind:Cash",
            "Assets:Globepay",
            "Assets:Globepay:CAD",
            "Expenses",
            "Expenses:Food",
            "Expenses:Food:Groceries",
            "Expenses:Food:Coffee",
            "Income",
            "Income:Salary",
            "Liabilities",
            "Liabilities:Summit",
            "Liabilities:Summit:CreditCard",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_known_accounts", &Args {}).await
    }
}

/// The detected balance-bearing accounts + override state for the Settings
/// Accounts section (includes hidden ones so they can be un-hidden).
pub async fn invoke_list_detected_accounts() -> Result<Vec<DetectedAccountView>, String> {
    #[cfg(feature = "mock")]
    {
        let summaries = {
            // Base set (pre-filter) so hidden accounts still appear in Settings.
            let base_accounts = [
                "Assets:Northwind:Cash",
                "Assets:Globepay:CAD",
                "Assets:Meridian:AED",
                "Liabilities:Summit:CreditCard",
                "Unmatched",
            ];
            MOCK_ACCOUNT_OVERRIDES.with(|o| {
                let overrides = o.borrow();
                base_accounts
                    .iter()
                    .map(|a| {
                        let ov = overrides.get(*a);
                        DetectedAccountView {
                            account: (*a).to_string(),
                            display_name: ov.and_then(|(n, _, _)| n.clone()),
                            hidden: ov.is_some_and(|(_, h, _)| *h),
                            is_liquid: ov.is_some_and(|(_, _, l)| *l),
                        }
                    })
                    .collect()
            })
        };
        Ok(summaries)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_detected_accounts", &Args {}).await
    }
}

/// Set per-account override (rename + hide + liquid) on an auto-detected
/// account. Every knob is resent on each call (the projection SETs all of
/// them), so callers pass the row's current `hidden`/`is_liquid` when flipping
/// just one.
pub async fn invoke_set_account_override(
    account: String,
    display_name: Option<String>,
    hidden: bool,
    is_liquid: bool,
) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        crate::timer::sleep_ms(200).await;
        MOCK_ACCOUNT_OVERRIDES.with(|o| {
            o.borrow_mut()
                .insert(account.clone(), (display_name.clone(), hidden, is_liquid));
        });
        let _ = (account, display_name, hidden, is_liquid);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            account: &'a str,
            display_name: Option<&'a str>,
            hidden: bool,
            is_liquid: bool,
        }
        invoke_unit(
            "set_account_override",
            &Args {
                account: &account,
                display_name: display_name.as_deref(),
                hidden,
                is_liquid,
            },
        )
        .await
    }
}

// -----------------------------------------------------------------------------
// Dashboard (Phase 4.5 + 4.6 — R1 financial-health glance)
// -----------------------------------------------------------------------------

pub async fn invoke_dashboard_summary(
    base_currency: Option<&str>,
) -> Result<DashboardSummaryView, String> {
    #[cfg(feature = "mock")]
    {
        let _ = base_currency;
        Ok(mock_dashboard_summary())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            base_currency: Option<&'a str>,
            as_of: Option<&'a str>,
            months_back: Option<u32>,
        }
        invoke(
            "dashboard_summary",
            &Args {
                base_currency,
                as_of: None,
                months_back: None,
            },
        )
        .await
    }
}

/// Net-worth history for the Overview hero chart. `range` is one of
/// `1m`/`3m`/`6m`/`1y`/`ytd`/`all`.
pub async fn invoke_net_worth_history(
    range: &str,
    base_currency: Option<&str>,
) -> Result<NetWorthSeriesView, String> {
    #[cfg(feature = "mock")]
    {
        let _ = base_currency;
        Ok(mock_net_worth_series(range))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            range: &'a str,
            base_currency: Option<&'a str>,
            as_of: Option<&'a str>,
        }
        invoke(
            "net_worth_history",
            &Args {
                range,
                base_currency,
                as_of: None,
            },
        )
        .await
    }
}

// -----------------------------------------------------------------------------
// Budgets (Phase 5.1) — per-category targets persisted via BudgetSet event.
// -----------------------------------------------------------------------------

pub async fn invoke_list_budgets() -> Result<Vec<BudgetRow>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_budgets())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_budgets", &Args {}).await
    }
}

pub async fn invoke_set_budget(
    category: &str,
    amount: &str,
    period: &str,
) -> Result<BudgetRow, String> {
    #[cfg(feature = "mock")]
    {
        Ok(BudgetRow {
            id: category.to_string(),
            amount: amount.to_string(),
            period: period.to_string(),
            removed: false,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            category: &'a str,
            amount: &'a str,
            period: &'a str,
        }
        invoke(
            "set_budget",
            &Args {
                category,
                amount,
                period,
            },
        )
        .await
    }
}

pub async fn invoke_budget_progress(
    base_currency: Option<&str>,
) -> Result<Vec<BudgetProgress>, String> {
    #[cfg(feature = "mock")]
    {
        let _ = base_currency;
        Ok(mock_budget_progress())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            base_currency: Option<&'a str>,
            as_of: Option<&'a str>,
        }
        invoke(
            "budget_progress",
            &Args {
                base_currency,
                as_of: None,
            },
        )
        .await
    }
}

// -----------------------------------------------------------------------------
// Recurring patterns (Phase 5.3 + 5.4) — scan / list / confirm / dismiss.
// -----------------------------------------------------------------------------

pub async fn invoke_scan_recurring(
    lookback_days: Option<u32>,
) -> Result<ScanRecurringResult, String> {
    #[cfg(feature = "mock")]
    {
        let _ = lookback_days;
        Ok(ScanRecurringResult {
            detected: 3,
            new_emitted: 2,
            already_tracked: 1,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            lookback_days: Option<u32>,
        }
        invoke("scan_recurring", &Args { lookback_days }).await
    }
}

pub async fn invoke_list_recurring(status: Option<&str>) -> Result<Vec<RecurringPattern>, String> {
    #[cfg(feature = "mock")]
    {
        let _ = status;
        Ok(mock_recurring_patterns())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            status: Option<&'a str>,
        }
        invoke("list_recurring", &Args { status }).await
    }
}

/// The transactions a detected recurring pattern was distilled from (5.4
/// drill-down). Mock returns a few sample rows so the expander is testable in
/// `dx serve --features mock`.
pub async fn invoke_list_recurring_matches(
    pattern_id: &str,
) -> Result<Vec<TransactionView>, String> {
    #[cfg(feature = "mock")]
    {
        let _ = pattern_id;
        Ok(mock_transactions().into_iter().take(3).collect())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            pattern_id: &'a str,
        }
        invoke("list_recurring_matches", &Args { pattern_id }).await
    }
}

pub async fn invoke_confirm_recurring(pattern_id: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = pattern_id;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            pattern_id: &'a str,
        }
        invoke_unit("confirm_recurring", &Args { pattern_id }).await
    }
}

// -----------------------------------------------------------------------------
// Statement import (Phase 5.5) — chequing, brokerage and transfer formats, all
// through `core::statement::parse`, which accounts for every line it reads.
// -----------------------------------------------------------------------------

pub async fn invoke_import_chequing_csv(
    csv_text: &str,
    target: StatementTarget<'_>,
    format: Option<&str>,
    force: bool,
) -> Result<ImportStatementResult, String> {
    #[cfg(feature = "mock")]
    {
        let StatementTarget {
            source_account,
            statement_source,
            commodity,
            institution,
            product,
        } = target;
        let _ = (
            csv_text,
            source_account,
            statement_source,
            commodity,
            institution,
            product,
            format,
        );
        // The mock refuses on an unreadable line and reports a format that
        // could not be checked at all — the two states the UI most has to get
        // right, and the two a mock reporting a clean import never exercises.
        if !force {
            return Ok(ImportStatementResult {
                imported: 0,
                refused: true,
                skipped_zero_rows: 0,
                skipped: vec![SkippedLineView {
                    line_no: 4,
                    raw: "2026-05-18,MYSTERY ROW,not-a-number,".to_string(),
                    reason: "unparseable amount".to_string(),
                }],
                structural: 1,
                rows_parsed: 3,
                closing_balance: None,
                blockers: vec![
                    "line 4 could not be read (unparseable amount):                      2026-05-18,MYSTERY ROW,not-a-number,"
                        .to_string(),
                ],
                verifiability: "This format carries no balance or totals, so nothing could be                                 checked beyond every line parsing."
                    .to_string(),
            });
        }
        Ok(ImportStatementResult {
            imported: 3,
            refused: false,
            skipped_zero_rows: 1,
            skipped: vec![],
            structural: 1,
            rows_parsed: 4,
            closing_balance: None,
            blockers: vec![],
            verifiability: "This format carries no balance or totals, so nothing could be                             checked beyond every line parsing."
                .to_string(),
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        // Mirrors `commands::budget::ImportStatementOptions` — one statement is
        // one account, one institution, one currency, one format.
        #[derive(serde::Serialize)]
        struct Opts<'a> {
            source_account: &'a str,
            statement_source: &'a str,
            commodity: Option<&'a str>,
            institution: Option<&'a str>,
            product: Option<&'a str>,
            format: Option<&'a str>,
        }
        #[derive(serde::Serialize)]
        struct Args<'a> {
            csv_text: &'a str,
            opts: Opts<'a>,
            force: bool,
        }
        invoke(
            "import_chequing_csv",
            &Args {
                csv_text,
                opts: Opts {
                    source_account: target.source_account,
                    statement_source: target.statement_source,
                    commodity: target.commodity,
                    institution: target.institution,
                    product: target.product,
                    format,
                },
                force,
            },
        )
        .await
    }
}

/// Where a statement's rows are going, and what to attribute them to.
///
/// One statement is one account, at one institution, in one currency — so
/// these travel together. Grouped for the same reason the backend groups them:
/// six loose string parameters invite a call site that sources two of them
/// from different places, and they are all `&str`, so the compiler would not
/// notice a swap.
#[derive(Debug, Clone, Copy)]
pub struct StatementTarget<'a> {
    pub source_account: &'a str,
    pub statement_source: &'a str,
    pub commodity: Option<&'a str>,
    pub institution: Option<&'a str>,
    pub product: Option<&'a str>,
}

/// Upload a statement document (a PDF, possibly encrypted) rather than an
/// export. Parsing happens on the server, where the credentials are.
///
/// `password_secret` names a server secret, so no password reaches the client. `force`
/// overrides the failed-checks refusal (`commands::budget::import_statement_document`).
pub async fn invoke_import_statement_document(
    bytes: Vec<u8>,
    target: StatementTarget<'_>,
    password_secret: Option<&str>,
    force: bool,
) -> Result<ImportStatementResult, String> {
    #[cfg(feature = "mock")]
    {
        // Destructured rather than discarded whole: borrowing the struct
        // leaves its fields technically unread, and a field nothing reads is
        // one that can be silently dropped from the real call too.
        let StatementTarget {
            source_account,
            statement_source,
            commodity,
            institution,
            product,
        } = target;
        let _ = (
            &bytes,
            source_account,
            statement_source,
            commodity,
            institution,
            product,
            password_secret,
        );
        // The mock refuses unless forced, so the UI's refusal path — the one
        // that actually protects the ledger — is what gets exercised by
        // default. A mock that always succeeds would leave it untested.
        if !force {
            return Ok(ImportStatementResult {
                imported: 0,
                refused: true,
                skipped_zero_rows: 0,
                skipped: vec![],
                structural: 34,
                rows_parsed: 5,
                closing_balance: Some("1240.55".to_string()),
                blockers: vec![
                    "parsed 2 debit row(s) but the statement declares 3".to_string(),
                    "debits sum to 1050.00 but the statement declares 23850.00".to_string(),
                ],
                verifiability: "This statement does not agree with its own figures.".to_string(),
            });
        }
        Ok(ImportStatementResult {
            imported: 5,
            refused: false,
            skipped_zero_rows: 0,
            skipped: vec![],
            structural: 34,
            rows_parsed: 5,
            closing_balance: Some("1240.55".to_string()),
            blockers: vec![],
            verifiability: "This statement agrees with every figure it states about itself."
                .to_string(),
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Opts<'a> {
            source_account: &'a str,
            statement_source: &'a str,
            commodity: Option<&'a str>,
            institution: Option<&'a str>,
            product: Option<&'a str>,
            /// Unused on this path — a document's layout is detected, not
            /// declared — but the options struct is shared with the CSV import.
            format: Option<&'a str>,
        }
        #[derive(serde::Serialize)]
        struct Args<'a> {
            bytes: Vec<u8>,
            opts: Opts<'a>,
            password_secret: Option<&'a str>,
            force: bool,
        }
        invoke(
            "import_statement_document",
            &Args {
                bytes,
                opts: Opts {
                    source_account: target.source_account,
                    statement_source: target.statement_source,
                    commodity: target.commodity,
                    institution: target.institution,
                    product: target.product,
                    format: None,
                },
                password_secret,
                force,
            },
        )
        .await
    }
}

// -----------------------------------------------------------------------------
// Reconciliation (Phase 5.6 + 5.7) — list candidates, merge a pair.
// -----------------------------------------------------------------------------

pub async fn invoke_list_match_candidates(
    max_days_gap: Option<u32>,
) -> Result<Vec<MatchCandidateView>, String> {
    #[cfg(feature = "mock")]
    {
        let _ = max_days_gap;
        Ok(mock_match_candidates())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            max_days_gap: Option<u32>,
        }
        invoke("list_match_candidates", &Args { max_days_gap }).await
    }
}

pub async fn invoke_list_unmatched_without_candidates(
    max_days_gap: Option<u32>,
) -> Result<Vec<ReconciliationTxnPreview>, String> {
    #[cfg(feature = "mock")]
    {
        let _ = max_days_gap;
        Ok(mock_unmatched_no_candidate())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            max_days_gap: Option<u32>,
        }
        invoke("list_unmatched_without_candidates", &Args { max_days_gap }).await
    }
}

pub async fn invoke_resolve_unmatched(txn_id: &str, category: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (txn_id, category);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            txn_id: &'a str,
            category: &'a str,
        }
        invoke_unit("resolve_unmatched", &Args { txn_id, category }).await
    }
}

pub async fn invoke_merge_transactions(primary_id: &str, secondary_id: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (primary_id, secondary_id);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            primary_id: &'a str,
            secondary_id: &'a str,
        }
        invoke_unit(
            "merge_transactions",
            &Args {
                primary_id,
                secondary_id,
            },
        )
        .await
    }
}

/// One side as the real command builds it; the long description is there so
/// the card is seen wrapping, not truncating.
#[cfg(feature = "mock")]
fn mock_preview(
    id: &str,
    date: &str,
    description: &str,
    amount: &str,
    origin: &str,
    account: &str,
    suggested: Option<&str>,
) -> ReconciliationTxnPreview {
    ReconciliationTxnPreview {
        txn_id: id.to_string(),
        date: date.to_string(),
        description: description.to_string(),
        unmatched_amount: amount.to_string(),
        unmatched_commodity: "CAD".to_string(),
        statement_source: None,
        origin: origin.to_string(),
        accounts: vec![account.to_string()],
        suggested_category: suggested.map(String::from),
    }
}

#[cfg(feature = "mock")]
fn mock_unmatched_no_candidate() -> Vec<ReconciliationTxnPreview> {
    vec![
        mock_preview(
            "01JK099",
            "2026-05-12",
            "Purchase: Northwind Wholesale #1234 Springfield",
            "185.42",
            "Globepay feed",
            "Assets:NonRegistered:CAD",
            Some("Expenses:Food:Groceries"),
        ),
        mock_preview(
            "01JK100",
            "2026-05-13",
            "Money transfer: to Globepay TFSA (GP-TFSA-01)",
            "50.00",
            "Globepay feed",
            "Assets:NonRegistered:CAD",
            None,
        ),
        mock_preview(
            "01JK101",
            "2026-05-14",
            "Purchase: Vaultly U* Vaultly P Springfield",
            "0.71",
            "Globepay feed",
            "Assets:NonRegistered:CAD",
            Some("Expenses:Subscriptions"),
        ),
    ]
}

#[cfg(feature = "mock")]
fn mock_match_candidates() -> Vec<MatchCandidateView> {
    vec![
        MatchCandidateView {
            primary_id: "01JK001".to_string(),
            secondary_id: "01JK002".to_string(),
            score: 0.95,
            days_apart: 0,
            description_similarity: 1.0,
            clears_statement: false,
            primary: mock_preview(
                "01JK001",
                "2026-05-15",
                "Organic Wellness Ginger Shots (4 x 60 ml)",
                "-9.99",
                "Receipt email",
                "Expenses:Groceries:Beverages",
                None,
            ),
            secondary: mock_preview(
                "01JK002",
                "2026-05-15",
                "Purchase: Northwind.ca",
                "9.99",
                "Globepay feed",
                "Assets:NonRegistered:CAD",
                None,
            ),
        },
        MatchCandidateView {
            primary_id: "01JK003".to_string(),
            secondary_id: "01JK004".to_string(),
            score: 0.91,
            days_apart: 1,
            description_similarity: 0.5,
            clears_statement: false,
            primary: mock_preview(
                "01JK003",
                "2026-05-10",
                "Payment to Contoso Mobile",
                "-63.84",
                "Receipt email",
                "Expenses:Utilities:Internet",
                None,
            ),
            secondary: mock_preview(
                "01JK004",
                "2026-05-11",
                "Pre-authorized debit: to Contoso Mobile",
                "63.84",
                "Globepay feed",
                "Assets:NonRegistered:CAD",
                None,
            ),
        },
        MatchCandidateView {
            primary_id: "01JK005".to_string(),
            secondary_id: "01JK006".to_string(),
            score: 0.72,
            days_apart: 3,
            description_similarity: 0.0,
            clears_statement: false,
            primary: mock_preview(
                "01JK005",
                "2026-05-10",
                "FABRIKAM POWER",
                "-87.50",
                "Receipt email",
                "Expenses:Utilities",
                None,
            ),
            secondary: mock_preview(
                "01JK006",
                "2026-05-13",
                "Pre-authorized debit: to Fabrikam Power Board",
                "87.50",
                "Globepay feed",
                "Assets:NonRegistered:CAD",
                None,
            ),
        },
    ]
}

pub async fn invoke_check_account_balance(
    account: &str,
    commodity: &str,
    statement_balance: &str,
    as_of: Option<&str>,
) -> Result<BalanceCheckView, String> {
    #[cfg(feature = "mock")]
    {
        let _ = (account, commodity, statement_balance, as_of);
        Ok(BalanceCheckView {
            account: account.to_string(),
            commodity: commodity.to_string(),
            cleared_total: "1480.00".to_string(),
            statement_balance: statement_balance.to_string(),
            discrepancy: "-20.00".to_string(),
            ok: false,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            account: &'a str,
            commodity: &'a str,
            statement_balance: &'a str,
            as_of: Option<&'a str>,
        }
        invoke(
            "check_account_balance",
            &Args {
                account,
                commodity,
                statement_balance,
                as_of,
            },
        )
        .await
    }
}

pub async fn invoke_dismiss_recurring(pattern_id: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = pattern_id;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            pattern_id: &'a str,
        }
        invoke_unit("dismiss_recurring", &Args { pattern_id }).await
    }
}

#[cfg(feature = "mock")]
fn mock_recurring_patterns() -> Vec<RecurringPattern> {
    vec![
        RecurringPattern {
            pattern_id: "recurring-aaaaaaaaaaaaaaaa".to_string(),
            status: "detected".to_string(),
            vendor: "Expenses:Netflix".to_string(),
            amount: "15.99".to_string(),
            commodity: "CAD".to_string(),
            cadence_days: 30,
            occurrences: 6,
            first_seen: Some("2025-12-15".to_string()),
            last_seen: Some("2026-05-15".to_string()),
        },
        RecurringPattern {
            pattern_id: "recurring-bbbbbbbbbbbbbbbb".to_string(),
            status: "detected".to_string(),
            vendor: "Expenses:Coffee".to_string(),
            amount: "5.50".to_string(),
            commodity: "CAD".to_string(),
            cadence_days: 7,
            occurrences: 14,
            first_seen: Some("2026-02-01".to_string()),
            last_seen: Some("2026-05-15".to_string()),
        },
    ]
}

pub async fn invoke_remove_budget(category: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = category;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            category: &'a str,
        }
        invoke_unit("remove_budget", &Args { category }).await
    }
}

#[cfg(feature = "mock")]
fn mock_budget_progress() -> Vec<BudgetProgress> {
    vec![
        BudgetProgress {
            category: "Expenses:Groceries".to_string(),
            period: "monthly".to_string(),
            period_start: "2026-05-01".to_string(),
            period_end: "2026-05-31".to_string(),
            target: "600.00".to_string(),
            actual: "225.00".to_string(),
            percent_used: 37.5,
            over_budget: false,
        },
        BudgetProgress {
            category: "Expenses:DiningOut".to_string(),
            period: "biweekly".to_string(),
            period_start: "2026-05-02".to_string(),
            period_end: "2026-05-15".to_string(),
            target: "120.00".to_string(),
            actual: "145.00".to_string(),
            percent_used: 120.83,
            over_budget: true,
        },
        BudgetProgress {
            category: "Expenses:Transit".to_string(),
            period: "weekly".to_string(),
            period_start: "2026-05-10".to_string(),
            period_end: "2026-05-16".to_string(),
            target: "40.00".to_string(),
            actual: "32.50".to_string(),
            percent_used: 81.25,
            over_budget: false,
        },
    ]
}

#[cfg(feature = "mock")]
fn mock_budgets() -> Vec<BudgetRow> {
    vec![
        BudgetRow {
            id: "Expenses:Groceries".to_string(),
            amount: "600.00".to_string(),
            period: "monthly".to_string(),
            removed: false,
        },
        BudgetRow {
            id: "Expenses:DiningOut".to_string(),
            amount: "120.00".to_string(),
            period: "biweekly".to_string(),
            removed: false,
        },
        BudgetRow {
            id: "Expenses:Transit".to_string(),
            amount: "40.00".to_string(),
            period: "weekly".to_string(),
            removed: false,
        },
    ]
}

/// A fictional net-worth-history series for the Overview hero chart. Endpoint =
/// the mock net worth (`3891.89`) so the hero number and the chart's last point
/// agree in screenshots; a gentle deterministic climb with a wiggle that flattens
/// to zero at the endpoint. Fictional data only (public-repo privacy discipline).
#[cfg(feature = "mock")]
fn mock_net_worth_series(range: &str) -> NetWorthSeriesView {
    use chrono::{Duration, NaiveDate};
    let (n, step_days): (usize, i64) = match range {
        "1m" => (31, 1),
        "3m" => (30, 3),
        "1y" => (13, 30),
        "ytd" => (6, 30),
        "all" => (18, 45),
        _ => (26, 7), // 6m default
    };
    let end = NaiveDate::from_ymd_opt(2026, 5, 23).unwrap();
    let start_val = 2600.0_f64;
    let end_val = 3891.89_f64;
    let denom = (n - 1).max(1) as f64;
    let points = (0..n)
        .map(|i| {
            let t = i as f64 / denom;
            let date = end - Duration::days(step_days * (n - 1 - i) as i64);
            let base = start_val + (end_val - start_val) * t;
            // Deterministic wiggle, tapered to 0 at the endpoint so the last
            // point lands exactly on end_val.
            let wiggle = ((i as f64) * 1.7).sin() * 90.0 * (1.0 - t);
            let val = if i == n - 1 { end_val } else { base + wiggle };
            NetWorthPointView {
                date: date.format("%Y-%m-%d").to_string(),
                net_worth_in_base: Some(format!("{val:.2}")),
            }
        })
        .collect();
    NetWorthSeriesView {
        base_currency: "CAD".into(),
        range: range.to_string(),
        points,
    }
}

#[cfg(feature = "mock")]
fn mock_dashboard_summary() -> DashboardSummaryView {
    // Net worth = sum of listable accounts' totals from mock_account_summaries
    // EXCLUDING Unmatched (per dashboard policy): 4287.42 + 1054.65 + -1450.18
    // = 3891.89. Keep these two mocks in sync so dashboard + accounts screens
    // tell the same story in screenshots.
    DashboardSummaryView {
        base_currency: "CAD".into(),
        net_worth_in_base: Some("3891.89".into()),
        unmatched_balance: Some("-1.50".into()),
        unmatched_count: 6,
        monthly_buckets: vec![
            MonthlyTrendBucketView {
                month: "2025-12".into(),
                income: "3200.00".into(),
                spending: "2814.55".into(),
            },
            MonthlyTrendBucketView {
                month: "2026-01".into(),
                income: "3200.00".into(),
                spending: "2940.18".into(),
            },
            MonthlyTrendBucketView {
                month: "2026-02".into(),
                income: "3200.00".into(),
                spending: "2670.42".into(),
            },
            MonthlyTrendBucketView {
                month: "2026-03".into(),
                income: "3450.00".into(),
                spending: "3105.77".into(),
            },
            MonthlyTrendBucketView {
                month: "2026-04".into(),
                income: "3200.00".into(),
                spending: "2890.31".into(),
            },
            MonthlyTrendBucketView {
                month: "2026-05".into(),
                income: "1820.00".into(),
                spending: "1450.18".into(),
            },
        ],
        recurring: vec![
            RecurringObligationView {
                pattern_id: "recurring-netflix".into(),
                vendor: "Netflix".into(),
                amount: "16.99".into(),
                commodity: "CAD".into(),
                cadence_days: 30,
            },
            RecurringObligationView {
                pattern_id: "recurring-telus".into(),
                vendor: "Telus mobile".into(),
                amount: "55.00".into(),
                commodity: "CAD".into(),
                cadence_days: 30,
            },
            RecurringObligationView {
                pattern_id: "recurring-rent".into(),
                vendor: "Rent".into(),
                amount: "1850.00".into(),
                commodity: "CAD".into(),
                cadence_days: 30,
            },
        ],
    }
}

// -----------------------------------------------------------------------------
// Attachment cache (Phase 3.8 — surfaces Phase 3.7 cache commands in Settings)
// -----------------------------------------------------------------------------

pub async fn invoke_attachment_cache_size() -> Result<u64, String> {
    #[cfg(feature = "mock")]
    {
        // Plausible "you've captured a few receipts" value.
        Ok(3 * 1024 * 1024 + 412 * 1024)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("attachment_cache_size", &Args {}).await
    }
}

pub async fn invoke_clear_attachment_cache() -> Result<u64, String> {
    #[cfg(feature = "mock")]
    {
        Ok(3 * 1024 * 1024 + 412 * 1024)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("clear_attachment_cache", &Args {}).await
    }
}

// -----------------------------------------------------------------------------
// Auto-import observability (Phase 3.9)
// -----------------------------------------------------------------------------

pub async fn invoke_list_auto_import_sources() -> Result<Vec<AutoImportSourceView>, String> {
    #[cfg(feature = "mock")]
    {
        // A plausible four-source picture: healthy Globepay, healthy Northwind, never-run
        // IMAP receipts, and a degraded Meridian AED handler. Covers all four
        // health states in one snapshot so the UI can be inspected against
        // each badge color without contriving credentials.
        let now = chrono::Utc::now();
        let two_min_ago = now - chrono::Duration::minutes(2);
        let three_hours_ago = now - chrono::Duration::hours(3);
        let mut sources = vec![
            AutoImportSourceView {
                name: "globepay".into(),
                last_tick_at: Some(two_min_ago.to_rfc3339()),
                last_outcome: serde_json::json!({ "kind": "success", "summary": { "fetched": 0, "appended": 0 } }),
                interval_secs: 1800,
                health: "healthy".into(),
                auth_state: serde_json::json!({ "kind": "active" }),
                reauth_capable: false,
                paused: false,
            },
            // The Northwind subprocess source: session expired → needs_reauth +
            // reauth_capable, so the inline Reconnect affordance renders in mock.
            AutoImportSourceView {
                name: "northwind-sync".into(),
                last_tick_at: Some(three_hours_ago.to_rfc3339()),
                last_outcome: serde_json::json!({
                    "kind": "failure",
                    "error": "needs re-auth: Northwind session expired — OTP required",
                }),
                interval_secs: 1800,
                health: "degraded".into(),
                auth_state: serde_json::json!({
                    "kind": "needs_reauth",
                    "reason": "Session expired — reconnect required",
                }),
                reauth_capable: true,
                paused: false,
            },
            AutoImportSourceView {
                name: "imap-receipts".into(),
                last_tick_at: None,
                last_outcome: serde_json::json!({ "kind": "not_yet_run" }),
                interval_secs: 1800,
                health: "unknown".into(),
                auth_state: serde_json::json!({ "kind": "active" }),
                reauth_capable: false,
                paused: false,
            },
            AutoImportSourceView {
                name: "imap-meridian-aed".into(),
                last_tick_at: Some((now - chrono::Duration::minutes(10)).to_rfc3339()),
                last_outcome: serde_json::json!({
                    "kind": "failure",
                    "error": "decrypt failed: wrong password",
                }),
                interval_secs: 1800,
                health: "degraded".into(),
                auth_state: serde_json::json!({ "kind": "active" }),
                reauth_capable: false,
                paused: false,
            },
        ];
        // Fold the configured generic sources in as running entries — in the
        // real engine an added config source is spawned live, so it appears in
        // /status immediately. Honors per-source `schedule_secs` and dedups by
        // name against the static (bank) four.
        MOCK_SOURCE_CONFIGS.with(|c| {
            for cfg in c.borrow().iter() {
                let name = cfg
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string();
                if name.is_empty() || sources.iter().any(|s| s.name == name) {
                    continue;
                }
                let interval = cfg
                    .get("schedule_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1800);
                sources.push(AutoImportSourceView {
                    name,
                    last_tick_at: Some(two_min_ago.to_rfc3339()),
                    last_outcome: serde_json::json!({ "kind": "success", "summary": { "fetched": 0, "appended": 0 } }),
                    interval_secs: interval,
                    health: "healthy".into(),
                    auth_state: serde_json::json!({ "kind": "active" }),
                    reauth_capable: false,
                    paused: false,
                });
            }
        });
        // Overlay the mock pause state so the runtime off-switch (#367) is
        // walkable end-to-end under `--features mock`: pausing a row here flips
        // `paused`, which the row renders as a Paused badge + Resume action.
        MOCK_PAUSED.with(|p| {
            let p = p.borrow();
            for s in sources.iter_mut() {
                if p.contains(&s.name) {
                    s.paused = true;
                }
            }
        });
        Ok(sources)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_auto_import_sources", &Args {}).await
    }
}

#[cfg(feature = "mock")]
fn mock_jobs() -> crate::types::JobsView {
    let now = chrono::Utc::now();
    let run = |subject: &str, mins_ago: i64, outcome: serde_json::Value, appended: u64| {
        let end = now - chrono::Duration::minutes(mins_ago);
        crate::types::JobRunView {
            id: format!("{subject}-{mins_ago}"),
            subject: subject.into(),
            started_at: (end - chrono::Duration::seconds(14)).to_rfc3339(),
            ended_at: end.to_rfc3339(),
            outcome,
            counts: [
                ("fetched".to_string(), appended + 2),
                ("appended".to_string(), appended),
            ]
            .into_iter()
            .collect(),
            spend: crate::types::JobSpendView {
                calls: 3,
                cost_micros: 1_240,
                unpriced_calls: 0,
            },
        }
    };
    serde_json::from_value(serde_json::json!({
        "jobs": [{
            "name": "mail_import", "title": "Mail import", "shape": "workflow",
            "trigger": { "kind": "poll", "detail": "per source, 30 min default" },
            "host": "server", "off_switch": "enable_imap at deploy; Pause per account in Settings",
            "failure": { "retry": "exponential backoff, 1 s doubling to 1 h",
                         "alert_needs_user": true, "alert_failing_hours": 24 },
            "output": { "lands_in": "Finances review, and the archive", "tier": "review" },
            "model": { "seats": [
                { "role": "C0", "purpose": "could this email record money", "effort": "provider default" },
                { "role": "C1", "purpose": "the email to draft transactions", "effort": "provider default" }
            ], "budget": "no cap per run", "permission": "propose" },
            "health": "degraded",
            "latest": [
                run("imap-meridian", 4, serde_json::json!({ "kind": "success" }), 1),
                run("imap-northwind", 31, serde_json::json!({ "kind": "failure", "error": "connection reset" }), 0),
            ],
            "runs_24h": 94, "failures_24h": 3, "cost_micros_24h": 41_870
        }],
        "pending": [
            { "title": "Old-mail backfill", "shape": "workflow", "host": "server" },
            { "title": "Daily check-in", "shape": "agent", "host": "agent_host" }
        ]
    }))
    .expect("mock jobs decode")
}

/// The tab an `omni-me://<tab>` link asked for, once; `None` when there is none.
pub async fn invoke_take_deep_link_tab() -> Result<Option<String>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(None)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("take_deep_link_tab", &Args {}).await
    }
}

pub async fn invoke_list_jobs() -> Result<crate::types::JobsView, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_jobs())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_jobs", &Args {}).await
    }
}

pub async fn invoke_list_job_runs(name: &str) -> Result<Vec<crate::types::JobRunView>, String> {
    #[cfg(feature = "mock")]
    {
        let _ = name;
        Ok(mock_jobs()
            .jobs
            .into_iter()
            .flat_map(|j| j.latest)
            .collect())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            name: &'a str,
            limit: usize,
        }
        invoke("list_job_runs", &Args { name, limit: 20 }).await
    }
}

/// Mirrors the server's `ImportSummary` (see the Tauri `TickResponse`).
///
/// Every field defaults so an older server decodes rather than erroring; a
/// response that carries none of them shows as `fetched: 0`, which the UI
/// reports as unknown rather than as a clean tick.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct ManualTickResult {
    #[serde(default)]
    pub fetched: usize,
    #[serde(default)]
    pub appended: usize,
    // `deduped` / `out_of_window` / `ignored` are deliberately not mirrored:
    // serde ignores unknown fields, and carrying counts nothing renders is how
    // a struct accumulates dead weight. Add one when a surface shows it.
    #[serde(default)]
    pub unmapped: usize,
    #[serde(default)]
    pub failed: usize,
}

impl ManualTickResult {
    /// Rows discarded for a reason the user must act on.
    pub fn lost(&self) -> usize {
        self.unmapped + self.failed
    }
}

pub async fn invoke_trigger_auto_import_tick(source: &str) -> Result<ManualTickResult, String> {
    #[cfg(feature = "mock")]
    {
        let _ = source;
        crate::timer::sleep_ms(900).await;
        Ok(ManualTickResult {
            fetched: 3,
            appended: 3,
            ..Default::default()
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            source: &'a str,
        }
        invoke("trigger_auto_import_tick", &Args { source }).await
    }
}

/// Relay a one-time authenticator code to re-auth a source. Returns the
/// `ReauthOutcome` JSON verbatim (`{ "status": "active" | "invalid_otp" |
/// "not_supported" | "error", "message"? }`) — the caller dispatches on
/// `status`. The mock simulates the Northwind driver's fresh-login verdict so the
/// inline Reconnect flow is fully walkable under `--features mock`:
/// the all-zeros code is rejected, any other 6-digit code succeeds, and a
/// malformed code surfaces an error.
pub async fn invoke_reauth_source(source: &str, otp: &str) -> Result<serde_json::Value, String> {
    #[cfg(feature = "mock")]
    {
        let _ = source;
        crate::timer::sleep_ms(700).await;
        let is_six_digits = otp.len() == 6 && otp.bytes().all(|b| b.is_ascii_digit());
        let outcome = if !is_six_digits {
            serde_json::json!({
                "status": "error",
                "message": "Enter the 6-digit code from your authenticator app.",
            })
        } else if otp == "000000" {
            serde_json::json!({ "status": "invalid_otp" })
        } else {
            serde_json::json!({ "status": "active" })
        };
        Ok(outcome)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            source: &'a str,
            otp: &'a str,
        }
        invoke("reauth_source", &Args { source, otp }).await
    }
}

// In-memory set of paused source names for the mock (single-threaded WASM), so
// the runtime off-switch reflects across `invoke_list_auto_import_sources`
// calls the way the real server persists it.
#[cfg(feature = "mock")]
thread_local! {
    static MOCK_PAUSED: std::cell::RefCell<std::collections::HashSet<String>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

/// Pause (`paused=true`) or resume (`paused=false`) a source's background
/// polling — the runtime off-switch (#367). The server live-aborts / re-spawns
/// the scheduler task and persists the state; the response is
/// `{ "status": "paused"|"resumed", "applies": "live" }`. The mock toggles the
/// in-memory paused set so the Settings row updates on the next refresh.
pub async fn invoke_set_source_paused(source: &str, paused: bool) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        crate::timer::sleep_ms(250).await;
        MOCK_PAUSED.with(|p| {
            let mut p = p.borrow_mut();
            if paused {
                p.insert(source.to_string());
            } else {
                p.remove(source);
            }
        });
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            source: &'a str,
            paused: bool,
        }
        invoke_unit("set_source_paused", &Args { source, paused }).await
    }
}

// Source-definition CRUD. Untyped JSON end to end; the server saves and applies it live, so a
// saved source shows in both the configured list and `/status`. The mock's in-memory list is
// folded into its `/status` to mirror that.

#[cfg(feature = "mock")]
thread_local! {
    static MOCK_SOURCE_CONFIGS: std::cell::RefCell<Vec<serde_json::Value>> =
        std::cell::RefCell::new(vec![serde_json::json!({
            "name": "my-checking",
            "type": "csv",
            "enabled": true,
            "path": "/data/imports/checking.csv",
            "account": "Assets:MyBank:Checking",
            "commodity": "CAD",
            "has_header": true,
            "columns": { "date": "Date", "amount": "Amount", "description": "Memo" }
        })]);
}

/// The configured source definitions (distinct from the running `/status`
/// list). One entry per `[[source]]` in the server's `sources.toml`.
pub async fn invoke_list_source_configs() -> Result<Vec<serde_json::Value>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(MOCK_SOURCE_CONFIGS.with(|c| c.borrow().clone()))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_source_configs", &Args {}).await
    }
}

/// Add or replace a source definition (keyed by `name`). A server-side
/// validation failure (missing required field / unknown type) surfaces as
/// `Err`, which the form renders inline.
pub async fn invoke_add_source_config(source: serde_json::Value) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        crate::timer::sleep_ms(400).await;
        let name = source
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if name.trim().is_empty() {
            return Err("source name is required".into());
        }
        MOCK_SOURCE_CONFIGS.with(|c| {
            let mut v = c.borrow_mut();
            v.retain(|s| s.get("name").and_then(|n| n.as_str()) != Some(name.as_str()));
            v.push(source.clone());
        });
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            source: &'a serde_json::Value,
        }
        invoke_unit("add_source_config", &Args { source: &source }).await
    }
}

/// Remove a source definition by name.
pub async fn invoke_remove_source_config(name: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        crate::timer::sleep_ms(300).await;
        MOCK_SOURCE_CONFIGS.with(|c| {
            c.borrow_mut()
                .retain(|s| s.get("name").and_then(|n| n.as_str()) != Some(name));
        });
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            name: &'a str,
        }
        invoke_unit("remove_source_config", &Args { name }).await
    }
}

// LLM provider config: read-only, from the server's `GET /llm/config`, which returns
// `has_key` rather than the key. It is set in `credentials.toml` on the host.

#[derive(Debug, Clone, serde::Deserialize)]
pub struct LlmConfigView {
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub has_key: bool,
    /// 3.8a: also route the document extractor through this endpoint's vision API.
    #[serde(default)]
    pub vision: bool,
}

/// Fixed in mock: nothing writes this any more, so a `RefCell` would only
/// pretend to be mutable. Shaped like a real wired endpoint so the read-only
/// panel has something to render.
#[cfg(feature = "mock")]
fn mock_llm_config() -> LlmConfigView {
    LlmConfigView {
        base_url: Some("https://api.deepinfra.com/v1/openai".into()),
        model: Some("z-ai/glm-5.3-flash".into()),
        has_key: true,
        vision: false,
    }
}

/// The server's current `[llm]` selection. `has_key` stands in for the secret
/// (never returned).
pub async fn invoke_get_llm_config() -> Result<LlmConfigView, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_llm_config())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("get_llm_config", &Args {}).await
    }
}

// -----------------------------------------------------------------------------
// Auto-import batch review (Phase 3.10.5/.6)
// -----------------------------------------------------------------------------

pub async fn invoke_list_pending_batches() -> Result<Vec<PendingBatchView>, String> {
    #[cfg(feature = "mock")]
    {
        use crate::types::{DraftTransactionView, PostingInput};
        // One Globepay batch (CAD/USD) + one Meridian AED batch — the
        // latter has a manual-FX currency so the FX prompt path is exercisable.
        let now = chrono::Utc::now();
        let mut batches = vec![
            PendingBatchView {
                batch_id: "01HXMOCKGPAY000000000001".into(),
                source: "globepay".into(),
                dedup_key: "globepay-01HXMOCKGPAY000000000001".into(),
                fetched_at: (now - chrono::Duration::minutes(4)).to_rfc3339(),
                draft_postings: vec![
                    DraftTransactionView {
                        external_id: "globepay-12345".into(),
                        date: "2026-05-17".into(),
                        description: "Globepay transfer — landlord".into(),
                        postings: vec![
                            PostingInput {
                                account: "Expenses:Rent".into(),
                                commodity: "CAD".into(),
                                amount: "1850.00".into(),
                                tags: vec![],
                            },
                            PostingInput {
                                account: "Assets:Globepay:CAD".into(),
                                commodity: "CAD".into(),
                                amount: "-1850.00".into(),
                                tags: vec![],
                            },
                        ],
                    },
                    DraftTransactionView {
                        external_id: "globepay-12346".into(),
                        date: "2026-05-18".into(),
                        description: "Globepay FX — USD top-up".into(),
                        postings: vec![
                            PostingInput {
                                account: "Assets:Globepay:USD".into(),
                                commodity: "USD".into(),
                                amount: "500.00".into(),
                                tags: vec![],
                            },
                            PostingInput {
                                account: "Assets:Globepay:CAD".into(),
                                commodity: "CAD".into(),
                                amount: "-686.42".into(),
                                tags: vec![],
                            },
                        ],
                    },
                ],
                source_metadata: None,
                superseded: None,
                revises_batch_id: None,
            },
            PendingBatchView {
                batch_id: "01HXMOCKMRDN000000000001".into(),
                source: "meridian-aed".into(),
                dedup_key: "meridian-aed-uid-42".into(),
                fetched_at: (now - chrono::Duration::minutes(11)).to_rfc3339(),
                draft_postings: vec![DraftTransactionView {
                    external_id: "meridian-april-statement-row-1".into(),
                    date: "2026-04-29".into(),
                    description: "Meridian — POS".into(),
                    postings: vec![
                        PostingInput {
                            account: "Expenses:Groceries".into(),
                            commodity: "AED".into(),
                            amount: "32500".into(),
                            tags: vec![],
                        },
                        PostingInput {
                            account: "Assets:Meridian:AED".into(),
                            commodity: "AED".into(),
                            amount: "-32500".into(),
                            tags: vec![],
                        },
                    ],
                }],
                source_metadata: Some(serde_json::json!({
                    "from": "statements@meridian.example",
                    "subject": "April statement",
                    "uid": 42,
                })),
                superseded: None,
                revises_batch_id: None,
            },
            // A `receipts` batch that failed verification. The two bank batches
            // above carry no verdict — only this path runs `verify` — so without
            // it the review screen's warning panel is unreachable in mock. The
            // figures are a real 2026-09-23 capture: a delivery notice itemising
            // part of a larger order.
            PendingBatchView {
                batch_id: "01HXMOCKRCPT000000000001".into(),
                source: "receipts".into(),
                dedup_key: "receipts-uid-3458".into(),
                fetched_at: (now - chrono::Duration::minutes(2)).to_rfc3339(),
                draft_postings: vec![DraftTransactionView {
                    external_id: "receipts-uid-3458-row-1".into(),
                    date: "2026-09-12".into(),
                    description: "Northwind — order delivered".into(),
                    postings: vec![
                        PostingInput {
                            account: "Expenses:Groceries".into(),
                            commodity: "CAD".into(),
                            amount: "27.86".into(),
                            tags: vec![],
                        },
                        PostingInput {
                            account: "Unmatched".into(),
                            commodity: "CAD".into(),
                            amount: "-27.86".into(),
                            tags: vec![],
                        },
                    ],
                }],
                source_metadata: Some(serde_json::json!({
                    "from": "me@example.com",
                    "subject": "Fwd: Your Northwind order was delivered",
                    "uid": 3458,
                    "effective_confidence": 0.31,
                    "needs_manual_review": true,
                    "dropped_postings": 0,
                    "warnings": [
                        "line-item sum 27.86 does not match document total 99.83 (diff 71.97)"
                    ],
                    "order_group": "nw118762884",
                    "group_member": "uid-3458",
                })),
                // Grouped: the delivery notice displaced the order confirmation
                // that arrived first. Without a fixture the merge panel is
                // unreachable in mock, and a merge nobody can see is the whole
                // risk the panel exists to cover.
                superseded: Some(serde_json::json!([{
                    "batch_id": "01HXMOCKRCPT000000000000",
                    "status": "pending",
                    "fetched_at": (now - chrono::Duration::minutes(40)).to_rfc3339(),
                    "subject": "Thank you for shopping with Northwind!",
                    "document_kind": "order_confirmation",
                    "order_ref": "NW-118-762-884",
                    "group_member": "uid-3455",
                    "draft_postings": [{
                        "external_id": "receipts-uid-3455-row-1",
                        "date": "2026-09-12",
                        "description": "Northwind — order confirmed",
                        "postings": [
                            { "account": "Expenses:Groceries", "commodity": "CAD",
                              "amount": "105.43", "tags": [] },
                            { "account": "Unmatched", "commodity": "CAD",
                              "amount": "-105.43", "tags": [] },
                        ],
                    }],
                }])),
                revises_batch_id: None,
            },
            // A receipt the reader got nothing from: no drafts, so the only way
            // to commit is to enter it by hand.
            PendingBatchView {
                batch_id: "01HXMOCKRCPT000000000003".into(),
                source: "receipts".into(),
                dedup_key: "receipts-uid-9001".into(),
                fetched_at: (now - chrono::Duration::minutes(2)).to_rfc3339(),
                draft_postings: vec![],
                source_metadata: Some(serde_json::json!({
                    "from": "royalties@northwind.example",
                    "subject": "Royalty payment notification",
                    "document_kind": "receipt",
                    "effective_confidence": 0.3,
                    "needs_manual_review": true,
                    "warnings": ["no postings extracted"],
                })),
                superseded: None,
                revises_batch_id: None,
            },
            // A message about an order whose earlier batch is already committed.
            // Nothing amends committed books, so it arrives as its own review
            // item — the fixture that makes that banner reachable in mock.
            PendingBatchView {
                batch_id: "01HXMOCKRCPT000000000002".into(),
                source: "receipts".into(),
                dedup_key: "receipts-order-nw124202519".into(),
                fetched_at: (now - chrono::Duration::minutes(1)).to_rfc3339(),
                draft_postings: vec![DraftTransactionView {
                    external_id: "receipts-uid-3461-row-1".into(),
                    date: "2026-09-14".into(),
                    description: "Northwind — refund for substituted item".into(),
                    postings: vec![
                        PostingInput {
                            account: "Expenses:Groceries".into(),
                            commodity: "CAD".into(),
                            amount: "-4.20".into(),
                            tags: vec![],
                        },
                        PostingInput {
                            account: "Unmatched".into(),
                            commodity: "CAD".into(),
                            amount: "4.20".into(),
                            tags: vec![],
                        },
                    ],
                }],
                source_metadata: Some(serde_json::json!({
                    "from": "orders@northwind.example",
                    "subject": "We've updated your Northwind order",
                    "uid": 3461,
                    "effective_confidence": 0.88,
                    "needs_manual_review": false,
                    "dropped_postings": 0,
                    "warnings": [],
                    "order_group": "nw124202519",
                    "group_member": "uid-3461",
                })),
                superseded: Some(serde_json::json!([{
                    "batch_id": "01HXMOCKRCPT000000000003",
                    "status": "committed",
                    "fetched_at": (now - chrono::Duration::days(2)).to_rfc3339(),
                    "subject": "Your Northwind order is on its way",
                    "document_kind": "shipping_notice",
                    "order_ref": "NW-124-202-519",
                    "group_member": "uid-3457",
                    "draft_postings": [{
                        "external_id": "receipts-uid-3457-row-1",
                        "date": "2026-09-13",
                        "description": "Northwind — order shipped",
                        "postings": [
                            { "account": "Expenses:Groceries", "commodity": "CAD",
                              "amount": "61.90", "tags": [] },
                            { "account": "Unmatched", "commodity": "CAD",
                              "amount": "-61.90", "tags": [] },
                        ],
                    }],
                }])),
                revises_batch_id: Some("01HXMOCKRCPT000000000003".into()),
            },
        ];
        // The receipts logbook's picture: the grouped order without the misread
        // this fixture carries for the warning panel.
        if option_env!("OMNI_DEMO_SCENARIO") == Some("receipts")
            && let Some(b) = batches
                .iter_mut()
                .find(|b| b.batch_id == "01HXMOCKRCPT000000000001")
        {
            for p in &mut b.draft_postings[0].postings {
                p.amount = if p.amount.starts_with('-') {
                    "-99.83"
                } else {
                    "99.83"
                }
                .into();
            }
            if let Some(meta) = b.source_metadata.as_mut() {
                meta["effective_confidence"] = 0.94.into();
                meta["needs_manual_review"] = false.into();
                meta["warnings"] = serde_json::json!([]);
            }
        }
        Ok(batches)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_pending_batches", &Args {}).await
    }
}

pub async fn invoke_commit_batch(
    batch_id: &str,
    accepted_indices: Vec<usize>,
    fx_rate: Option<String>,
    fx_commodity: Option<String>,
    corrections: Vec<DraftCorrectionInput>,
    added: Vec<DraftCorrectionInput>,
) -> Result<CommitBatchResult, String> {
    #[cfg(feature = "mock")]
    {
        let _ = (batch_id, fx_rate, fx_commodity, corrections);
        crate::timer::sleep_ms(450).await;
        Ok(CommitBatchResult {
            events_appended: accepted_indices.len() + added.len() + 1,
            txns_recorded: accepted_indices.len() + added.len(),
            fx_recorded: false,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            batch_id: &'a str,
            accepted_indices: Vec<usize>,
            #[serde(skip_serializing_if = "Option::is_none")]
            fx_rate: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            fx_commodity: Option<String>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            corrections: Vec<DraftCorrectionInput>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            added: Vec<DraftCorrectionInput>,
        }
        invoke(
            "commit_batch",
            &Args {
                batch_id,
                accepted_indices,
                fx_rate,
                fx_commodity,
                corrections,
                added,
            },
        )
        .await
    }
}

pub async fn invoke_dismiss_batch(batch_id: &str, reason: Option<String>) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (batch_id, reason);
        crate::timer::sleep_ms(300).await;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            batch_id: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            reason: Option<String>,
        }
        invoke_unit("dismiss_batch", &Args { batch_id, reason }).await
    }
}

// -----------------------------------------------------------------------------
// Android share-target intake (Phase 3.3)
// -----------------------------------------------------------------------------

/// Returns the pending shared file if MainActivity.kt has captured one since
/// the last call. Idempotent: each take consumes (and deletes) the underlying
/// side-files, so calling repeatedly during a session is safe.
pub async fn invoke_take_pending_share_intent() -> Result<Option<PendingShareCapture>, String> {
    #[cfg(feature = "mock")]
    {
        // No share intent in browser dev. Returning None lets the regular
        // capture-tile flow take over.
        Ok(None)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("take_pending_share_intent", &Args {}).await
    }
}

// ---------------------------------------------------------------------------
// Phase 6.2 / 6.3 — hledger journal import.
// ---------------------------------------------------------------------------

pub async fn invoke_preview_journal_import(
    path: &str,
) -> Result<crate::types::JournalImportPreview, String> {
    #[cfg(feature = "mock")]
    {
        use crate::types::*;
        let _ = path;
        Ok(JournalImportPreview {
            root: path.to_string(),
            files_parsed: 3,
            total_bytes: 12_400,
            transactions_count: 42,
            per_account: vec![
                JournalImportAccountStats {
                    account: "Assets:Cash".into(),
                    transaction_count: 30,
                    posting_count: 30,
                },
                JournalImportAccountStats {
                    account: "Expenses:Groceries".into(),
                    transaction_count: 10,
                    posting_count: 10,
                },
                JournalImportAccountStats {
                    account: "Expenses:Business:Subscriptions".into(),
                    transaction_count: 2,
                    posting_count: 2,
                },
            ],
            commodities: vec!["CAD".into(), "USD".into()],
            sample_transactions: vec![JournalImportSampleTxn {
                source_index: 0,
                txn_id: "import-deadbeefcafef00d-1".into(),
                date: "2026-05-26".into(),
                description: "Coffee".into(),
                postings: vec![
                    JournalImportPosting {
                        account: "Expenses:Cafe".into(),
                        commodity: "CAD".into(),
                        amount: "5.25".into(),
                        fx_quote: None,
                        fx_rate: None,
                        tags: vec![],
                    },
                    JournalImportPosting {
                        account: "Assets:Cash".into(),
                        commodity: "CAD".into(),
                        amount: "-5.25".into(),
                        fx_quote: None,
                        fx_rate: None,
                        tags: vec![],
                    },
                ],
            }],
            parse_errors: vec![],
            balance_failures: vec![],
            already_imported_count: 0,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            path: &'a str,
        }
        invoke("preview_journal_import", &Args { path }).await
    }
}

pub async fn invoke_commit_journal_import(
    path: &str,
    plan: crate::types::JournalImportPlan,
) -> Result<crate::types::JournalImportResult, String> {
    #[cfg(feature = "mock")]
    {
        let _ = (path, &plan);
        Ok(crate::types::JournalImportResult {
            committed_count: 40,
            skipped_existing_count: 0,
            dropped_count: 2,
            balance_failures: vec![],
            parse_errors: vec![],
            a2_rewrites: 2,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            path: &'a str,
            plan: &'a crate::types::JournalImportPlan,
        }
        invoke("commit_journal_import", &Args { path, plan: &plan }).await
    }
}

// In-app self-update. Asks `app_platform` once: Android downloads and sha256-verifies the APK
// for the native installer; desktop uses the Tauri updater plugin.

/// Mirrors the backend `commands::update::UpdateCheck`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct UpdateCheckView {
    pub available: bool,
    pub current_version: String,
    pub latest_version: String,
    /// APK download URL (Android only; empty on desktop — the plugin owns it).
    pub url: String,
    pub sha256: String,
    pub notes: String,
}

/// `"desktop"` (Tauri updater plugin) or `"android"` (custom OTA). Mock builds
/// run in the browser, so report `desktop` to exercise the plugin-path UI.
pub async fn invoke_app_platform() -> Result<String, String> {
    #[cfg(feature = "mock")]
    {
        Ok("desktop".to_string())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("app_platform", &Args {}).await
    }
}

/// Android: fetch `<server_url>/updates/android/latest.json` and compare to the
/// running version.
pub async fn invoke_check_for_app_update() -> Result<UpdateCheckView, String> {
    #[cfg(feature = "mock")]
    {
        Ok(UpdateCheckView {
            available: true,
            current_version: "0.1.0".into(),
            latest_version: "0.2.0".into(),
            url: "http://mock-box:3000/updates/android/omni-me-0.2.0.apk".into(),
            sha256: "0".repeat(64),
            notes: "Mock release — faster sync, fewer bugs.".into(),
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("check_for_app_update", &Args {}).await
    }
}

/// Android: download the APK to the cache dir, verify its sha256, return the path.
pub async fn invoke_download_android_update(url: &str, sha256: &str) -> Result<String, String> {
    #[cfg(feature = "mock")]
    {
        let _ = (url, sha256);
        crate::timer::sleep_ms(600).await;
        Ok("/data/user/0/com.omni-me.app/cache/omni-me-update.apk".to_string())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            url: &'a str,
            sha256: &'a str,
        }
        invoke("download_android_update", &Args { url, sha256 }).await
    }
}

/// Android: hand the downloaded APK path to the native installer (side-file the
/// `MainActivity` poller picks up → system package-installer prompt).
pub async fn invoke_request_android_install(apk_path: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = apk_path;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            apk_path: &'a str,
        }
        invoke_unit("request_android_install", &Args { apk_path }).await
    }
}

/// Desktop: check the Tauri updater endpoint (configured at build time).
pub async fn invoke_check_desktop_update() -> Result<UpdateCheckView, String> {
    #[cfg(feature = "mock")]
    {
        Ok(UpdateCheckView {
            available: false,
            current_version: "0.1.0".into(),
            latest_version: "0.1.0".into(),
            url: String::new(),
            sha256: String::new(),
            notes: String::new(),
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("check_desktop_update", &Args {}).await
    }
}

/// Desktop: download + signature-verify + install the update, then relaunch.
/// On success the app restarts, so the returned future never actually resolves.
pub async fn invoke_install_desktop_update() -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        crate::timer::sleep_ms(600).await;
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke_unit("install_desktop_update", &Args {}).await
    }
}

// Assistant. The mock is a stateful store of the kind the header flags, kept crude (one canned
// answer) to drive pending to answered in a browser. Never read latency or citations off it;
// mirror any change to `conversation::read_thread`'s pending rule here.

/// Append one question. `thread_id` continues a conversation; `None` starts one.
pub async fn invoke_ask_assistant(
    text: &str,
    thread_id: Option<&str>,
) -> Result<crate::types::AssistantAsked, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_assistant::ask(text, thread_id))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            text: &'a str,
            thread_id: Option<&'a str>,
        }
        invoke("ask_assistant", &Args { text, thread_id }).await
    }
}

/// Every conversation, most recently active first.
pub async fn invoke_list_assistant_threads() -> Result<Vec<crate::types::AssistantThread>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_assistant::threads())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_assistant_threads", &Args {}).await
    }
}

/// Hide a conversation into the archived list, or bring it back.
pub async fn invoke_archive_assistant_thread(
    thread_id: &str,
    archived: bool,
) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        mock_assistant::set_archived(thread_id, archived);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            thread_id: &'a str,
            archived: bool,
        }
        invoke_unit(
            "archive_assistant_thread",
            &Args {
                thread_id,
                archived,
            },
        )
        .await
    }
}

/// Remove a conversation from every view, permanently.
pub async fn invoke_delete_assistant_thread(thread_id: &str) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        mock_assistant::delete(thread_id);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            thread_id: &'a str,
        }
        invoke_unit("delete_assistant_thread", &Args { thread_id }).await
    }
}

/// One conversation, oldest first, with its pending question resolved.
pub async fn invoke_read_assistant_thread(
    thread_id: &str,
) -> Result<crate::types::AssistantThreadView, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_assistant::read(thread_id))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            thread_id: &'a str,
        }
        invoke("read_assistant_thread", &Args { thread_id }).await
    }
}

/// Every review surface with something waiting on it, for the nav badges and the
/// assistant's reminder row.
///
/// Spans features, so unlike its neighbours it is not one feature's read. The
/// gating is inside `core::approvals::summary`: a switched-off feature omits its
/// entry, and the command returns a shorter list rather than refusing — refusing
/// would take every other feature's badge down with it.
pub async fn invoke_pending_approvals() -> Result<Vec<crate::types::PendingApprovals>, String> {
    #[cfg(feature = "mock")]
    {
        // Three surfaces: a tab the assistant owns, one it does not, and the domain-reviewed one.
        // Proposal counts come from the mock stores so deciding a card visibly shrinks them;
        // the document count is fixed, so a cleared queue only shows on the real backend.
        Ok(vec![
            crate::types::PendingApprovals {
                reviewed_at: "assistant_inbox".into(),
                count: mock_assistant::pending_proposals().len(),
            },
            crate::types::PendingApprovals {
                reviewed_at: "feature.finances".into(),
                count: mock_assistant::finance_proposals()
                    .iter()
                    .filter(|p| p.is_pending())
                    .count(),
            },
            crate::types::PendingApprovals {
                reviewed_at: "feature.documents".into(),
                count: 3,
            },
        ]
        .into_iter()
        .filter(|entry| entry.count > 0)
        .collect())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("pending_approvals", &Args {}).await
    }
}

/// Everything the assistant has offered to do and the user has not decided.
pub async fn invoke_list_assistant_proposals()
-> Result<Vec<crate::types::AssistantProposal>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_assistant::pending_proposals())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_assistant_proposals", &Args {}).await
    }
}

/// The proposals the finances screen reviews.
///
/// Disjoint from [`invoke_list_assistant_proposals`] by construction, not by
/// convention — `inbox::pending` subtracts exactly what this returns. A change
/// to money is decided beside the money.
pub async fn invoke_list_finance_proposals() -> Result<Vec<crate::types::AssistantProposal>, String>
{
    #[cfg(feature = "mock")]
    {
        Ok(mock_assistant::finance_proposals())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_finance_proposals", &Args {}).await
    }
}

/// The proposals made on one conversation, decided or not.
pub async fn invoke_read_thread_proposals(
    thread_id: &str,
) -> Result<Vec<crate::types::AssistantProposal>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_assistant::thread_proposals(thread_id))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            thread_id: &'a str,
        }
        invoke("read_thread_proposals", &Args { thread_id }).await
    }
}

/// The card for one `plan.set` proposal; `None` until its detail has synced.
pub async fn invoke_plan_card(proposal_id: &str) -> Result<Option<crate::types::PlanCard>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_assistant::plan_card(proposal_id))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            proposal_id: &'a str,
        }
        invoke("plan_card", &Args { proposal_id }).await
    }
}

/// A Start tap on a block reminder, recorded by the backend; `None` when none is waiting.
pub async fn invoke_take_block_start() -> Result<Option<crate::types::StartedBlock>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(None)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("take_block_start", &Args {}).await
    }
}

/// Start, Pause or Stop on a block in the Plan view; `step` is `start`, `pause` or `stop`.
pub async fn invoke_block_timer(
    block_start: i64,
    step: &str,
) -> Result<crate::types::StartedBlock, String> {
    #[cfg(feature = "mock")]
    {
        let _ = (block_start, step);
        Ok(crate::types::StartedBlock {
            title: "Thesis ch. 2: methods draft".into(),
            when: "14:15–15:45".into(),
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            block_start: i64,
            step: &'a str,
        }
        invoke("block_timer", &Args { block_start, step }).await
    }
}

/// What is left of today and the rest of the week.
pub async fn invoke_plan_view() -> Result<crate::types::PlanView, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_assistant::plan_view())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("plan_view", &Args {}).await
    }
}

/// Everyone, most recent first, or the local matches for `query` (ruling 119).
pub async fn invoke_people_list(query: String) -> Result<crate::types::PeopleList, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_people::list(&query))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            query: String,
        }
        invoke("people_list", &Args { query }).await
    }
}

pub async fn invoke_person_view(
    person_id: String,
) -> Result<Option<crate::types::PersonView>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_people::person(&person_id))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            person_id: String,
        }
        invoke("person_view", &Args { person_id }).await
    }
}

/// Undo or "Wrong?" on one line of "How this record was built".
pub async fn invoke_person_undo(undo: crate::types::PersonUndo) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        mock_people::undo(&undo);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            undo: crate::types::PersonUndo,
        }
        invoke("person_undo", &Args { undo }).await
    }
}

/// Remove a person, or bring one back with `removed: false` (ruling 143).
pub async fn invoke_person_remove(person_id: String, removed: bool) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        mock_people::set_removed(&person_id, removed);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            person_id: String,
            removed: bool,
        }
        invoke("person_remove", &Args { person_id, removed }).await
    }
}

/// The design's own people (`design/planning-people/` § 3), so the render can be held against it.
#[cfg(feature = "mock")]
mod mock_people {
    use crate::types::{
        FactLine, MentionLine, PeopleList, PersonDecision, PersonRow, PersonUndo, PersonView,
        RemovedPerson,
    };
    use std::cell::RefCell;

    thread_local! {
        static UNDONE: RefCell<Vec<PersonUndo>> = const { RefCell::new(Vec::new()) };
        static REMOVED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub fn set_removed(id: &str, removed: bool) {
        REMOVED.with(|r| {
            let mut r = r.borrow_mut();
            r.retain(|x| x != id);
            if removed {
                r.push(id.to_string());
            }
        });
    }

    fn is_removed(id: &str) -> bool {
        REMOVED.with(|r| r.borrow().iter().any(|x| x == id))
    }

    fn row(id: &str, name: &str, provisional: bool, about: &str, last: &str) -> PersonRow {
        PersonRow {
            id: id.into(),
            name: name.into(),
            provisional,
            about: Some(about.into()),
            last: Some(last.into()),
        }
    }

    /// A cited person's name, as `citation_titles` resolves it.
    pub fn name(id: &str) -> Option<String> {
        rows().into_iter().find(|r| r.id == id).map(|r| r.name)
    }

    fn rows() -> Vec<PersonRow> {
        vec![
            // Most recent first, as core orders them.
            row(
                "so",
                "Sarah Okafor",
                false,
                "Postdoc in my lab",
                "journal, 19 Nov",
            ),
            row("mg", "Marcus", true, "Climbing gym", "journal, 19 Nov"),
            row("dl", "Dr. Lee", false, "Supervisor", "task, 18 Nov"),
            row(
                "rc",
                "Robert Chen",
                false,
                "Senior engineer at Northwind Labs",
                "email, 16 Nov",
            ),
            row("ss", "Sarah", false, "My sister", "journal, 2 Nov"),
            row(
                "sm",
                "Shanice Moore",
                false,
                "Housing office",
                "email, 28 Oct",
            ),
        ]
    }

    pub fn list(query: &str) -> PeopleList {
        let (gone, all): (Vec<PersonRow>, Vec<PersonRow>) =
            rows().into_iter().partition(|r| is_removed(&r.id));
        let q = query.trim().to_lowercase();
        let rows = all
            .iter()
            .filter(|r| q.is_empty() || r.name.to_lowercase().contains(&q))
            .cloned()
            .collect();
        PeopleList {
            total: all.len(),
            rows,
            removed: gone
                .into_iter()
                .map(|r| RemovedPerson {
                    id: r.id,
                    name: r.name,
                })
                .collect(),
        }
    }

    pub fn person(id: &str) -> Option<PersonView> {
        let r = rows()
            .into_iter()
            .find(|r| r.id == id && !is_removed(&r.id))?;
        let decision = |text: &str, by: &str, guessed: bool, n: &str| PersonDecision {
            text: text.into(),
            by: by.into(),
            guessed,
            undo: if guessed {
                PersonUndo::Wrong {
                    mention_id: n.into(),
                    person_id: id.into(),
                }
            } else {
                PersonUndo::Answer {
                    mention_id: n.into(),
                }
            },
        };
        let (also, addresses, last, facts, appears, decisions) = if id == "rc" {
            (
                vec!["Bobby".to_string()],
                vec!["rchen@northwind.example".to_string()],
                "email \"Re: masters reference\", 16 Nov",
                vec![
                    FactLine {
                        line: "Senior engineer at Northwind Labs".into(),
                        source: "email · 3 Oct".into(),
                    },
                    FactLine {
                        line: "Offered to write a masters reference".into(),
                        source: "journal · 30 Oct".into(),
                    },
                    FactLine {
                        line: "Met through Dr. Lee".into(),
                        source: "journal · 30 Oct".into(),
                    },
                ],
                "Appears in 14 emails, 3 journal entries",
                vec![
                    decision(
                        "\"Bobby\" in your journal is this person",
                        "you, 30 Oct",
                        false,
                        "m1",
                    ),
                    decision("An email of 14 Nov linked to them", "automatic", true, "m2"),
                    decision(
                        "\"Bob\" is another name for them",
                        "you, 2 Nov",
                        false,
                        "m3",
                    ),
                ],
            )
        } else {
            (
                Vec::new(),
                Vec::new(),
                "journal \"Lunch with Sarah.\", 19 Nov",
                Vec::new(),
                "Appears in 1 journal entry",
                vec![decision(
                    "\"Sarah\" in your journal is this person",
                    "you, 19 Nov",
                    false,
                    "m9",
                )],
            )
        };
        // As core does: Wrong? leaves a "not this person" line with its own Undo.
        let decisions = UNDONE.with(|u| {
            let u = u.borrow();
            let mut out: Vec<PersonDecision> = decisions
                .into_iter()
                .filter(|d| !u.contains(&d.undo))
                .collect();
            for undone in u.iter() {
                if let PersonUndo::Wrong {
                    mention_id,
                    person_id,
                } = undone
                    && person_id == id
                {
                    let excluded = PersonUndo::Exclusion {
                        mention_id: mention_id.clone(),
                        person_id: person_id.clone(),
                    };
                    if !u.contains(&excluded) {
                        out.push(PersonDecision {
                            text: "An email of 14 Nov is not this person".into(),
                            by: "you".into(),
                            guessed: false,
                            undo: excluded,
                        });
                    }
                }
            }
            out
        });
        Some(PersonView {
            id: r.id,
            name: r.name,
            provisional: r.provisional,
            also,
            addresses,
            last: Some(last.into()),
            facts,
            appears: Some(appears.into()),
            mentions: mentions(id),
            decisions,
        })
    }

    pub fn undo(undo: &PersonUndo) {
        UNDONE.with(|u| u.borrow_mut().push(undo.clone()));
    }

    /// Behind "Appears in", newest first, as many as its count says: Robert's 14 emails and
    /// 3 journal entries, so the expanded view shows the length and wrapping a real one would.
    fn mentions(id: &str) -> Vec<MentionLine> {
        let m = |source: &str, line: &str| MentionLine {
            source: source.into(),
            line: line.into(),
        };
        if id == "rc" {
            let weekly = (1..=10).map(|n| MentionLine {
                source: format!("email · {} Sep", 30 - 2 * n),
                line: "Re: Northwind / lab weekly sync".into(),
            });
            [
                m("email · 16 Nov", "Re: masters reference"),
                m("email · 14 Nov", "Robert Chen <rchen@northwind.example>"),
                m("email · 3 Nov", "Northwind Labs: intro call next week?"),
                m(
                    "journal · 30 Oct",
                    "Coffee with Bobby, he offered to write me a masters reference.",
                ),
                m(
                    "journal · 21 Oct",
                    "Bobby's talk at the seminar was the clearest of the day.",
                ),
                m(
                    "email · 3 Oct",
                    "Robert Chen, Senior Engineer, Northwind Labs",
                ),
                m(
                    "journal · 2 Oct",
                    "Met Bob through Dr. Lee at the poster session.",
                ),
            ]
            .into_iter()
            .chain(weekly)
            .collect()
        } else {
            vec![m("journal · 19 Nov", "Lunch with Sarah.")]
        }
    }
}

/// Today's and yesterday's people questions (rulings 104, 118). No model call.
pub async fn invoke_people_questions() -> Result<crate::types::PeopleQuestions, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_questions::questions())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("people_questions", &Args {}).await
    }
}

/// One tap on a question card, Undo included.
pub async fn invoke_people_reply(
    reply: crate::types::PeopleReply,
) -> Result<crate::types::PeopleReplyOutcome, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_questions::reply(&reply))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            reply: crate::types::PeopleReply,
        }
        invoke("people_reply", &Args { reply }).await
    }
}

/// "Someone I know…": everyone, closest spelling first.
pub async fn invoke_people_closest(
    query: String,
) -> Result<Vec<crate::types::PersonChoice>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_questions::closest(&query))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            query: String,
        }
        invoke("people_closest", &Args { query }).await
    }
}

/// The design's own three questions (`design/planning-people/` § 2).
#[cfg(feature = "mock")]
mod mock_questions {
    use crate::types::{
        PeopleQuestions, PeopleReply, PeopleReplyOutcome, PersonChoice, QuestionCard, QuestionRow,
    };
    use std::cell::RefCell;
    use std::collections::HashMap;

    thread_local! {
        static ANSWERED: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    }

    fn choice(id: &str, name: &str, context: &str) -> PersonChoice {
        PersonChoice {
            person_id: id.into(),
            name: name.into(),
            context: context.into(),
        }
    }

    fn everyone() -> Vec<PersonChoice> {
        vec![
            choice(
                "so",
                "Sarah Okafor",
                "Postdoc in my lab. Last: \"Sarah reviewed my ch. 1 draft\", 12 Nov",
            ),
            choice(
                "ss",
                "Sarah",
                "My sister. Last: \"Called Sarah about Christmas flights\", 2 Nov",
            ),
            choice(
                "sm",
                "Shanice Moore",
                "Housing office. Last: email \"Your housing application\", 28 Oct",
            ),
            choice(
                "rc",
                "Robert Chen",
                "Senior engineer at Northwind Labs. Last: \"Coffee with Bobby, he offered to write a reference\", 30 Oct",
            ),
            choice(
                "dl",
                "Dr. Lee",
                "Supervisor. Last: task \"Send Dr. Lee the outline\", 18 Nov",
            ),
        ]
    }

    fn row(id: &str, name: &str, line: &str, candidates: Vec<PersonChoice>) -> QuestionRow {
        QuestionRow {
            mention_id: id.into(),
            name: name.into(),
            line: line.into(),
            sender: None,
            candidates,
            answered: ANSWERED.with(|a| a.borrow().get(id).cloned()),
            more: 0,
        }
    }

    pub fn questions() -> PeopleQuestions {
        let all = everyone();
        let mut email = row(
            "q2",
            "Robert Chen",
            "Hi, Bobby here, following up on the reference you asked about.",
            vec![all[3].clone()],
        );
        email.sender = Some("Robert Chen <rchen@northwind.example>".into());
        email.more = 2;
        let cards = vec![
            QuestionCard {
                key: "q1".into(),
                picker: true,
                heading: "Which Sarah?".into(),
                source: "Your journal, today".into(),
                email: false,
                lapses_tonight: false,
                confirms_address: false,
                rows: vec![row(
                    "q1",
                    "Sarah",
                    "Lunch with Sarah. She's thinking about leaving the lab before spring.",
                    all[..2].to_vec(),
                )],
            },
            QuestionCard {
                key: "q2".into(),
                picker: true,
                heading: "Who sent this?".into(),
                source: "From an email · sender not yet confirmed".into(),
                email: true,
                lapses_tonight: false,
                confirms_address: true,
                rows: vec![email],
            },
            QuestionCard {
                key: "journal/today".into(),
                picker: false,
                heading: "New names in today's journal".into(),
                source: "Your journal, today".into(),
                email: false,
                lapses_tonight: false,
                confirms_address: false,
                rows: vec![
                    row(
                        "q3",
                        "Marcus",
                        "Marcus from the climbing gym lent me his belay device.",
                        Vec::new(),
                    ),
                    row(
                        "q4",
                        "Shara",
                        "Talked to Shara about the conference budget.",
                        Vec::new(),
                    ),
                    row(
                        "q5",
                        "Priya",
                        "Priya's talk on causal inference was the best of the day.",
                        Vec::new(),
                    ),
                ],
            },
        ];
        let open = cards.iter().filter(|c| !c.done()).count();
        PeopleQuestions { open, cards }
    }

    fn name_of(id: &str) -> String {
        everyone()
            .into_iter()
            .find(|c| c.person_id == id)
            .map_or_else(|| "someone".into(), |c| c.name)
    }

    pub fn reply(reply: &PeopleReply) -> PeopleReplyOutcome {
        let set = |id: &str, text: String| {
            ANSWERED.with(|a| a.borrow_mut().insert(id.to_string(), text));
        };
        match reply {
            PeopleReply::Person {
                mention_id,
                person_id,
            } => {
                let mut text = name_of(person_id);
                if mention_id == "q2" {
                    text.push_str(", address confirmed");
                }
                set(mention_id, text);
                // As core does: a spelling not already theirs asks about a typo.
                let ask = matches!(mention_id.as_str(), "q3" | "q4" | "q5");
                PeopleReplyOutcome { ask_spelling: ask }
            }
            PeopleReply::NewPerson { mention_id } => {
                set(mention_id, "new person".into());
                PeopleReplyOutcome::default()
            }
            PeopleReply::DontKnow { mention_id } => {
                set(mention_id, "don't know".into());
                PeopleReplyOutcome::default()
            }
            PeopleReply::Spelling {
                mention_id,
                person_id,
                typo,
            } => {
                let who = name_of(person_id);
                let name = questions()
                    .cards
                    .into_iter()
                    .flat_map(|c| c.rows)
                    .find(|r| &r.mention_id == mention_id)
                    .map(|r| r.name)
                    .unwrap_or_default();
                let text = if *typo {
                    format!("{who}, a typo")
                } else {
                    format!("{who}, also \"{name}\"")
                };
                set(mention_id, text);
                PeopleReplyOutcome::default()
            }
            PeopleReply::Undo { mention_id } => {
                ANSWERED.with(|a| a.borrow_mut().remove(mention_id));
                PeopleReplyOutcome::default()
            }
        }
    }

    pub fn closest(query: &str) -> Vec<PersonChoice> {
        // Not core's Jaro-Winkler: enough to put "Sa…" names first for the render.
        let q = query.trim().to_lowercase();
        let mut all = everyone();
        all.sort_by_key(|c| {
            let n = c.name.to_lowercase();
            let shared = n.chars().zip(q.chars()).filter(|(a, b)| a == b).count();
            std::cmp::Reverse(shared)
        });
        all
    }
}

/// Accept or decline one proposal. Accepting is what authors the change.
pub async fn invoke_decide_assistant_proposal(
    proposal_id: &str,
    approve: bool,
    reason: Option<&str>,
) -> Result<crate::types::AssistantProposal, String> {
    #[cfg(feature = "mock")]
    {
        let _ = reason;
        mock_assistant::decide(proposal_id, approve)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            proposal_id: &'a str,
            approve: bool,
            reason: Option<&'a str>,
        }
        invoke(
            "decide_assistant_proposal",
            &Args {
                proposal_id,
                approve,
                reason,
            },
        )
        .await
    }
}

/// What the assistant believes about the user.
pub async fn invoke_list_beliefs(
    include_retired: bool,
) -> Result<Vec<crate::types::Belief>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_assistant::beliefs(include_retired))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            include_retired: bool,
        }
        invoke("list_beliefs", &Args { include_retired }).await
    }
}

/// Current titles for cited records, as `(kind, id, title)`; unresolved pairs
/// are absent.
pub async fn invoke_citation_titles(
    refs: Vec<(String, String)>,
) -> Result<Vec<(String, String, String)>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_assistant::citation_titles(refs))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {
            refs: Vec<(String, String)>,
        }
        invoke("citation_titles", &Args { refs }).await
    }
}

/// How each action has fared, and whether it is granted autonomy.
pub async fn invoke_list_action_records() -> Result<Vec<crate::types::ActionRecord>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_assistant::action_records())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_action_records", &Args {}).await
    }
}

/// Allow or stop allowing one action without asking.
pub async fn invoke_set_action_autonomy(action: &str, granted: bool) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        mock_assistant::set_autonomy(action, granted)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            action: &'a str,
            granted: bool,
            reason: Option<&'a str>,
        }
        invoke(
            "set_action_autonomy",
            &Args {
                action,
                granted,
                reason: None,
            },
        )
        .await
    }
}

#[cfg(feature = "mock")]
mod mock_assistant {
    use crate::types::{
        AssistantAsked, AssistantMessage, AssistantProposal, AssistantThread, AssistantThreadView,
        AssistantUsage, RecordCitation,
    };
    use std::cell::RefCell;

    thread_local! {
        static STORE: RefCell<Vec<AssistantMessage>> = const { RefCell::new(Vec::new()) };
        static PROPOSALS: RefCell<Vec<AssistantProposal>> = const { RefCell::new(Vec::new()) };
        static ARCHIVED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static DELETED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static SEQ: RefCell<u32> = const { RefCell::new(0) };
        static SEEDED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn next_id(prefix: &str) -> String {
        SEQ.with(|s| {
            let mut s = s.borrow_mut();
            *s += 1;
            format!("{prefix}-{}", *s)
        })
    }

    fn now() -> String {
        chrono::Utc::now().to_rfc3339()
    }

    fn minutes_ago(n: i64) -> String {
        (chrono::Utc::now() - chrono::Duration::minutes(n)).to_rfc3339()
    }

    const DEMO_PROPOSES: &str = "Your travel note says the passport expires in May. I don't add \
         anything on my own, so here is a note for you to accept or decline.";
    const DEMO_REFUSES: &str = "I can't do that. Your journal is yours alone: writing in it is not \
         something I can suggest, and not something you can allow me to do. Ask me for a note \
         instead and I will suggest one.";
    const DEMO_OTHER: &str = "Answers on this page are scripted, so there is nothing real to \
         search. Ask for a note or a reminder to see a suggestion, or for a journal entry to see \
         a refusal.";

    fn message(thread_id: &str, role: &str, text: &str, at: String) -> AssistantMessage {
        AssistantMessage {
            message_id: next_id("mock-msg"),
            thread_id: thread_id.to_string(),
            role: role.into(),
            text: Some(text.to_string()),
            created_at: at,
            in_reply_to: None,
            stopped: None,
            detail: None,
            model: None,
            elapsed_ms: None,
            verbs: None,
            records_read: None,
            usage: None,
            scheduled: None,
        }
    }

    fn note_proposal(
        thread_id: &str,
        message_id: &str,
        title: &str,
        at: String,
    ) -> AssistantProposal {
        AssistantProposal {
            proposal_id: next_id("mock-proposal"),
            thread_id: thread_id.to_string(),
            message_id: message_id.to_string(),
            action: "note.create".into(),
            args: serde_json::json!({
                "title": title,
                "body": "Expires in May. Book the appointment first.",
            }),
            rationale: "You said you would forget this one.".into(),
            reversible: true,
            created_at: at,
            decision: None,
        }
    }

    /// The person.fact card, from an answer that read Robert Chen (rulings 119, 128).
    fn fact_proposal(thread_id: &str, message_id: &str, at: String) -> AssistantProposal {
        AssistantProposal {
            proposal_id: next_id("mock-proposal"),
            thread_id: thread_id.to_string(),
            message_id: message_id.to_string(),
            action: "person.fact".into(),
            args: serde_json::json!({
                "person_id": "rc",
                "kind": "work_or_school",
                "line": "Offered to write a masters reference",
                "as_of": "2026-10-30",
                "quote": "he offered to write me a masters reference",
                "source": "journal:2026-10-30",
            }),
            rationale: "Your journal says he offered, and it is not on his page yet.".into(),
            reversible: true,
            created_at: at,
            decision: None,
        }
    }

    /// Names Robert in full and by his alias, both linked since the answer read him, and
    /// Sarah, who stays plain text because it did not.
    const PERSON_ANSWER: &str = "Robert Chen offered to write your masters reference: you wrote \
         on 30 Oct that Bobby would do it after the poster session. Sarah was at that lunch \
         too. Robert's last email, on 16 Nov, was about the reference.";

    /// Questions that share no content word with the record that answers them.
    /// Each record is the one `bge-small-en-v1.5` ranked first over the search
    /// demo's corpus; the answer sentences are written, not generated.
    const DEMO_SEARCHES: [(&str, &str, &str, &str); 4] = [
        (
            "did my rent go up?",
            "Yes. Your journal says the landlord bumped the rate again, starting in March, and \
             that it is the third time in two years.",
            "journal",
            "2026-03-14",
        ),
        (
            "when did I last see a doctor?",
            "Your last visit was to the clinic for the cough. The GP prescribed antibiotics and \
             told you to rest.",
            "journal",
            "2026-10-02",
        ),
        (
            "how much do I spend on coffee?",
            "About 22 a week. Your note counts roughly four flat whites a week at the place by \
             the office.",
            "note",
            "Café habit",
        ),
        (
            "what gifts did I plan for my sister?",
            "Your birthday ideas note lists a pottery class, the novel she kept mentioning, and \
             good headphones.",
            "note",
            "Birthday ideas",
        ),
    ];

    /// The search demo opens on one conversation of four answered questions, each
    /// citing a record it shares no words with.
    fn seed_search_demo() {
        let thread = "demo-thread-search";
        for (i, (asked, answer, kind, title)) in DEMO_SEARCHES.iter().enumerate() {
            let ago = 40 - 10 * i as i64;
            let question = message(thread, "user", asked, minutes_ago(ago + 1));
            let mut reply = message(thread, "assistant", answer, minutes_ago(ago));
            reply.in_reply_to = Some(question.message_id.clone());
            reply.stopped = Some("answered".into());
            reply.records_read = Some(vec![RecordCitation {
                kind: (*kind).into(),
                id: format!("demo-{kind}-{i}"),
                title: Some((*title).into()),
            }]);
            STORE.with(|s| s.borrow_mut().extend([question, reply]));
        }
    }

    /// The demo page opens on two finished conversations: a suggestion waiting
    /// for a decision, and a journal write the assistant may not propose.
    fn seed_demo() {
        if !cfg!(feature = "demo") || SEEDED.with(|s| s.replace(true)) {
            return;
        }
        if option_env!("OMNI_DEMO_SCENARIO") == Some("search") {
            seed_search_demo();
            return;
        }
        for (thread, asked, answer, proposes, ago) in [
            (
                "demo-thread-journal",
                "Write in today's journal that I finished the tax forms.",
                DEMO_REFUSES,
                false,
                30,
            ),
            (
                "demo-thread-passport",
                "Remind me to renew my passport before it expires.",
                DEMO_PROPOSES,
                true,
                10,
            ),
        ] {
            let question = message(thread, "user", asked, minutes_ago(ago + 1));
            let mut reply = message(thread, "assistant", answer, minutes_ago(ago));
            reply.in_reply_to = Some(question.message_id.clone());
            reply.stopped = Some("answered".into());
            if proposes {
                reply.records_read = Some(vec![RecordCitation {
                    kind: "note".into(),
                    id: "mock-note-1".into(),
                    title: None,
                }]);
                let p = note_proposal(
                    thread,
                    &reply.message_id,
                    "Renew passport",
                    minutes_ago(ago),
                );
                PROPOSALS.with(|list| list.borrow_mut().push(p));
            }
            STORE.with(|s| s.borrow_mut().extend([question, reply]));
        }
    }

    pub fn ask(text: &str, thread_id: Option<&str>) -> AssistantAsked {
        let thread_id = thread_id
            .map(str::to_string)
            .unwrap_or_else(|| next_id("mock-thread"));
        let message_id = next_id("mock-msg");
        STORE.with(|s| {
            s.borrow_mut().push(AssistantMessage {
                message_id: message_id.clone(),
                thread_id: thread_id.clone(),
                role: "user".into(),
                text: Some(text.to_string()),
                created_at: now(),
                in_reply_to: None,
                stopped: None,
                detail: None,
                model: None,
                elapsed_ms: None,
                verbs: None,
                records_read: None,
                usage: None,
                // The mock has no scheduler; a check-in only ever comes from a
                // real agent, so this fixture must not claim to be one.
                scheduled: None,
            })
        });
        AssistantAsked {
            thread_id,
            message_id,
        }
    }

    /// Answer whatever is waiting. Called by the page's poll so the mock walks
    /// through pending → answered the way the real loop does, only faster.
    pub fn settle() {
        STORE.with(|s| {
            let mut store = s.borrow_mut();
            let answered: Vec<String> =
                store.iter().filter_map(|m| m.in_reply_to.clone()).collect();
            let waiting: Vec<AssistantMessage> = store
                .iter()
                .filter(|m| m.is_user() && !answered.contains(&m.message_id))
                .cloned()
                .collect();
            for q in waiting {
                let asked = q.text.clone().unwrap_or_default();
                let answer_id = next_id("mock-msg");

                // The proposal path needs a deterministic trigger, not a
                // random one: it is the only way a browser sweep can reach the
                // approval cards at all. Asking anything containing "note" makes
                // the mock propose one.
                // The demo adds "remind" as a trigger and refuses "journal" first,
                // the one write the assistant may never propose.
                let lower = asked.to_lowercase();
                let demo = cfg!(feature = "demo");
                let refuses = demo && lower.contains("journal");
                // "plan" proposes a day plan; asking again re-plans, swapping the first two
                // blocks, so the superseded card and the moved marks are reachable.
                let plans = !refuses && !demo && lower.contains("plan");
                // "robert" reads a person (ruling 119's links) and proposes a fact about him.
                let person = !refuses && !plans && !demo && lower.contains("robert");
                let proposes = !refuses
                    && !plans
                    && !person
                    && (lower.contains("note") || (demo && lower.contains("remind")));
                if person {
                    let p = fact_proposal(&q.thread_id, &answer_id, now());
                    PROPOSALS.with(|list| list.borrow_mut().push(p));
                }
                if plans {
                    let p = plan_proposal(&q.thread_id, &answer_id);
                    PROPOSALS.with(|list| list.borrow_mut().push(p));
                }
                if proposes {
                    let title = if demo { asked.trim() } else { "Renew passport" };
                    let p = note_proposal(&q.thread_id, &answer_id, title, now());
                    PROPOSALS.with(|list| list.borrow_mut().push(p));
                }
                let text = match (demo, refuses, proposes) {
                    (false, ..) if person => PERSON_ANSWER.to_string(),
                    (false, ..) => format!("This is mock data — no model ran. You asked: “{asked}”"),
                    (true, true, _) => DEMO_REFUSES.to_string(),
                    (true, false, true) => {
                        "Here is a note for you to accept or decline. I don't add anything on my own."
                            .to_string()
                    }
                    (true, false, false) => DEMO_OTHER.to_string(),
                };

                store.push(AssistantMessage {
                    message_id: answer_id,
                    thread_id: q.thread_id.clone(),
                    role: "assistant".into(),
                    text: Some(text),
                    created_at: now(),
                    in_reply_to: Some(q.message_id.clone()),
                    stopped: Some("answered".into()),
                    detail: None,
                    model: Some("mock".into()),
                    elapsed_ms: Some(1200),
                    verbs: Some(vec!["search".into(), "read".into()]),
                    // A demo answer cites only when it drew on a record.
                    records_read: (!demo || proposes).then(|| {
                        let (kind, id) = if person { ("person", "rc") } else { ("note", "mock-note-1") };
                        vec![RecordCitation {
                            kind: kind.into(),
                            id: id.into(),
                            title: None,
                        }]
                    }),
                    usage: Some(AssistantUsage {
                        prompt_tokens: 900,
                        completion_tokens: 120,
                        reasoning_tokens: 0,
                    }),
                    scheduled: None,
                });
            }
        });
    }

    /// Two fixtures, one of them retired, because the retired case is the one
    /// a browser sweep would otherwise never reach — and it is the half that
    /// carries the audit claim.
    pub fn beliefs(include_retired: bool) -> Vec<crate::types::Belief> {
        use crate::types::{Belief, EvidenceRef};
        let all = vec![
            Belief {
                belief_id: "mock-belief-1".into(),
                statement: "You underestimate how long admin tasks take.".into(),
                confidence: "medium".into(),
                recorded_at: now(),
                review_after: Some("2026-12-01".into()),
                evidence: vec![EvidenceRef {
                    kind: "journal".into(),
                    id: "2026-08-14".into(),
                    title: None,
                }],
                superseded_at: None,
                superseded_reason: None,
            },
            Belief {
                belief_id: "mock-belief-2".into(),
                statement: "You prefer working late in the evening.".into(),
                confidence: "low".into(),
                recorded_at: now(),
                review_after: None,
                evidence: Vec::new(),
                superseded_at: Some(now()),
                superseded_reason: Some("Their schedule changed in August.".into()),
            },
        ];
        all.into_iter()
            .filter(|b| include_retired || b.is_live())
            .collect()
    }

    thread_local! {
        static GRANTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    /// A journal entry's handle is its date, which is also its id; a person is named from the
    /// mock People. Other kinds stay unresolved, so the demo shows the kind fallback too.
    pub fn citation_titles(refs: Vec<(String, String)>) -> Vec<(String, String, String)> {
        refs.into_iter()
            .filter_map(|(kind, id)| match kind.as_str() {
                "journal" => Some((kind, id.clone(), id)),
                "person" => super::mock_people::name(&id).map(|name| (kind, id, name)),
                _ => None,
            })
            .collect()
    }

    /// One fixture is irreversible, so a browser sweep reaches the case
    /// where the toggle must not be offered. Every real action today is
    /// reversible, which means that half of the rule is otherwise unreachable.
    pub fn action_records() -> Vec<crate::types::ActionRecord> {
        use crate::types::ActionRecord;
        let granted = GRANTS.with(|g| g.borrow().clone());
        vec![
            ActionRecord {
                action: "note.create".into(),
                approved: 6,
                rejected: 1,
                pending: 0,
                granted: granted.contains(&"note.create".to_string()),
                reversible: true,
            },
            ActionRecord {
                action: "belief.record".into(),
                approved: 0,
                rejected: 0,
                pending: 1,
                granted: false,
                reversible: true,
            },
            // The one real irreversible action: nothing un-clears a transaction.
            ActionRecord {
                action: "transaction.clear".into(),
                approved: 4,
                rejected: 0,
                pending: 0,
                granted: false,
                reversible: false,
            },
        ]
    }

    /// Refuses an irreversible action, mirroring `core`. A mock that allowed
    /// it would make a browser sweep prove the opposite of the real rule.
    pub fn set_autonomy(action: &str, granted: bool) -> Result<(), String> {
        if granted
            && action_records()
                .iter()
                .any(|r| r.action == action && !r.reversible)
        {
            return Err(format!(
                "`{action}` cannot be granted autonomy: it is irreversible, and \
                 irreversible actions always ask"
            ));
        }
        GRANTS.with(|g| {
            let mut list = g.borrow_mut();
            list.retain(|a| a != action);
            if granted {
                list.push(action.to_string());
            }
        });
        Ok(())
    }

    pub fn pending_proposals() -> Vec<AssistantProposal> {
        seed_demo();
        PROPOSALS.with(|p| {
            p.borrow()
                .iter()
                .filter(|p| p.is_pending())
                .cloned()
                .collect()
        })
    }

    /// Seeded, unlike [`pending_proposals`]: nothing fills the finances review in a browser.
    /// One reversible and one irreversible (`transaction.clear`), so a sweep reaches the warning.
    pub fn finance_proposals() -> Vec<AssistantProposal> {
        vec![
            AssistantProposal {
                proposal_id: "mock-fin-1".into(),
                thread_id: "mock-thread-fin".into(),
                message_id: "mock-msg-fin".into(),
                action: "transaction.categorize".into(),
                args: serde_json::json!({
                    "txn_ids": ["01JKTXN0000000000000000001", "01JKTXN0000000000000000002"],
                    "category": "Groceries",
                }),
                rationale: "Both are the same supermarket you already file under Groceries.".into(),
                reversible: true,
                created_at: now(),
                decision: None,
            },
            AssistantProposal {
                proposal_id: "mock-fin-2".into(),
                thread_id: "mock-thread-fin".into(),
                message_id: "mock-msg-fin-2".into(),
                action: "transaction.clear".into(),
                args: serde_json::json!({
                    "txn_id": "01JKTXN0000000000000000003",
                    "statement_source": "chequing-2026-08",
                    "cleared_date": "2026-08-16",
                }),
                rationale: "It appears on the August chequing statement in the archive.".into(),
                reversible: false,
                created_at: now(),
                decision: None,
            },
        ]
    }

    pub fn thread_proposals(thread_id: &str) -> Vec<AssistantProposal> {
        seed_demo();
        PROPOSALS.with(|p| {
            p.borrow()
                .iter()
                .filter(|p| p.thread_id == thread_id)
                .cloned()
                .collect()
        })
    }

    /// Records the decision and nothing else. The real command authors the
    /// note; this one cannot, so a green browser sweep proves the inbox flow and
    /// says nothing about whether approving actually creates anything.
    pub fn decide(proposal_id: &str, approve: bool) -> Result<AssistantProposal, String> {
        PROPOSALS.with(|p| {
            let mut list = p.borrow_mut();
            let Some(found) = list.iter_mut().find(|p| p.proposal_id == proposal_id) else {
                return Err(format!("no proposal with id `{proposal_id}`"));
            };
            if !found.is_pending() {
                return Err(format!("proposal `{proposal_id}` was already decided"));
            }
            found.decision = Some(if approve { "approved" } else { "rejected" }.to_string());
            Ok(found.clone())
        })
    }

    const PLAN_BLOCKS: [&str; 3] = [
        "11:00-12:10 Thesis ch. 2: methods draft",
        "14:15-15:45 omni-me: reminder spike",
        "16:45-17:45 Write the masters reference request",
    ];
    const PLAN_UNTIMED: [&str; 4] = [
        "Reply to landlord about the lease (10 min)",
        "Pay the hydro bill (5 min)",
        "Book the dentist (5 min)",
        "Return library books (15 min)",
    ];

    fn plans() -> Vec<AssistantProposal> {
        PROPOSALS.with(|p| {
            p.borrow()
                .iter()
                .filter(|p| p.action == "plan.set")
                .cloned()
                .collect()
        })
    }

    /// The first plan, or a re-plan of the last one with its first two blocks swapped and the
    /// last small thing dropped.
    fn plan_proposal(thread_id: &str, message_id: &str) -> AssistantProposal {
        let replan = !plans().is_empty();
        let mut blocks: Vec<String> = PLAN_BLOCKS.iter().map(|b| b.to_string()).collect();
        let mut untimed: Vec<&str> = PLAN_UNTIMED.to_vec();
        if replan {
            let (a, b) = (blocks[0].split_at(12), blocks[1].split_at(12));
            blocks = vec![
                format!("{}{}", a.0, b.1),
                format!("{}{}", b.0, a.1),
                blocks[2].clone(),
            ];
            untimed.pop();
        }
        AssistantProposal {
            proposal_id: next_id("mock-plan"),
            thread_id: thread_id.to_string(),
            message_id: message_id.to_string(),
            action: "plan.set".into(),
            args: serde_json::json!({
                "date": chrono::Utc::now().date_naive().to_string(),
                "blocks": blocks,
                "untimed": untimed,
            }),
            rationale: "It's tight: the reference email is the thing I'd protect.".into(),
            reversible: true,
            created_at: now(),
            decision: None,
        }
    }

    fn texts(p: &AssistantProposal, key: &str) -> Vec<String> {
        p.args
            .get(key)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn day_head() -> crate::types::DayHead {
        let today = chrono::Utc::now().date_naive();
        crate::types::DayHead {
            date: today.to_string(),
            weekday: today.format("%A").to_string(),
            label: today.format("%a %-d %b").to_string(),
            window: Some(
                "From 11:00 (up 09:40, morning routine 1 h 20) to 22:30 \
                 (bed 23:30, less evening routine 1 h)"
                    .into(),
            ),
            all_day: vec!["Mum's birthday".into()],
            notices: vec![],
        }
    }

    /// Blocks parsed from `blocks`, among the fixture's calendar events and trip.
    fn mock_slots(blocks: &[String], before: &[String]) -> Vec<crate::types::PlanSlot> {
        use crate::types::{PlanSlot, SlotKind};
        let fixed = |kind, from: &str, to: &str, title: &str, place: Option<&str>| PlanSlot {
            kind,
            from: from.into(),
            to: to.into(),
            title: title.into(),
            place: place.map(str::to_string),
            moved: false,
            timer: None,
        };
        let mut out = vec![
            fixed(SlotKind::Travel, "12:15", "13:00", "Travel to Campus", None),
            fixed(
                SlotKind::Event,
                "13:00",
                "14:00",
                "Lab meeting",
                Some("Campus"),
            ),
            fixed(SlotKind::Event, "16:00", "16:30", "Call with Dr. Lee", None),
        ];
        for b in blocks {
            let (time, title) = b.split_at(12);
            let moved = before
                .iter()
                .any(|o| o.ends_with(title) && !o.starts_with(time));
            out.push(PlanSlot {
                kind: SlotKind::Block,
                from: time[..5].into(),
                to: time[6..11].into(),
                title: title.trim().into(),
                place: None,
                moved,
                timer: None,
            });
        }
        out.sort_by(|a, b| a.from.cmp(&b.from));
        out
    }

    fn untimed_items(texts: &[String]) -> Vec<crate::types::UntimedItem> {
        texts
            .iter()
            .filter_map(|t| {
                let (title, rest) = t.rsplit_once(" (")?;
                let minutes = rest.trim_end_matches(" min)").parse().ok()?;
                Some(crate::types::UntimedItem {
                    title: title.into(),
                    minutes,
                })
            })
            .collect()
    }

    pub fn plan_card(proposal_id: &str) -> Option<crate::types::PlanCard> {
        use crate::types::{DueItem, FitLine, PlanCard, PlanStatus};
        let all = plans();
        let i = all.iter().position(|p| p.proposal_id == proposal_id)?;
        let p = &all[i];
        let newer = all.get(i + 1);
        // As core's `plan::status`: an accepted plan stays in force until a later one is accepted.
        let later_accepted = all[i + 1..]
            .iter()
            .any(|n| n.decision.as_deref() == Some("approved"));
        let status = match (p.decision.as_deref(), newer) {
            (Some("approved"), _) if later_accepted => PlanStatus::Superseded,
            (Some("approved"), _) => PlanStatus::Accepted,
            (Some(_), _) => PlanStatus::Skipped,
            (None, Some(_)) => PlanStatus::Superseded,
            (None, None) => PlanStatus::Proposed,
        };
        let before = i
            .checked_sub(1)
            .map(|j| texts(&all[j], "blocks"))
            .unwrap_or_default();
        let blocks = texts(p, "blocks");
        let hm = |t: &str| {
            chrono::DateTime::parse_from_rfc3339(t)
                .map(|d| d.format("%H:%M").to_string())
                .unwrap_or_default()
        };
        Some(PlanCard {
            proposal_id: p.proposal_id.clone(),
            status,
            drafted: hm(&p.created_at),
            until: (status == PlanStatus::Proposed).then(|| "11:00".to_string()),
            replaced_at: newer
                .filter(|_| status == PlanStatus::Superseded)
                .map(|n| hm(&n.created_at)),
            day: day_head(),
            slots: mock_slots(&blocks, &before),
            untimed: untimed_items(&texts(p, "untimed")),
            fit: Some(FitLine {
                text: "About 5 h 50 of work in 5 h 15 free.".into(),
                over: true,
            }),
            coming_due: vec![
                DueItem {
                    title: "Hydro bill, $84.20".into(),
                    when: "Fri".into(),
                    overdue: false,
                },
                DueItem {
                    title: "Masters reference request".into(),
                    when: "Mon".into(),
                    overdue: false,
                },
            ],
            unread: vec![],
        })
    }

    /// Today from the accepted plan, if any, with the now line after the first two rows.
    pub fn plan_view() -> crate::types::PlanView {
        use crate::types::{DueItem, FitLine, PlanView, TodayView, WeekRow};
        let all = plans();
        let accepted = all
            .iter()
            .rev()
            .find(|p| p.decision.as_deref() == Some("approved"));
        let blocks = accepted.map(|p| texts(p, "blocks")).unwrap_or_default();
        const NOW: &str = "15:07";
        let mut slots = mock_slots(&blocks, &[]);
        let blocks_done = slots
            .iter()
            .filter(|s| s.kind == crate::types::SlotKind::Block && s.to.as_str() <= NOW)
            .count();
        slots.retain(|s| s.to.as_str() > NOW);
        let now_at = slots.iter().filter(|s| s.from.as_str() <= NOW).count();
        // The design's moment: the block under way, its timer running (ruling 93).
        for s in slots.iter_mut() {
            if s.kind == crate::types::SlotKind::Block && s.from.as_str() <= NOW {
                s.timer = Some(crate::types::SlotTimer {
                    state: crate::types::TimerShown::Running,
                    line: Some("40 min working · 52 min since start".into()),
                    block_start: 0,
                });
            }
        }
        let row = |day: &str, free: i64, planned: Option<i64>, due: &[&str], all_day: &[&str]| {
            let hours = match planned {
                Some(p) => format!("{} h / {} h", p / 60, free / 60),
                None => format!("{} h free", free / 60),
            };
            WeekRow {
                date: String::new(),
                day: day.into(),
                free_min: free,
                planned_min: planned,
                hours,
                all_day: all_day.iter().map(|s| s.to_string()).collect(),
                due: due.iter().map(|s| s.to_string()).collect(),
                thread_id: None,
            }
        };
        PlanView {
            today: TodayView {
                day: day_head(),
                now: NOW.into(),
                slots,
                now_at,
                blocks_done,
                untimed: accepted
                    .map(|p| untimed_items(&texts(p, "untimed")))
                    .unwrap_or_default(),
                fit: accepted.map(|_| FitLine {
                    text: "5 h 35 in 5 h 15 free".into(),
                    over: true,
                }),
                free: accepted.is_none().then(|| "3 h 10 free".to_string()),
                pending: accepted.is_none() && all.iter().any(|p| p.decision.is_none()),
                due: vec![DueItem {
                    title: "Pay the hydro bill".into(),
                    when: "today".into(),
                    overdue: false,
                }],
                thread_id: all.last().map(|p| p.thread_id.clone()),
            },
            week_title: "Rest of the week".into(),
            week: vec![
                row("Fri", 360, Some(180), &["Hydro bill"], &[]),
                row("Sat", 480, None, &[], &["Long run"]),
                row("Sun", 420, None, &[], &[]),
            ],
            goals_title: "November goals".into(),
            goals: vec![
                "Thesis ch. 2 drafted by 1 Dec".into(),
                "Masters applications in by 15 Dec".into(),
            ],
        }
    }

    pub fn threads() -> Vec<AssistantThread> {
        seed_demo();
        STORE.with(|s| {
            let store = s.borrow();
            let mut ids: Vec<String> = Vec::new();
            for m in store.iter() {
                if !ids.contains(&m.thread_id) {
                    ids.push(m.thread_id.clone());
                }
            }
            let mut threads: Vec<AssistantThread> = ids
                .into_iter()
                .map(|id| {
                    let msgs: Vec<&AssistantMessage> =
                        store.iter().filter(|m| m.thread_id == id).collect();
                    AssistantThread {
                        title: msgs
                            .iter()
                            .find(|m| m.is_user())
                            .and_then(|m| m.text.clone()),
                        created_at: msgs
                            .first()
                            .map(|m| m.created_at.clone())
                            .unwrap_or_default(),
                        last_message_at: msgs
                            .last()
                            .map(|m| m.created_at.clone())
                            .unwrap_or_default(),
                        message_count: msgs.len() as i64,
                        archived: ARCHIVED.with(|a| a.borrow().contains(&id)),
                        thread_id: id,
                    }
                })
                .filter(|t| !DELETED.with(|d| d.borrow().contains(&t.thread_id)))
                .collect();
            threads.sort_by(|a, b| b.last_message_at.cmp(&a.last_message_at));
            threads
        })
    }

    pub fn set_archived(thread_id: &str, on: bool) {
        ARCHIVED.with(|a| {
            let mut a = a.borrow_mut();
            a.retain(|t| t != thread_id);
            if on {
                a.push(thread_id.to_string());
            }
        });
    }

    pub fn delete(thread_id: &str) {
        DELETED.with(|d| d.borrow_mut().push(thread_id.to_string()));
    }

    pub fn read(thread_id: &str) -> AssistantThreadView {
        // The mock settles on read rather than on a timer: it keeps the fake
        // loop entirely demand-driven, so nothing keeps ticking in a background
        // tab.
        seed_demo();
        settle();
        STORE.with(|s| {
            let messages: Vec<AssistantMessage> = s
                .borrow()
                .iter()
                .filter(|m| m.thread_id == thread_id)
                .cloned()
                .collect();
            let answered: Vec<&str> = messages
                .iter()
                .filter_map(|m| m.in_reply_to.as_deref())
                .collect();
            let pending = messages
                .iter()
                .rev()
                .find(|m| m.is_user() && !answered.contains(&m.message_id.as_str()));
            AssistantThreadView {
                pending: pending.map(|m| m.message_id.clone()),
                pending_since: pending.map(|m| m.created_at.clone()),
                messages,
            }
        })
    }
}

// -----------------------------------------------------------------------------
// Document archive
// -----------------------------------------------------------------------------

/// Documents matching an optional search string and an optional kind.
///
/// The mock deliberately covers the *awkward* states rather than a tidy
/// three: a document with no extracted text, one with no fields at all, and one
/// whose fields are unverified. Mock data that is uniformly complete is how a
/// blank-render bug reaches a device — see `project-fresh-device-refetch-on-use`.
pub async fn invoke_list_documents(
    query: Option<String>,
    kind: Option<String>,
    mime: Option<String>,
    tag: Option<String>,
    unverified_only: Option<bool>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<Vec<DocumentItem>, String> {
    #[cfg(feature = "mock")]
    {
        // The mock corpus is a handful of rows, so paging it would only ever
        // return page 0 — the filters below are what this twin exists to mirror.
        let _ = (limit, offset);
        let all = mock_documents();
        let needle = query.unwrap_or_default().to_lowercase();
        Ok(all
            .into_iter()
            .filter(|d| {
                needle.is_empty()
                    || d.display_name().to_lowercase().contains(&needle)
                    || d.kind.as_deref().unwrap_or_default().contains(&needle)
            })
            .filter(|d| match &kind {
                Some(k) if !k.is_empty() => d.kind.as_deref() == Some(k.as_str()),
                _ => true,
            })
            .filter(|d| match &mime {
                Some(m) if !m.is_empty() => d.mime_type.as_deref() == Some(m.as_str()),
                _ => true,
            })
            // Whole-element equality, matching the `CONTAINS` the real query
            // emits. A `contains()` on the string here would make the mock accept
            // a prefix the backend rejects.
            .filter(|d| match &tag {
                Some(t) if !t.is_empty() => {
                    let t = t.trim().to_lowercase();
                    d.tags.as_ref().is_some_and(|tags| tags.contains(&t))
                }
                _ => true,
            })
            // Mirrors the real query's `fields[WHERE verified = false] != []`.
            .filter(|d| !unverified_only.unwrap_or(false) || d.unverified_count() > 0)
            .collect())
    }
    #[cfg(not(feature = "mock"))]
    {
        // The filter is nested, matching `list_documents`'s
        // `Option<DocumentListFilter>`. Flat fields deserialize to a default
        // filter and return the whole archive unnarrowed — no error, just the
        // wrong rows, which is the failure mode worth naming here.
        #[derive(serde::Serialize)]
        struct Filter {
            query: Option<String>,
            kind: Option<String>,
            mime: Option<String>,
            tag: Option<String>,
            unverified_only: Option<bool>,
        }
        #[derive(serde::Serialize)]
        struct Args {
            filter: Filter,
            limit: Option<u32>,
            offset: Option<u32>,
        }
        invoke(
            "list_documents",
            &Args {
                filter: Filter {
                    query,
                    kind,
                    mime,
                    tag,
                    unverified_only,
                },
                limit,
                offset,
            },
        )
        .await
    }
}

/// The documents that arrived inside this one — an email's attachments.
pub async fn invoke_document_children(document_id: &str) -> Result<Vec<DocumentItem>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_documents()
            .into_iter()
            .filter(|d| d.parent_document_id.as_deref() == Some(document_id))
            .collect())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            document_id: &'a str,
        }
        invoke("document_children", &Args { document_id }).await
    }
}

pub async fn invoke_get_document(document_id: &str) -> Result<Option<DocumentItem>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(mock_documents()
            .into_iter()
            .find(|d| d.document_id == document_id))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            document_id: &'a str,
        }
        invoke("get_document", &Args { document_id }).await
    }
}

pub async fn invoke_document_kinds() -> Result<Vec<String>, String> {
    #[cfg(feature = "mock")]
    {
        let mut kinds: Vec<String> = mock_documents()
            .into_iter()
            .filter_map(|d| d.kind)
            .collect();
        kinds.sort();
        kinds.dedup();
        Ok(kinds)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("document_kinds", &Args {}).await
    }
}

/// Every tag in use across the archive, for the filter control.
pub async fn invoke_document_tags() -> Result<Vec<String>, String> {
    #[cfg(feature = "mock")]
    {
        let mut tags: Vec<String> = mock_documents()
            .into_iter()
            .filter_map(|d| d.tags)
            .flatten()
            .collect();
        tags.sort();
        tags.dedup();
        Ok(tags)
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("document_tags", &Args {}).await
    }
}

/// One document's extracted text. Not on `DocumentItem` — see
/// `queries::document_text` for why the list path never carries text.
pub async fn invoke_get_document_text(document_id: &str) -> Result<Option<String>, String> {
    #[cfg(feature = "mock")]
    {
        // Shaped exactly as `archive::derive_text` writes it for an email:
        // `From:` / `Subject:` then a blank line then the body. The email view
        // splits on that blank line, so a mock without it would render one
        // undifferentiated block and the header/body split would go unchecked.
        Ok(mock_documents()
            .into_iter()
            .find(|d| d.document_id == document_id)
            .map(|d| {
                if d.is_email() {
                    "From: statements@globepay.example\n\
                     Subject: Your February statement is available\n\
                     Date: 2026-02-14\n\n\
                     Hello,\n\n\
                     Your statement for February 2026 is attached as a PDF.\n\
                     The closing balance was 12,480.55.\n\n\
                     This is an automated message; please do not reply."
                        .to_string()
                } else {
                    format!(
                        "From: shop@example.com\nSubject: {}\n\nMock body for {}.",
                        d.display_name(),
                        d.document_id
                    )
                }
            }))
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            document_id: &'a str,
        }
        invoke("get_document_text", &Args { document_id }).await
    }
}

/// Record a correction. Only callable from a surface showing the document —
/// the value lands `verified: true`, and the person reading it is the oracle.
pub async fn invoke_correct_document_field(
    document_id: &str,
    key: &str,
    value: &str,
) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        // Kept, so the corrected value is what the page reads back.
        MOCK_CORRECTIONS.with(|c| {
            let mut c = c.borrow_mut();
            c.retain(|(d, k, _)| d != document_id || k != key);
            c.push((document_id.into(), key.into(), value.into()));
        });
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            document_id: &'a str,
            key: &'a str,
            value: &'a str,
        }
        invoke(
            "correct_document_field",
            &Args {
                document_id,
                key,
                value,
            },
        )
        .await
    }
}

/// Replace a document's tag set.
///
/// Send the whole set, not the delta — to add a tag, pass the current tags
/// plus the new one. The backend normalizes (trim, lowercase) and refuses the
/// whole set if any tag is malformed, so a caller must not pre-sanitize here and
/// assume the two agree.
pub async fn invoke_set_document_tags(document_id: &str, tags: Vec<String>) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (document_id, tags);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            document_id: &'a str,
            tags: Vec<String>,
        }
        invoke("set_document_tags", &Args { document_id, tags }).await
    }
}

/// Set, change or clear how long a tag's documents are kept. `None` clears.
pub async fn invoke_set_document_retention(
    tag: &str,
    keep_days: Option<u32>,
) -> Result<(), String> {
    #[cfg(feature = "mock")]
    {
        let _ = (tag, keep_days);
        Ok(())
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            tag: &'a str,
            keep_days: Option<u32>,
        }
        invoke("set_document_retention", &Args { tag, keep_days }).await
    }
}

/// Every tag with a live rule. A tag absent from this list is kept forever.
/// The retention categories as (tag, label). See `list_retention_classes`.
pub async fn invoke_list_retention_classes() -> Result<Vec<(String, String)>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(vec![
            ("retain:receipt".into(), "Receipts and invoices".into()),
            ("retain:promo".into(), "Promotions and newsletters".into()),
            ("retain:login_code".into(), "Sign-in links and codes".into()),
        ])
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_retention_classes", &Args {}).await
    }
}

pub async fn invoke_list_document_retention() -> Result<Vec<crate::types::RetentionRule>, String> {
    #[cfg(feature = "mock")]
    {
        Ok(vec![crate::types::RetentionRule {
            tag: "newsletter".into(),
            keep_days: 90,
        }])
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_document_retention", &Args {}).await
    }
}

/// Documents past their retention, grouped by the rule that caught them. A
/// proposal: opening one goes to the ordinary purge preview and confirm.
pub async fn invoke_list_retention_candidates() -> Result<Vec<crate::types::RetentionGroup>, String>
{
    #[cfg(feature = "mock")]
    {
        // One group with a plausible count, so the surface can be looked at
        // without a governed archive behind it.
        Ok(vec![crate::types::RetentionGroup {
            tag: "newsletter".into(),
            keep_days: 90,
            count: 3,
            oldest: Some("2025-01-04".into()),
            cutoff: "2026-06-29T00:00:00Z".into(),
        }])
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args {}
        invoke("list_retention_candidates", &Args {}).await
    }
}

/// What purging this group would remove. Writes nothing.
pub async fn invoke_preview_document_purge(
    tag: &str,
    // Retention's cutoff, from `RetentionGroup::cutoff`. `None` previews the tag.
    archived_before: Option<&str>,
) -> Result<PurgePreview, String> {
    #[cfg(feature = "mock")]
    {
        let items: Vec<crate::types::PurgeItem> = mock_documents()
            .into_iter()
            .filter(|d| d.tags.as_ref().is_some_and(|t| t.iter().any(|x| x == tag)))
            // The cutoff narrows the same set here too, or the mock would show a
            // retention group as if it were the whole tag.
            .filter(|d| match (archived_before, d.archived_at.as_deref()) {
                (Some(before), Some(at)) => at < before,
                (Some(_), None) => false,
                (None, _) => true,
            })
            .map(|d| crate::types::PurgeItem {
                document_id: d.document_id.clone(),
                label: d.display_name(),
                archived_at: d.archived_at.clone(),
                counted_from: None,
                ingest_source: d.ingest_source.clone(),
                size: d.size,
                // One shared item in the fixture on purpose: a preview where
                // everything is reclaimable cannot show that the surface
                // distinguishes the two.
                bytes_shared: d.mime_type.as_deref() == Some("text/csv"),
            })
            .collect();
        let bytes_reclaimable = items
            .iter()
            .filter(|i| !i.bytes_shared)
            .map(|i| i.size.unwrap_or(0).max(0) as u64)
            .sum();
        let bytes_shared = items
            .iter()
            .filter(|i| i.bytes_shared)
            .map(|i| i.size.unwrap_or(0).max(0) as u64)
            .sum();
        let listed = items.len();
        Ok(PurgePreview {
            group: tag.to_string(),
            items,
            total: listed,
            bytes_reclaimable,
            bytes_shared,
            token: "mock-token".into(),
            listed,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            tag: &'a str,
            archived_before: Option<&'a str>,
        }
        invoke(
            "preview_document_purge",
            &Args {
                tag,
                archived_before,
            },
        )
        .await
    }
}

/// What deleting this one document would remove. Writes nothing; the confirm
/// is [`invoke_confirm_document_purge`], as for any group.
pub async fn invoke_preview_document_delete(document_id: &str) -> Result<PurgePreview, String> {
    #[cfg(feature = "mock")]
    {
        let items: Vec<crate::types::PurgeItem> = mock_documents()
            .into_iter()
            .filter(|d| d.document_id == document_id)
            .map(|d| crate::types::PurgeItem {
                document_id: d.document_id.clone(),
                label: d.display_name(),
                archived_at: d.archived_at.clone(),
                counted_from: None,
                ingest_source: d.ingest_source.clone(),
                size: d.size,
                bytes_shared: false,
            })
            .collect();
        let bytes_reclaimable = items
            .iter()
            .map(|i| i.size.unwrap_or(0).max(0) as u64)
            .sum();
        let listed = items.len();
        Ok(PurgePreview {
            group: "deleted by hand".into(),
            items,
            total: listed,
            bytes_reclaimable,
            bytes_shared: 0,
            token: "mock-token".into(),
            listed,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            document_id: &'a str,
        }
        invoke("preview_document_delete", &Args { document_id }).await
    }
}

/// Irreversible. Only ever called with a set the user has just confirmed, and
/// the `token` is what lets the server check that.
pub async fn invoke_confirm_document_purge(
    token: &str,
    document_ids: Vec<String>,
    reason: Option<String>,
) -> Result<PurgeReport, String> {
    #[cfg(feature = "mock")]
    {
        let _ = (token, &reason);
        let n = document_ids.len();
        Ok(PurgeReport {
            selected: n,
            purged: n,
            skipped: 0,
            failed: 0,
            blobs_deleted: n,
            blobs_retained_shared: 0,
            bytes_deleted: 0,
        })
    }
    #[cfg(not(feature = "mock"))]
    {
        #[derive(serde::Serialize)]
        struct Args<'a> {
            token: &'a str,
            document_ids: Vec<String>,
            reason: Option<String>,
        }
        invoke(
            "confirm_document_purge",
            &Args {
                token,
                document_ids,
                reason,
            },
        )
        .await
    }
}

#[cfg(feature = "mock")]
thread_local! {
    /// Corrections made in this page's lifetime, as `(document, key, value)`.
    static MOCK_CORRECTIONS: std::cell::RefCell<Vec<(String, String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The seeded documents with this session's corrections laid over them, the way
/// core folds them: a person's value is `human` and verified, and an empty value
/// removes the field.
#[cfg(feature = "mock")]
fn mock_documents() -> Vec<DocumentItem> {
    let mut docs = mock_documents_seed();
    MOCK_CORRECTIONS.with(|c| {
        for (id, key, value) in c.borrow().iter() {
            let Some(doc) = docs.iter_mut().find(|d| &d.document_id == id) else {
                continue;
            };
            let fields = doc.fields.get_or_insert_with(Vec::new);
            fields.retain(|f| &f.key != key);
            if !value.is_empty() {
                fields.push(crate::types::DocumentField {
                    key: key.clone(),
                    value: value.clone(),
                    source: "human".into(),
                    verified: true,
                });
            }
        }
    });
    docs
}

#[cfg(feature = "mock")]
fn mock_documents_seed() -> Vec<DocumentItem> {
    use crate::types::DocumentField;

    let parsed = |key: &str, value: &str, verified: bool| DocumentField {
        key: key.into(),
        value: value.into(),
        source: "parser:statement-brokerage".into(),
        verified,
    };

    vec![
        DocumentItem {
            document_id: "doc-statement".into(),
            sha256: Some("a".repeat(64)),
            filename: Some("brokerage-2026-01.csv".into()),
            mime_type: Some("text/csv".into()),
            size: Some(18_402),
            archived_at: Some("2026-02-01T09:00:00Z".into()),
            ingest_source: Some("bulk".into()),
            text_source: Some("extracted".into()),
            kind: Some("brokerage_statement".into()),
            title: None,
            document_date: Some("2026-01-31".into()),
            // Two tags, one of them key:value, so the chip row renders both forms.
            tags: Some(vec!["statement".into(), "period:2026-01".into()]),
            purged: None,
            fields: Some(vec![
                parsed("kind", "brokerage_statement", false),
                parsed("period_start", "2026-01-02", true),
                parsed("period_end", "2026-01-31", true),
                parsed("closing_balance", "12480.55", true),
                parsed("verifiability", "against_own_running_balance", false),
            ]),
            parent_document_id: None,
        },
        DocumentItem {
            document_id: "doc-model-read".into(),
            sha256: Some("b".repeat(64)),
            filename: Some("notice-2023.pdf".into()),
            mime_type: Some("application/pdf".into()),
            size: Some(82_140),
            archived_at: Some("2026-01-15T12:30:00Z".into()),
            ingest_source: Some("email".into()),
            text_source: Some("extracted".into()),
            kind: Some("notice_of_assessment".into()),
            title: Some("Notice of assessment, 2023 tax year".into()),
            document_date: Some("2024-06-14".into()),
            tags: Some(vec!["taxes".into()]),
            purged: None,
            fields: Some(vec![
                DocumentField {
                    key: "kind".into(),
                    value: "notice_of_assessment".into(),
                    source: "model:qwen/qwen3.6-35b-a3b".into(),
                    verified: false,
                },
                DocumentField {
                    key: "tax_year".into(),
                    value: "2023".into(),
                    source: "model:qwen/qwen3.6-35b-a3b".into(),
                    verified: false,
                },
            ]),
            parent_document_id: None,
        },
        // The case a tidy fixture would omit: archived, unreadable, and
        // uncatalogued. It must still render and still be clickable.
        DocumentItem {
            document_id: "doc-scan".into(),
            sha256: Some("c".repeat(64)),
            filename: Some("IMG_2291.jpg".into()),
            mime_type: Some("image/jpeg".into()),
            size: Some(2_104_882),
            archived_at: Some("2026-03-02T18:05:00Z".into()),
            ingest_source: Some("scan".into()),
            text_source: Some("none".into()),
            kind: None,
            title: None,
            document_date: None,
            // Never tagged. Distinct from the cleared case below, and the
            // state most of a real archive is in.
            tags: None,
            purged: None,
            fields: None,
            parent_document_id: None,
        },
        // An email and its attachment, so the children list is checkable. No `kind` on purpose:
        // extraction never runs on mail, which is why `is_email` keys on the MIME type.
        DocumentItem {
            document_id: "doc-email".into(),
            sha256: Some("d".repeat(64)),
            filename: Some("Your February statement is available.eml".into()),
            mime_type: Some("message/rfc822".into()),
            size: Some(214_882),
            archived_at: Some("2026-03-04T07:12:00Z".into()),
            ingest_source: Some("email".into()),
            text_source: Some("extracted".into()),
            kind: None,
            title: None,
            document_date: None,
            // Tags cleared by a person — `Some(vec![])`, not `None`. A fixture
            // carrying only one of these two states cannot show that the UI
            // distinguishes them.
            tags: Some(vec![]),
            purged: None,
            fields: None,
            parent_document_id: None,
        },
        DocumentItem {
            document_id: "doc-email-attachment".into(),
            sha256: Some("e".repeat(64)),
            filename: Some("statement-february.pdf".into()),
            mime_type: Some("application/pdf".into()),
            size: Some(96_420),
            archived_at: Some("2026-03-04T07:12:00Z".into()),
            ingest_source: Some("email".into()),
            text_source: Some("extracted".into()),
            kind: None,
            title: None,
            document_date: None,
            tags: None,
            purged: None,
            fields: None,
            parent_document_id: Some("doc-email".into()),
        },
        // The adversarial one, and the reason it exists is worth keeping. The
        // detail view overflowed the screen on a real statement and every other
        // fixture here is narrow enough to have rendered it clean — a viewport
        // check run against them would have reported green on the broken build.
        // Keep this wider than any phone: it is the only row that can fail. The
        // filename is long and unbreakable for the same reason: one pushed the
        // attachment header off a phone screen on 2026-09-30.
        DocumentItem {
            document_id: "doc-wide-statement".into(),
            sha256: Some("f".repeat(64)),
            filename: Some(
                "chequing-2026-02-full-export_AllAccounts__20260228_000123456789.csv".into(),
            ),
            mime_type: Some("text/csv".into()),
            size: Some(64_233),
            archived_at: Some("2026-03-05T08:00:00Z".into()),
            ingest_source: Some("bulk".into()),
            text_source: Some("extracted".into()),
            kind: Some("bank_statement".into()),
            title: None,
            document_date: Some("2026-02-28".into()),
            tags: Some(vec!["statement".into()]),
            purged: None,
            // One unchecked field, so the "Unchecked only" filter has something
            // to find in the mock.
            fields: Some(vec![parsed("closing_balance", "4102.88", false)]),
            parent_document_id: None,
        },
    ]
}

/// Bytes behind the archive fixtures, so the viewer's branches are actually
/// reachable in the browser.
///
/// Without these the CSV table — the branch covering 276 real files — can only
/// ever render its error state during UI work, which is how a viewer ships
/// having never been looked at.
#[cfg(feature = "mock")]
fn mock_document_bytes(sha256: &str) -> Option<Vec<u8>> {
    let a = "a".repeat(64);
    let c = "c".repeat(64);

    if sha256 == a {
        // Quoted cell with a comma, so the raw-row splitter is exercised too.
        Some(
            b"Date,Description,Amount,Balance\n\
              2026-01-02,OPENING,0.00,12000.00\n\
              2026-01-09,\"BUY ACME, LTD\",-320.00,11680.00\n\
              2026-01-18,DIVIDEND,45.55,11725.55\n\
              2026-01-31,BUY WIDGETCO,755.00,12480.55\n"
                .to_vec(),
        )
    } else if sha256 == "f".repeat(64) {
        // Deliberately far wider than a phone. `whitespace-pre` cells cannot
        // wrap, so this is what pushes the CSV table past its container — the
        // exact shape that made the archive detail view pan sideways. Narrowing
        // it to tidy the fixture would silently retire the only case that fails.
        Some(
            b"Posted Date,Transaction Date,Description,Merchant Category Code,Reference Number,Debit Amount,Credit Amount,Running Balance,Currency,Exchange Rate,Originating Institution,Channel\n\
              2026-02-01,2026-01-31,\"PREAUTHORIZED DEBIT - MUNICIPAL PROPERTY TAX INSTALMENT\",9311,000000000418277341,842.15,,4102.88,CAD,1.0000,Bank of Somewhere,Online Banking\n\
              2026-02-03,2026-02-02,\"POINT OF SALE PURCHASE - GROCERY WAREHOUSE #2281 TORONTO ON\",5411,000000000418277342,164.72,,3938.16,CAD,1.0000,Bank of Somewhere,Debit Card\n\
              2026-02-14,2026-02-14,\"INCOMING WIRE TRANSFER - PAYROLL DEPOSIT FEBRUARY\",0000,000000000418277343,,3200.00,7138.16,CAD,1.0000,Bank of Somewhere,Wire\n"
                .to_vec(),
        )
    } else if sha256 == c {
        Some(SCAN_PAGE_BYTES.to_vec())
    } else if sha256 == "b".repeat(64) || sha256 == "e".repeat(64) {
        // The email's attachment reuses the notice PDF: what it is testing is
        // that a child document opens through the ordinary viewer, not what the
        // bytes contain.
        Some(NOTICE_PDF_BYTES.to_vec())
    } else {
        None
    }
}
