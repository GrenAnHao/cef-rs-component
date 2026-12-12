//! Framework-agnostic CEF browser component facade (`cef-rs-component`).
//!
//! This crate re-exports the existing generic public APIs from [`core`]
//! (`cef-rs-core`), [`runtime`] (`cef-rs-runtime`), and [`ui`] (`cef-rs-ui`).
//! It has **zero dependency on any specific UI toolkit**.

/// Platform-independent contracts, policies, and state machines (`cef-rs-core`).
pub use cef_rs_core as core;
/// CEF process, deployment, and native runtime integration (`cef-rs-runtime`).
pub use cef_rs_runtime as runtime;
/// Framework-agnostic UI surface, input, IME, drag, and wake pipeline (`cef-rs-ui`).
pub use cef_rs_ui as ui;

// Framework-agnostic UI pipeline modules and types from `cef-rs-ui`.
pub use cef_rs_ui::{
    BindingError, ClickError, ClickGesture, FileDragSession, InputAdmission, InputCallback,
    InputCallbackDiagnostics, InputCallbackGate, InputDiagnostics, InputLane, MirrorEffect,
    NativeSlotController, NativeSlotDiagnostics, NativeSlotError, OutboundDragState, PaintStamp,
    SurfaceBounds, SurfacePipeline, SurfacePipelineError, SurfacePollReport, SurfaceTarget,
    UiWakeReceiver, UiWakeSender, WindowToken, binding, dispatcher, file_drag, find_inbox,
    ime_geometry, input, native_slot, outbound_drag, source_inbox, surface,
};

// Non-colliding platform-independent contract modules from `cef-rs-core`.
pub use cef_rs_core::{
    contracts, cursor, custom_schemes, file_drop, find, frame_budget, frame_layout, frame_store,
    host_capabilities, ime, inbound_drag, js_bridge, keymap, mailbox, menu, menu_context,
    menu_lease, menu_model, menu_requests, ports, print, resize_recovery, session, source_view,
};

// Cross-platform runtime modules from `cef-rs-runtime`.
pub use cef_rs_runtime::{deployment, policy, subprocess};

// Windows x64 runtime modules and types from `cef-rs-runtime`.
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use cef_rs_runtime::attachment::{AttachmentError, BrowserAttachment};
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use cef_rs_runtime::runtime::{
    Runtime, RuntimeServices, ShutdownStatus, ShutdownTicket, StartError,
};
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use cef_rs_runtime::{
    CdpDiagnostics, ContextMenuConfig, ContextMenuRegistration, ContextMenuStatus,
    CookieMutationStatus, CookieMutationTicket, CookieVisitStatus, CookieVisitTicket,
    DEFAULT_FRAME_TEXT_MAX_BYTES, FindDiagnostics, FrameTextError, FrameTextKind,
    JsRepositoryMethodStyle, JsRepositoryObjectDescriptor, JsRepositoryPropertyDescriptor,
    JsRepositorySettings, MAX_FRAME_TEXT_BYTES, NavigationHistoryStatus, NavigationHistoryTicket,
    PdfExportStatus, PdfExportTicket, ProfileActionStatus, ProfileActionTicket,
    ProfileSchemeTicket, RuntimeBrowserBridge, SourceViewDiagnostics, SpellingConfig,
    SpellingFailure, SpellingStatus, UrlRequestAuthChallenge, UrlRequestAuthResolver,
    UrlRequestState, UrlRequestTicket, app, attachment, client, executor, frame_text, headless_cdp,
    navigation_history, pdf_export, profile_cookies, profile_paths, registry, win32_menu,
};

/// Non-default test-only surface forwarded from `cef-rs-ui` for explicit validation builds.
#[cfg(all(target_os = "windows", target_arch = "x86_64", feature = "validation"))]
pub use cef_rs_ui::test_support;
