//! CEF process/deployment adapter, independent of any UI toolkit.
//! Runtime/Browser lifecycle is added by the dedicated native integration tasks.
pub mod accessibility;
pub mod app;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub mod attachment;
mod before_unload;
mod build_stamp;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod capture;
pub mod client;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod client_handlers;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod cursor_win;
pub mod deployment;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod devtools;
#[cfg(feature = "test-support")]
pub(crate) use testing::probes::dialog as dialog_probe;
pub mod executor;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod find;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub mod frame_text;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod jsb_bridge_js;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use find::FindDiagnostics;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub mod headless_cdp;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod host_find_source;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod host_requests;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use headless_cdp::CdpDiagnostics;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub mod navigation_history;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use navigation_history::{NavigationHistoryStatus, NavigationHistoryTicket};
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub mod pdf_export;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use pdf_export::{PdfExportStatus, PdfExportTicket};
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod input;
#[cfg(feature = "test-support")]
pub use testing::fixtures::input as input_fixture;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod menu_bridge;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod menu_context;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod menu_model;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod menu_native;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod source_view;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod spelling;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use menu_bridge::{ContextMenuConfig, ContextMenuRegistration, ContextMenuStatus};
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use source_view::SourceViewDiagnostics;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use spelling::{SpellingConfig, SpellingFailure, SpellingStatus};
#[cfg(all(
    target_os = "windows",
    target_arch = "x86_64",
    feature = "test-support"
))]
pub use testing::probes::spelling as spelling_probe;
#[cfg(feature = "test-support")]
pub use testing::reports::find as find_probe_report;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod helper_app;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod js_bridge_native;
#[cfg(all(
    target_os = "windows",
    target_arch = "x86_64",
    feature = "test-support"
))]
pub use testing::fixtures::menu_bridge as menu_bridge_fixture;
#[cfg(all(
    target_os = "windows",
    target_arch = "x86_64",
    feature = "test-support"
))]
pub(crate) use testing::probes::menu as menu_probe;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub(crate) mod native_hwnd;
#[cfg(feature = "test-support")]
pub use testing::fixtures::navigation as navigation_fixture;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub mod outbound_drag;
pub mod policy;
mod policy_handlers;
mod policy_native;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub(crate) mod popup_window;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod print_operations;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod print_provider;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub mod profile_cookies;
#[cfg(feature = "test-support")]
pub use testing::fixtures::profile as profile_fixture;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod profile_flush;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use profile_cookies::{
    CookieMutationStatus, CookieMutationTicket, CookieVisitStatus, CookieVisitTicket,
    ProfileActionStatus, ProfileActionTicket,
};
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub mod profile_paths;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub mod profiles;
pub mod registry;
#[cfg(feature = "test-support")]
pub(crate) use testing::probes::renderer as renderer_probe;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod resize;
mod resource_policy;
pub mod runtime;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod scheme_handlers;
#[cfg(feature = "test-support")]
pub use testing::reports::source as source_probe_report;
pub mod subprocess;
#[cfg(feature = "test-support")]
pub use testing::support as test_support;
#[cfg(feature = "test-support")]
mod testing;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub mod url_request;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub mod win32_menu;

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use attachment::RuntimeBrowserBridge;
pub use cef_rs_core::{
    accessibility as accessibility_contracts, contracts, custom_schemes, js_bridge,
    outbound_drag as outbound_drag_contracts, ports, url_request as url_request_contracts,
};
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use frame_text::{
    DEFAULT_FRAME_TEXT_MAX_BYTES, FrameTextError, FrameTextKind, MAX_FRAME_TEXT_BYTES,
};
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use policy_native::{
    JsRepositoryMethodStyle, JsRepositoryObjectDescriptor, JsRepositoryPropertyDescriptor,
    JsRepositorySettings,
};
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use profiles::ProfileSchemeTicket;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub use url_request::{
    UrlRequestAuthChallenge, UrlRequestAuthResolver, UrlRequestState, UrlRequestTicket,
};
