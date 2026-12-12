//! Native Browser/request ownership. One registry belongs to the Runtime owner;
//! native pointers leave it only inside a CEF UI-sequence call.
#![cfg(all(target_os = "windows", target_arch = "x86_64"))]

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    num::NonZeroUsize,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering},
    },
};

use cef::*;
use cef_rs_core::{
    contracts::{
        BrowserConfig, BrowserId, BrowserOptions, BrowserSnapshot, BrowserSurfaceMode,
        CefFeatureState, CreateError, PixelRect, RenderPreference, RendererState,
        RuntimeGeneration, SessionState, Viewport, zoom_level_to_milli,
    },
    ime::{ImeReportedBounds, ImeSnapshot, ImeState},
    input::{InputEvent, InputKind, InputResetReason, InputSnapshot, Utf16Range},
    js_bridge::{
        EvalError, EvalLedger, EvalOutcome, EvalRequestId, JsBridgeConfig, JsFrameScope,
        MAX_JS_MESSAGE_QUEUE_PER_BROWSER, normalize_eval_timeout_ms, validate_script,
    },
    mailbox::{FrameMailbox, WakeTicket},
    ports::{
        BrowserCommand, BrowserControl, BrowserEngine, BrowserEvent, BrowserEventEnvelope,
        BrowserEventSink, CloseCompletion, CloseMode, CloseResult, CloseTicket, CommandEnvelope,
        CommandId, EngineError, FrameSink, FrameSource, MouseClick, MouseModifiers, PolicyAction,
        PublishResult, RequestId, SurfaceKind, UiDispatcher,
    },
    session::{AcceptedCommand, Session},
};

use crate::{
    attachment::AttachmentError,
    before_unload::{BeforeUnloadRequests, ClosePromptCut, PendingBeforeUnload},
    client::{
        BrowserClientBuilder, BrowserClientState, ViewportState, new_frame_mailbox, pixel_extent,
    },
    executor::{Executor, NativeAudit, TaskPayload},
    policy_native::NativePolicy,
    profile_flush::CookieFlushRegistry,
    profiles::ProfileManager,
};

mod attachments;
mod browser_creation;
mod close;
mod commands;
mod control;
mod devtools_and_print;
mod engine;
mod events_and_frames;
mod execute;
mod fast_paths;
mod input_and_eval;
mod lifecycle;
mod menus_and_dialogs;
mod probes;
mod requests;
mod setup;

use control::*;
pub(crate) use control::{RuntimeBrowserControl, wake_frames};
use engine::*;
use fast_paths::*;

/// Mutable part is held only by the owner thread and CEF UI callbacks; no
/// native reference is dereferenced while publishing host events.
struct RegistryState {
    browsers: BTreeMap<BrowserId, Entry>,
    draining: bool,
}

// Registry lookups clone this Rust allocation only. The single CEF wrapper is
// adopted before locking and released by the last owner outside registry locks.
// Native API borrows/clones still require their original thread/scope checks.
type NativeBrowser = Arc<Browser>;

struct Entry {
    session: Session,
    /// Monotonic main-frame document epoch; incremented on real LoadStarted.
    document_epoch: u64,
    viewport: Arc<ViewportState>,
    store: Arc<FrameMailbox>,
    client_state: Option<Arc<BrowserClientState>>,
    #[cfg(feature = "test-support")]
    frame_probe_final: Option<crate::test_support::FrameProbeState>,
    #[cfg(feature = "test-support")]
    menu_probe_final: Option<Arc<crate::menu_probe::MenuProbe>>,
    /// Retained pure diagnostic endpoint; GPU refs must retire on CEF UI before
    /// the Browser terminal transition, even if a callback still owns its client.
    capture: Option<Arc<crate::capture::CaptureEndpoint>>,
    recovery: Option<Arc<crate::resize::ResizeState>>,
    /// Durable wrapper adopted in OnAfterCreated; Arc::clone is CEF-free.
    /// OnBeforeClose takes the slot out; task-local owners retire outside locks.
    native: Option<NativeBrowser>,
    close_mode: Option<CloseMode>,
    close_completion: Option<CloseCompletion>,
    close_prompt_cut: Option<ClosePromptCut>,
    policy_pending: BTreeSet<PolicyAction>,
    policy_posted: bool,
    close_sent: bool,
    /// Strongest close task already queued. Repeated identical host requests do
    /// not post duplicate UI work; only a Graceful -> Force escalation adds one.
    close_posted: Option<CloseMode>,
    /// A Force escalation must issue one new native close even when a Graceful
    /// close was already dispatched.
    force_sent: bool,
    /// Test-support only: keep the close intent/tombstone but do not dispatch
    /// the real native close, so a host/deadline can observe a genuinely live
    /// Browser during drainage.
    #[cfg(any(test, feature = "test-support"))]
    close_deferred: bool,
    /// Set by OnBeforeClose before any local release. While it is true the
    /// instance stays `Closing`: the terminal state is published only after the
    /// native reference, handler state and captured continuations are really
    /// gone, so the main thread can never observe a premature Ready.
    cleanup_started: bool,
    capture_cleanup_deferred: bool,
    /// True once a Created event was published, so exactly one matching Closed
    /// event is emitted and the host never sees an unbalanced close.
    created_reported: bool,
    /// True once `browser_host_create_browser` accepted the request. From then
    /// on only OnAfterCreated/OnBeforeClose can make the instance terminal.
    create_issued: bool,
    /// Armed only after CEF returned acceptance and before OnAfterCreated.
    #[cfg(feature = "test-support")]
    late_create_probe: Option<u8>,
    #[cfg(feature = "test-support")]
    command_pressure: Option<crate::test_support::CommandPressure>,
    /// One-shot view attachment claim. Sticky for the whole instance lifetime:
    /// a claim is never released, so a dropped unused token still forbids a
    /// second view from binding the same Browser.
    view_attachment_claimed: bool,
    input: Option<crate::input::NativeInput>,
    input_shadow: crate::input::NativeInput,
    input_outstanding: BTreeSet<u64>,
    input_deferred: Vec<CommandEnvelope>,
    input_reset_ready: bool,
    input_reset_posted: bool,
    input_cleanup_running: bool,
    deferred_force_dialog: Option<PendingBeforeUnload>,
    force_close_returned: bool,
    accepts_text: bool,
    close_waiting_input: Option<DeferredClose>,
    /// Latest owned IME composition geometry plus its revision. Never text and
    /// never a native reference; cleared by reset/close/draining and by a lost
    /// text target, so a late callback cannot revive a closed instance.
    ime: ImeState,
    ux_events: VecDeque<BrowserEvent>,
    js_bridge: JsBridgeConfig,
    headless_cdp_enabled: bool,
    js_messages: VecDeque<BrowserEvent>,
    eval_events: VecDeque<BrowserEvent>,
    ax_tree: Arc<crate::accessibility::RuntimeAccessibilityState>,
    cursor_slot: cef_rs_core::cursor::CursorSlot,
    native_context_menu: cef_rs_core::menu::NativeContextMenuSlot,
    native_hwnd: Option<crate::native_hwnd::ChildHwndState>,
    drag_target_op: Arc<AtomicU32>,
    osr_drag_active: Arc<AtomicBool>,
    fast_mouse: Arc<FastMouseMoveQueue>,
    fast_osr_drag: Arc<FastOsrDragSlot>,
    fast_zoom: Arc<FastZoomSlot>,
    input_mouse_cuts: BTreeMap<u64, u64>,
    routing: Arc<crate::client::PopupAndNavRoutingState>,
}

struct DeferredClose {
    mode: CloseMode,
    ticket: Option<CloseTicket>,
}

impl Entry {
    fn sync_fast_mouse_ready(&self, draining: bool) {
        let snap = self.session.snapshot();
        let live = !draining
            && !self.cleanup_started
            && snap.state == SessionState::Alive
            && snap.renderer.state != RendererState::Terminated;
        let ready = live
            && !self.session.surface_mode().is_native_child_hwnd()
            && !self.session.input_reset_pending()
            && !self.session.input_retired();
        self.fast_mouse.set_ready(ready);
        self.fast_osr_drag.set_ready(ready);
        self.fast_zoom.set_ready(live);
    }

    fn matches_close_prompt(&self, cut: &ClosePromptCut) -> bool {
        !self.cleanup_started
            && self.session.snapshot().state == SessionState::Closing
            && self
                .close_prompt_cut
                .as_ref()
                .is_some_and(|current| current.same_attempt(cut))
    }

    fn restore_input(&mut self, mut ledger: crate::input::NativeInput) {
        ledger.admitted = self.input_shadow.admitted;
        ledger.rejected = self.input_shadow.rejected;
        if self.input_shadow.cleanup_failed {
            ledger.cleanup_failed = true;
            if ledger.last_native_error.is_none() {
                ledger.last_native_error = self.input_shadow.last_native_error.clone();
            }
        }
        self.input_shadow = ledger.clone();
        self.input = Some(ledger);
    }

    fn close_deferred(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.close_deferred
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            false
        }
    }
}

/// A continuation captured from a native UI callback. It is taken out of the
/// map and invoked exactly once outside every registry lock.
struct PendingRequest {
    cancel: Box<dyn FnOnce() + Send + 'static>,
}

pub(crate) struct UiRegistry {
    runtime: RuntimeGeneration,
    events: Arc<dyn BrowserEventSink>,
    frames: Arc<dyn FrameSink>,
    ui: Arc<dyn UiDispatcher>,
    state: Mutex<RegistryState>,
    /// Pending native continuations (beforeunload, dialogs, menus). This is a
    /// real request table, not a counter: each entry owns its cancel callback.
    requests: Mutex<BTreeMap<(u64, u64), PendingRequest>>,
    executor: OnceLock<Weak<Executor>>,
    /// Weak by design: the registry must not keep the profile table (and its
    /// native references) alive after the runtime released it.
    profiles: OnceLock<Weak<ProfileManager>>,
    flushes: OnceLock<Weak<CookieFlushRegistry>>,
    profile_cookies: OnceLock<Weak<crate::profile_cookies::ProfileCookieRegistry>>,
    policy: OnceLock<Arc<NativePolicy>>,
    dialogs: BeforeUnloadRequests,
    pub(crate) menus: crate::menu_native::NativeMenus,
    pub(crate) menu_bridge: crate::menu_bridge::MenuBridge,
    pub(crate) sources: Arc<crate::source_view::SourceViews>,
    pub(crate) finds: Arc<crate::find::Finds>,
    pub(crate) host_find_source: crate::host_find_source::HostFindSourceBook,
    pub(crate) prints: crate::print_operations::PrintOperations,
    /// Accounting only; no DevTools capability is enabled until a real managed
    /// auxiliary client/window service supplies the native retirement evidence.
    pub(crate) devtools: Arc<crate::devtools::DevToolsLedger>,
    pub(crate) auxiliary_native: crate::devtools::resources::NativeAuxiliaries,
    pub(crate) auxiliary_windows: crate::devtools::windows::NativeWindows,
    pub(crate) popups: Arc<crate::popup_window::PopupLedger>,
    pub(crate) host_requests: Arc<crate::host_requests::HostRequestManager>,
    pub(crate) pdf_exports: Arc<crate::pdf_export::PdfExportRegistry>,
    pub(crate) nav_history: crate::navigation_history::NavigationHistoryRegistry,
    pub(crate) headless_cdp: Arc<crate::headless_cdp::HeadlessCdpManager>,
    pub(crate) outbound_drags: Arc<crate::outbound_drag::OutboundDragManager>,
    pub(crate) frame_texts: Arc<crate::frame_text::FrameTextLedger>,
    url_requests: OnceLock<Weak<crate::url_request::UrlRequestManager>>,
    #[cfg(feature = "test-support")]
    probe_dialogs: Mutex<BTreeMap<BrowserId, crate::dialog_probe::DialogProbe>>,
    #[cfg(feature = "test-support")]
    probe_renderers: Mutex<BTreeMap<BrowserId, crate::renderer_probe::RendererProbe>>,
    #[cfg(feature = "test-support")]
    probe_reset_notifications: Mutex<BTreeMap<BrowserId, u64>>,
    dialog_requested: AtomicU64,
    dialog_answered: AtomicU64,
    dialog_invalidated: AtomicU64,
    dialog_timeouts: AtomicU64,
    seq: AtomicU64,
    closed: AtomicU64,
    frame_count: AtomicU64,
    observed: AtomicU8,
    #[cfg(any(test, feature = "test-support"))]
    request_seq: AtomicU64,
    cancelled_requests: AtomicU64,
    /// Host opt-in: append a checked item and a one-level submenu so those
    /// forms are reachable from a real menu. CEF's windowless edit model has
    /// neither, so they can only exist as host-managed items.
    menu_structure: AtomicBool,
    /// Host opt-in: populate standard page navigation items (`Back`, `Forward`,
    /// `Reload`, `Copy` on selection, `Select All`) on non-editable/blank menus.
    menu_navigation: AtomicBool,
    host_menu_items: AtomicU64,
    /// How often CEF asked this host for a context-menu handler, and how often a
    /// bound menu bridge answered. Distinguishes "CEF never asked" from "asked
    /// but nothing was bound" without guessing from the outside.
    menu_handler_requests: AtomicU64,
    menu_handler_bound: AtomicU64,
    evals: Mutex<EvalLedger>,
    view_events: Mutex<BTreeMap<BrowserId, ViewEventBuffer>>,
    js_messages_dropped: AtomicU64,
    audit: Arc<NativeAudit>,
    diagnostics: Mutex<Option<Arc<dyn cef_rs_core::ports::DiagnosticsSink>>>,
    windowless_rendering_enabled: AtomicBool,
    target_adapter_luid: Mutex<Option<(i32, u32)>>,
}

/// RAII writable CEF UTF-16 output string (`CefString::default()` passes
/// `Borrowed(None)` -> `NULL`, which libcef's C-to-C++ wrapper rejects).
pub(crate) struct WritableCefString(cef::sys::_cef_string_utf16_t);

impl WritableCefString {
    pub(crate) fn new() -> Self {
        Self(unsafe { std::mem::zeroed() })
    }

    pub(crate) fn as_mut_cef(&mut self) -> CefString {
        CefString::from(&mut self.0 as *mut cef::sys::_cef_string_utf16_t)
    }

    pub(crate) fn as_mut_raw(&mut self) -> *mut cef::sys::_cef_string_utf16_t {
        &mut self.0
    }

    pub(crate) fn to_string_lossy(&self) -> String {
        CefString::from(&self.0 as *const cef::sys::_cef_string_utf16_t).to_string()
    }
}

impl Drop for WritableCefString {
    fn drop(&mut self) {
        unsafe {
            cef::sys::cef_string_utf16_clear(&mut self.0);
        }
    }
}

fn cef_feature_state(value: CefFeatureState) -> cef::State {
    match value {
        CefFeatureState::Default => cef::State::DEFAULT,
        CefFeatureState::Enabled => cef::State::ENABLED,
        CefFeatureState::Disabled => cef::State::DISABLED,
    }
}

fn build_browser_settings(
    options: &BrowserOptions,
    default_background_color: u32,
) -> BrowserSettings {
    BrowserSettings {
        windowless_frame_rate: i32::from(options.effective_frame_rate()),
        background_color: options.background_color.unwrap_or(default_background_color),
        default_encoding: options
            .default_encoding
            .as_deref()
            .map(CefString::from)
            .unwrap_or_default(),
        javascript: cef_feature_state(options.feature_states.javascript),
        local_storage: cef_feature_state(options.feature_states.local_storage),
        image_loading: cef_feature_state(options.feature_states.image_loading),
        tab_to_links: cef_feature_state(options.feature_states.tab_to_links),
        javascript_access_clipboard: cef_feature_state(
            options.feature_states.javascript_access_clipboard,
        ),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests;
