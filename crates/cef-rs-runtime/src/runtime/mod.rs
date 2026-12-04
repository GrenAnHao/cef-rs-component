//! Native Runtime owner. Initialization and final shutdown always run on the
//! host application thread that called `start`; only the CEF UI sequence touches
//! Browser objects.
#![cfg(all(target_os = "windows", target_arch = "x86_64"))]

use std::{
    ffi::c_void,
    marker::PhantomData,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::Ordering},
    time::Instant,
};

use cef::*;
#[cfg(feature = "test-support")]
use cef_rs_core::ports::RequestId;
use cef_rs_core::{
    contracts::{
        BrowserConfig, BrowserId, BrowserSurfaceMode, CreateError, InitializeOutcome,
        ProfileConfig, ProfileHandle, ProfileStorage, RenderPreference, RuntimeConfig,
        RuntimeGeneration, RuntimeState, ThreadMode,
    },
    ports::{
        BrowserEventSink, BrowserHandle, CloseMode, EngineError, FrameSink, FrameSource, TaskId,
        UiDispatcher,
    },
    runtime::{ShutdownBarrier, ShutdownDecision, StartupState},
};

// Public profile vocabulary re-exported so callers of `Runtime` need only one
// module path. The core definitions stay the single authority.
pub use cef_rs_core::profiles::{ProfileError, ProfileRegistration, ProfileState};

use crate::{
    app::{
        RuntimeAppBuilder, SINGLE_PROCESS_DISABLED, SINGLE_PROCESS_ENABLED,
        SINGLE_PROCESS_UNOBSERVED, SingleProcessObservation,
    },
    attachment::{AttachmentError, BrowserAttachment},
    deployment::{self, DeploymentError},
    executor::{Executor, ExecutorStats, NativeAudit, TaskPayload, current_thread_id},
    policy::{CompiledPolicy, PolicyConfigError},
    policy_native::NativePolicy,
    profile_flush::CookieFlushRegistry,
    profile_paths::{ProfilePaths, RootLease, StoragePathError, paths_equal, prepare_directory},
    profiles::ProfileManager,
    registry::{RuntimeBrowserControl, UiRegistry},
};

pub use crate::capture::CaptureDiagnostics;
pub use crate::executor::ExecutorStats as RuntimeExecutorStats;
pub use crate::policy_native::{
    JsRepositoryMethodStyle, JsRepositoryObjectDescriptor, JsRepositoryPropertyDescriptor,
    JsRepositorySettings,
};
pub use crate::profile_flush::{CookieFlushStatus, CookieFlushTicket};
pub use crate::profiles::{
    ProfileComparison, ProfileComparisonTicket, ProfileCreateError,
    ProfileCreateError as CreateProfileError,
};
pub use crate::resize::FrameRecoveryDiagnostics;
pub use cef_rs_core::frame_budget::BudgetStats as FrameBudgetStats;

/// Explicit ports supplied by the composition root. No service locator and no
/// hidden globals: the Runtime owns exactly these Arcs.
pub struct RuntimeServices {
    pub events: Arc<dyn BrowserEventSink>,
    /// Lock-external owned-frame observation. UI presentation reads the Runtime's
    /// authoritative per-Browser FrameSource; tap rejection cannot drop its slot.
    pub frames: Arc<dyn FrameSink>,
    pub ui: Arc<dyn UiDispatcher>,
}

#[derive(Debug)]
pub enum StartError {
    /// Another live Runtime already owns this process's CEF instance.
    AlreadyActive,
    Deployment(DeploymentError),
    InvalidRootCachePath(PathBuf),
    InvalidDefaultProfile(String),
    StoragePath(StoragePathError),
    /// Legacy partial-stage error retained for source compatibility. Validated
    /// Persistent storage now reports path/lease failures through StoragePath.
    PersistentProfileUnsupported,
    /// The real process arguments contain `--single-process` (or
    /// `--single-process=...`), which would collapse every profile onto one
    /// request context. Detected before any CEF call.
    SingleProcessUnsupported,
    ConflictingStorageSwitch,
    ConflictingPolicySwitch,
    InvalidContentPolicy(PolicyConfigError),
    InvalidSettings(cef_rs_core::contracts::ConfigError),
    HostExecutableUnavailable(String),
    CefDllMismatch(String),
    ApiHashUnavailable,
    LeaseFailed {
        code: u32,
    },
    /// CEF initialize returned false. The caller must end the process; no
    /// shutdown or other CEF call is allowed afterwards.
    ProcessExitRequired {
        exit_code: Option<i32>,
    },
    InitializeFailed {
        exit_code: Option<i32>,
    },
}

impl StartError {
    pub fn requires_process_exit(&self) -> bool {
        matches!(
            self,
            Self::ProcessExitRequired { .. } | Self::InitializeFailed { .. }
        )
    }
}

#[derive(Debug)]
pub enum BrowserCreateError {
    Core(CreateError),
    UnsupportedBackend(RenderPreference),
    UnsupportedProfile,
    /// The selected profile is foreign, unknown or not Ready. Never replaced by
    /// the default context.
    Profile(ProfileError),
    InvalidConfig(&'static str),
    PolicyDenied,
    PostFailed(EngineError),
    RuntimeDropped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShutdownTicket {
    runtime: RuntimeGeneration,
    sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShutdownStatus {
    NotRequested,
    Draining {
        open_browsers: Vec<BrowserId>,
        pending_tasks: u64,
        pending_requests: u64,
        /// Profile initializations plus handler callbacks still executing. Kept
        /// separate from `pending_tasks` so neither count is misreported.
        pending_profiles: u64,
        pending_cookie_flushes: u64,
        post_failures: u64,
    },
    /// The host deadline elapsed while work was still live. This is diagnostic:
    /// it never authorizes destroying unfinished instances.
    Blocked {
        open_browsers: Vec<BrowserId>,
        pending_tasks: u64,
        pending_requests: u64,
        pending_profiles: u64,
        pending_cookie_flushes: u64,
        post_failures: u64,
    },
    Ready,
    Stopped,
    ProcessExitRequired {
        exit_code: Option<i32>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShutdownError {
    NotRequested,
    Blocked {
        open_browsers: Vec<BrowserId>,
        pending_tasks: u64,
        pending_requests: u64,
        pending_profiles: u64,
        pending_cookie_flushes: u64,
        post_failures: u64,
    },
    WrongThread {
        expected: u64,
        actual: u64,
    },
    ProcessExitRequired {
        exit_code: Option<i32>,
    },
    AlreadyFinished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShutdownCompletion {
    pub shutdown_thread_id: u64,
    pub released_browsers: usize,
}

#[derive(Clone, Debug)]
pub struct RuntimeDiagnostics {
    pub mode: ThreadMode,
    pub state: RuntimeState,
    pub main_thread_id: u64,
    pub init_thread_id: u64,
    pub context_thread_id: Option<u64>,
    pub cef_ui_thread_id: Option<u64>,
    pub shutdown_thread_id: Option<u64>,
    pub manual_pump_count: u64,
    /// Only set after a real OnPaint; the requested preference is not evidence.
    pub observed_backend: Option<RenderPreference>,
    /// Our own App wrapper reference. False only after the normal
    /// `finish_shutdown` released it before the single CEF shutdown call.
    pub app_reference_retained: bool,
    /// Incremented immediately before the one real `cef::shutdown` call. Task
    /// or native-post counts are never presented as CEF shutdown evidence.
    pub cef_shutdown_calls: u64,
    /// Accepted tasks observed at the first drain transition, before close posts.
    pub pending_tasks_at_shutdown: u64,
    /// Real native entries recorded through the shared audit.
    pub native_calls: u64,
    /// Native entries observed after the single `cef::shutdown` returned. A
    /// correctly rejected public API contributes nothing here.
    pub native_calls_after_shutdown: u64,
    /// Native continuations still registered in the private request table.
    pub pending_requests: u64,
    pub cancelled_requests: u64,
    pub before_unload_requested: u64,
    pub before_unload_answered: u64,
    pub before_unload_invalidated: u64,
    pub before_unload_timeouts: u64,
    /// Profiles whose native initialization has not reached a terminal state.
    /// Included in the shutdown gate alongside tasks and requests.
    pub pending_profiles: u64,
    /// Real count of strong CEF references held by the profile table. Must be
    /// zero after a completed shutdown.
    pub profile_references_retained: u64,
    pub pending_cookie_flushes: u64,
    pub cookie_flushes_accepted: u64,
    pub cookie_flushes_completed: u64,
    pub root_lease_held: bool,
    pub policy_denied: [u64; 12],
    pub policy_unattributed_denials: u64,
    pub policy_factory_without_browser: u64,
    /// `Some(true)` only when the real CEF command line was observed and
    /// `--single-process` was present; `Some(false)` when observed absent;
    /// `None` when the command line was never observed (never fake "false").
    pub single_process_enabled: Option<bool>,
    /// Explicit inverse alias of `single_process_enabled` for hosts that read
    /// the property as "disabled". Both come from the same single observation.
    pub single_process_disabled: Option<bool>,
    pub tasks: ExecutorStats,
}

mod browsers;
mod capabilities;
mod lifecycle;
mod probes;
mod process_guard;

#[cfg(test)]
use lifecycle::*;
use process_guard::*;
pub(crate) use process_guard::{StartupEndpoint, dos_path};

pub struct Runtime {
    config: RuntimeConfig,
    services: RuntimeServices,
    startup: Arc<StartupEndpoint>,
    registry: Arc<UiRegistry>,
    executor: Arc<Executor>,
    profiles: Arc<ProfileManager>,
    policy: Arc<NativePolicy>,
    flushes: Arc<CookieFlushRegistry>,
    profile_cookies: Arc<crate::profile_cookies::ProfileCookieRegistry>,
    url_requests: Arc<crate::url_request::UrlRequestManager>,
    root_lease: RootLease,
    single_process: SingleProcessObservation,
    /// Committed once a real initialize attempt starts; never reopened in this
    /// process.
    lease: ProcessToken,
    /// Our App reference; released by `finish_shutdown` before CEF shutdown and
    /// leaked by `Drop` when the barrier never completed.
    app: AppOwner,
    main_thread_id: u64,
    init_thread_id: u64,
    manual_pump_count: u64,
    shutdown_thread_id: Option<u64>,
    shutdown_ticket: Option<ShutdownTicket>,
    /// First requested deadline, kept only so the native profile/callback gate
    /// can distinguish Draining from Blocked without changing core semantics.
    shutdown_deadline: Option<Instant>,
    /// Pure lifecycle policy over actual adapter observations. Production
    /// request/poll/finish all consume this instead of a parallel model.
    barrier: ShutdownBarrier,
    finished: bool,
    cef_shutdown_calls: u64,
    pending_tasks_at_shutdown: u64,
    audit: Arc<NativeAudit>,
    next_local: u64,
    /// The owner is deliberately !Send: initialize/shutdown/pump belong to the
    /// host application thread that called `start`.
    _owner_thread: PhantomData<*mut ()>,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // Never run CEF teardown from Drop. A failed barrier leaves native
        // owners alone (the probe intentionally leaks the Runtime) and the OS
        // reclaims them when the process exits. `AppOwner::drop` leaks our App
        // reference in that case; `lease` keeps its committed OS handle.
        let _ = &self.lease;
        let _ = &self.services;
        if self.finished {
            self.registry.release_all_refs(false);
            self.profiles.seal_and_release();
        } else {
            // Dropping the registry would release CEF objects while CEF is still
            // initialized. Leak those native references instead; the process is
            // required to exit without another shutdown call. The same applies
            // to every profile context/handler reference.
            self.registry.abandon_native_refs();
            self.profiles.abandon_all();
            self.root_lease.abandon();
        }
    }
}

#[cfg(test)]
mod tests;
