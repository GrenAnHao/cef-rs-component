//! Per-browser CEF client. Callbacks copy pixels into owned storage and publish
//! owned events; they never borrow any host UI state and never hold a lock across a call into
//! the host.
#![cfg(all(target_os = "windows", target_arch = "x86_64"))]
#![allow(clippy::too_many_arguments)]

use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering},
};

use cef::*;
use cef_rs_core::{
    contracts::{
        BrowserCursor, BrowserId, BrowserKeyEvent, BrowserKeyEventKind, BrowserOptions,
        CefFeatureState, ConsoleSeverity, DEFAULT_CONSOLE_MESSAGE_BYTES, FocusRequestSource,
        Viewport, progress_to_per_mille, truncate_utf8_bytes,
    },
    custom_schemes::ResourceInterceptor,
    frame_budget::FrameError,
    frame_store::frame_len,
    host_capabilities::{
        DragEnterFilter, FocusDecision, HostCapabilities, KeyEventDecision, KeyEventFilter,
        NavigationDecision, NavigationFilter, NavigationRequest, PopupDecision, PopupFilter,
        PopupPolicy, PopupRequest, PreKeyDecision, PreKeyFilter, ProtocolExecutionFilter,
        SetFocusFilter,
    },
    ime::{ImeRect, ImeReportedBounds},
    input::Utf16Range,
    mailbox::{FrameMailbox, SurfaceBounds},
    outbound_drag::OutboundDragPolicy,
    ports::{
        BrowserEvent, EXT_EVENT_AUTO_RESIZE, EXT_EVENT_CONSOLE, EXT_EVENT_DOCUMENT_AVAILABLE,
        EXT_EVENT_MEDIA_ACCESS, EXT_EVENT_TOOLTIP, FrameSink, PolicyAction, SurfaceKind,
        UiDispatcher,
    },
};

use crate::{
    capture::{CaptureEndpoint, CaptureFrameSink},
    policy::ApprovedDataPages,
    policy_native::NativePolicy,
    registry::{UiRegistry, WritableCefString, wake_frames},
};

mod input_and_load;
mod life_and_display;
mod render_handler;
mod request_and_menu;
mod routing;
mod state;
mod viewport;

use input_and_load::*;
pub(crate) use life_and_display::read_cef_string_list;
use life_and_display::*;
use render_handler::*;
#[cfg(any(test, not(feature = "test-support")))]
pub(crate) use request_and_menu::NativeContextMenuHandler;
pub(crate) use request_and_menu::context_resource_handler;
use request_and_menu::*;
pub(crate) use routing::PopupAndNavRoutingState;
use viewport::*;
pub(crate) use viewport::{ViewportState, new_frame_mailbox, pixel_extent};

pub(crate) struct BrowserClientState {
    pub(crate) browser: BrowserId,
    pub(crate) viewport: Arc<ViewportState>,
    pub(crate) store: Arc<FrameMailbox>,
    pub(crate) capture: Arc<CaptureEndpoint>,
    pub(crate) recovery: Arc<crate::resize::ResizeState>,
    #[cfg(feature = "test-support")]
    pub(in crate::client) frame_probe: Mutex<crate::test_support::FrameProbeState>,
    pub(in crate::client) frame_sink: CaptureFrameSink,
    pub(crate) ui: Arc<dyn UiDispatcher>,
    pub(crate) registry: Weak<UiRegistry>,
    pub(crate) policy: Arc<NativePolicy>,
    pub(crate) accessibility: Arc<crate::accessibility::RuntimeAccessibilityState>,
    pub(crate) active: AtomicBool,
    pub(crate) find_unmanaged: AtomicBool,
    /// Test-only: the unit tests run without a CEF UI sequence, so the real
    /// thread qualification is bypassed only when a fixture opts in.
    #[cfg(test)]
    pub(in crate::client) ime_adapter_test: AtomicBool,
    pub(in crate::client) approved_data: Mutex<ApprovedDataPages>,
    pub(crate) options: Arc<BrowserOptions>,
    pub(in crate::client) cursor: Mutex<BrowserCursor>,
    pub(crate) cursor_slot: cef_rs_core::cursor::CursorSlot,
    pub(crate) native_context_menu: cef_rs_core::menu::NativeContextMenuSlot,
    pub(in crate::client) last_tooltip: Mutex<String>,
    pub(in crate::client) last_status: Mutex<String>,
    pub(in crate::client) first_frame_logged: AtomicBool,
    pub(in crate::client) frame_stats_count: std::sync::atomic::AtomicU64,
    pub(in crate::client) frame_stats_copy_us_sum: std::sync::atomic::AtomicU64,
    pub(crate) routing: Arc<PopupAndNavRoutingState>,
    pub(in crate::client) pending_post: Mutex<Option<PendingPostLoad>>,
    pub(in crate::client) next_post_bootstrap_seq: AtomicU64,
    #[cfg(feature = "test-support")]
    pub(in crate::client) probe_console_kinds: AtomicU64,
    #[cfg(feature = "test-support")]
    pub(crate) menu_probe: Arc<crate::menu_probe::MenuProbe>,
}

/// Pending cross-origin `LoadUrlWithPostData` request held while CEF
/// commits an in-memory bootstrap document on `target_origin` so the ensuing
/// `CefFrame::LoadRequest` satisfies Chromium's initiator-origin check
/// (`.cef/156.0.31_windows_x86_64/include/cef_frame.h:141-146`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingPostLoad {
    pub(crate) bootstrap_url: String,
    pub(crate) target_origin: String,
    pub(crate) url: String,
    pub(crate) post_data: Vec<u8>,
    pub(crate) content_type: Option<String>,
    pub(crate) bootstrap_served: bool,
}

pub(in crate::client) fn frame_stats_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("CEF_RS_FRAME_STATS")
            .ok()
            .is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"))
    })
}

wrap_client! {
    pub(crate) struct BrowserClientBuilder {
        render: Option<RenderHandler>,
        life_span: LifeSpanHandler,
        display: DisplayHandler,
        focus: FocusHandler,
        keyboard: KeyboardHandler,
        load: LoadHandler,
        request: RequestHandler,
        drag: DragHandler,
        frame: FrameHandler,
        audio: AudioHandler,
        js: JsdialogHandler,
        file: DialogHandler,
        download: DownloadHandler,
        permission: PermissionHandler,
        menu: Option<ContextMenuHandler>,
        menu_state: Arc<BrowserClientState>,
    }

    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            self.render.clone()
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life_span.clone())
        }

        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.display.clone())
        }

        fn focus_handler(&self) -> Option<FocusHandler> {
            Some(self.focus.clone())
        }

        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            Some(self.keyboard.clone())
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.load.clone())
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.request.clone())
        }

        fn drag_handler(&self) -> Option<DragHandler> {
            Some(self.drag.clone())
        }

        fn frame_handler(&self) -> Option<FrameHandler> {
            Some(self.frame.clone())
        }

        fn audio_handler(&self) -> Option<AudioHandler> {
            self.menu_state
                .effective_host_capabilities()
                .audio
                .is_some()
                .then(|| self.audio.clone())
        }

        fn jsdialog_handler(&self) -> Option<JsdialogHandler> { Some(self.js.clone()) }
        fn dialog_handler(&self) -> Option<DialogHandler> { Some(self.file.clone()) }
        fn download_handler(&self) -> Option<DownloadHandler> { Some(self.download.clone()) }
        fn permission_handler(&self) -> Option<PermissionHandler> { Some(self.permission.clone()) }
        fn find_handler(&self)->Option<FindHandler>{Some(crate::find::RuntimeFindHandler::new(self.menu_state.clone()))}
        fn print_handler(&self) -> Option<PrintHandler> {
            #[cfg(feature = "test-support")]
            eprintln!("print-handler requested");
            Some(HostPrintHandler::new(self.menu_state.clone()))
        }
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            if let Some(registry)=self.menu_state.registry.upgrade(){
                let binding=registry.menu_bridge.get(self.menu_state.browser);
                registry.note_menu_handler_request(binding.is_some());
                if let Some(binding)=binding{
                    return Some(crate::menu_bridge::ProductionMenuHandler::new(self.menu_state.clone(),binding));
                }
            }
            self.menu.clone()
        }

        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            if source_process != ProcessId::RENDERER {
                return 0;
            }
            let Some(message) = message else {
                return 0;
            };
            if let Some(registry) = self.menu_state.registry.upgrade() {
                registry.handle_process_message(
                    self.menu_state.browser,
                    &self.menu_state,
                    frame,
                    message,
                )
            } else {
                0
            }
        }
    }
}

impl BrowserClientBuilder {
    /// Builds a fresh handler set per browser, as CEF requires.
    #[allow(dead_code)]
    pub(crate) fn build(state: Arc<BrowserClientState>) -> Client {
        Self::build_for_surface(state, false)
    }

    /// Builds a fresh handler set, omitting `RenderHandler` for Alloy native child HWND hosts.
    pub(crate) fn build_for_surface(
        state: Arc<BrowserClientState>,
        is_native_child: bool,
    ) -> Client {
        let render = (!is_native_child).then(|| RuntimeRenderHandler::new(state.clone()));
        let life_span = RuntimeLifeSpanHandler::new(state.clone());
        let display = RuntimeDisplayHandler::new(state.clone());
        let focus = RuntimeFocusHandler::new(state.clone());
        let keyboard = RuntimeKeyboardHandler::new(state.clone());
        let load = RuntimeLoadHandler::new(state.clone());
        let drag = crate::client_handlers::RuntimeDragHandler::new(state.clone());
        let frame = crate::client_handlers::RuntimeFrameHandler::new(state.clone());
        let audio = crate::client_handlers::new_audio_handler(state.clone());
        let capabilities = crate::policy_handlers::PolicyHandlers::new(state.clone());
        #[cfg(feature = "test-support")]
        let menu = Some(crate::menu_probe::MenuProbeHandler::new(state.clone()));
        #[cfg(not(feature = "test-support"))]
        let menu = Some(NativeContextMenuHandler::new(state.clone()));
        let request = RuntimeRequestHandler::new(state.clone());
        BrowserClientBuilder::new(
            render,
            life_span,
            display,
            focus,
            keyboard,
            load,
            request,
            drag,
            frame,
            audio,
            capabilities.js,
            capabilities.file,
            capabilities.download,
            capabilities.permission,
            menu,
            state,
        )
    }
}

#[cfg(test)]
mod tests;
