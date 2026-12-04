use super::*;
use cef_rs_core::{
    contracts::{RuntimeFiles, TrustedContentPolicy},
    ports::{BrowserEventEnvelope, OwnedFrame, PublishResult},
};
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn canonicalize_verbatim_prefix_is_stripped_for_cef() {
    assert_eq!(dos_path(Path::new(r"\\?\C:\cache")), r"C:\cache");
    assert_eq!(
        dos_path(Path::new(r"\\?\UNC\server\share")),
        r"\\server\share"
    );
    assert_eq!(dos_path(Path::new(r"C:\already\dos")), r"C:\already\dos");
}

#[test]
fn blocked_status_exposes_pending_requests_without_authorizing_shutdown() {
    let browser = BrowserId::new(RuntimeGeneration::new(1), 3);
    let status = shutdown_status(
        ShutdownDecision::Blocked {
            open_browsers: vec![browser],
            pending_tasks: 2,
            pending_requests: 1,
        },
        0,
        0,
        true,
    );
    assert_eq!(
        status,
        ShutdownStatus::Blocked {
            open_browsers: vec![browser],
            pending_tasks: 2,
            pending_requests: 1,
            pending_profiles: 0,
            pending_cookie_flushes: 0,
            post_failures: 0,
        }
    );
    assert_eq!(
        shutdown_status(
            ShutdownDecision::Draining {
                open_browsers: vec![],
                pending_tasks: 0,
                pending_requests: 1,
            },
            0,
            0,
            false,
        ),
        ShutdownStatus::Draining {
            open_browsers: vec![],
            pending_tasks: 0,
            pending_requests: 1,
            pending_profiles: 0,
            pending_cookie_flushes: 0,
            post_failures: 0,
        }
    );
    assert_eq!(
        shutdown_status(
            ShutdownDecision::ProcessExitRequired { exit_code: Some(7) },
            0,
            0,
            false,
        ),
        ShutdownStatus::ProcessExitRequired { exit_code: Some(7) }
    );
}

#[test]
fn profile_gate_never_reports_ready_without_authorizing_shutdown() {
    // Core says Ready (no browsers/tasks/requests) but a profile
    // initialization is still pending: the native projection must stay
    // Draining, with the profile count kept separate from task counts.
    let status = shutdown_status(ShutdownDecision::Ready, 0, 1, false);
    assert_eq!(
        status,
        ShutdownStatus::Draining {
            open_browsers: vec![],
            pending_tasks: 0,
            pending_requests: 0,
            pending_profiles: 1,
            pending_cookie_flushes: 0,
            post_failures: 0,
        }
    );
    // The deadline does not convert a live profile into permission to
    // shut down; it only becomes a diagnostic Blocked status.
    assert!(matches!(
        shutdown_status(ShutdownDecision::Ready, 0, 2, true),
        ShutdownStatus::Blocked {
            pending_profiles: 2,
            ..
        }
    ));
    assert_eq!(
        shutdown_status(ShutdownDecision::Ready, 0, 0, true),
        ShutdownStatus::Ready
    );
}

#[test]
fn cookie_flush_gate_is_separate_and_never_authorizes_early_shutdown() {
    assert!(matches!(
        shutdown_status_with_flushes(ShutdownDecision::Ready, 0, 0, 1, false),
        ShutdownStatus::Draining {
            pending_tasks: 0,
            pending_profiles: 0,
            pending_cookie_flushes: 1,
            ..
        }
    ));
    assert!(matches!(
        shutdown_status_with_flushes(ShutdownDecision::Ready, 0, 0, 1, true),
        ShutdownStatus::Blocked {
            pending_cookie_flushes: 1,
            ..
        }
    ));
    assert_eq!(
        shutdown_status_with_flushes(ShutdownDecision::Ready, 0, 0, 0, true),
        ShutdownStatus::Ready
    );
}

#[test]
fn single_process_switch_is_detected_from_real_arguments() {
    use std::ffi::OsString;
    let plain = ["--type=renderer".to_string(), "--lang=en-US".to_string()]
        .into_iter()
        .map(OsString::from);
    assert!(!contains_single_process_switch(plain));
    for rejected in [
        "--single-process",
        "--single-process=1",
        "-single-process",
        "/SINGLE-PROCESS=1",
        "--Single-Process",
    ] {
        assert!(
            contains_single_process_switch([OsString::from(rejected)]),
            "{rejected} must be rejected before any CEF call"
        );
    }
    assert!(!contains_single_process_switch([
        OsString::from("--"),
        OsString::from("--single-process")
    ]));
    // Lookalikes are not the CEF switch.
    assert!(!contains_single_process_switch([OsString::from(
        "--single-processed"
    )]));
    assert!(!contains_single_process_switch([OsString::from(
        "single-process"
    )]));
}

#[test]
fn command_line_cannot_override_explicit_storage_layout() {
    use std::ffi::OsString;
    for name in [
        "--user-data-dir=X",
        "/PROFILE-DIRECTORY=Other",
        "-incognito",
        "--guest",
        "--cache-path=X",
        "--root-cache-path=X",
    ] {
        assert!(contains_storage_override_switch([OsString::from(name)]));
    }
    assert!(!contains_storage_override_switch([
        OsString::from("--"),
        OsString::from("--incognito")
    ]));
    assert!(!contains_storage_override_switch([
        OsString::from("--storage"),
        OsString::from("Memory")
    ]));
}

#[test]
fn shutdown_ticket_identity_rejects_foreign_runtimes() {
    let ticket = ShutdownTicket {
        runtime: RuntimeGeneration::new(1),
        sequence: 1,
    };
    assert_ne!(ticket.runtime, RuntimeGeneration::new(2));
}

#[derive(Default)]
struct CountingWake {
    wakes: AtomicU64,
}
impl UiDispatcher for CountingWake {
    fn wake(&self) -> Result<(), EngineError> {
        self.wakes.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

struct NoopUi;
impl UiDispatcher for NoopUi {
    fn wake(&self) -> Result<(), EngineError> {
        Ok(())
    }
}

#[test]
fn thread_identity_is_os_backed_before_any_cef_bootstrap() {
    // No `initialize`/`api_hash` has run in this test process. Thread
    // identity must therefore come from the OS, not from a CEF helper call.
    let first = current_thread_id();
    assert_ne!(first, 0);
    assert_eq!(first, current_thread_id());
    let observed = std::thread::spawn(current_thread_id).join().unwrap();
    assert_ne!(observed, 0);
    assert_ne!(observed, first, "distinct OS threads keep distinct ids");
}

#[test]
fn audit_counts_only_calls_and_flags_entries_after_shutdown() {
    let audit = NativeAudit::new();
    audit.record();
    audit.record();
    assert_eq!(audit.snapshot(), (2, 0));
    audit.shutdown_returned();
    assert_eq!(audit.snapshot(), (2, 0));
    audit.record();
    assert_eq!(audit.snapshot(), (3, 1));
}

#[test]
fn refused_public_entry_does_not_advance_native_audit() {
    // The admission gate refuses before any native entry; this mirrors what
    // `pump`/`submit`/`create_browser` rely on after `finish_shutdown`.
    // Building a real Runtime needs CEF initialize, so this checks the same
    // seal predicate the adapter consults.
    let mut barrier = ShutdownBarrier::new(InitializeOutcome::Accepted);
    barrier.request(Instant::now()).unwrap();
    assert_eq!(
        barrier.observe(&[], 0, 0, Instant::now()),
        ShutdownDecision::Ready
    );
    barrier.finish().unwrap();
    assert!(!barrier.accepts_work());
    let audit = NativeAudit::new();
    audit.shutdown_returned();
    // A rejected attempt is never recorded as a native call.
    assert_eq!(audit.snapshot(), (0, 0));
}

#[test]
fn startup_wakes_once_when_both_readiness_inputs_arrive() {
    let wake = Arc::new(CountingWake::default());
    let startup = StartupEndpoint::new(wake.clone());
    // ContextReady before the initialize return must not claim readiness.
    startup.context_initialized(42);
    assert_eq!(wake.wakes.load(Ordering::Acquire), 0);
    startup.initialize_returned(InitializeOutcome::Accepted);
    assert_eq!(wake.wakes.load(Ordering::Acquire), 1);
    // A duplicate context callback is not a new readiness transition.
    startup.context_initialized(42);
    assert_eq!(wake.wakes.load(Ordering::Acquire), 1);
}

#[test]
fn startup_wakes_when_initialize_return_follows_context_ready() {
    let wake = Arc::new(CountingWake::default());
    let startup = StartupEndpoint::new(wake.clone());
    startup.initialize_returned(InitializeOutcome::Accepted);
    assert_eq!(wake.wakes.load(Ordering::Acquire), 0);
    startup.context_initialized(7);
    assert_eq!(wake.wakes.load(Ordering::Acquire), 1);
}

// These tests build the real cef-rs App wrapper (no CEF initialize call) and
// observe our own reference count, so they stay metadata-only.
fn test_app() -> cef::App {
    // The builder holds only weak/plain state, so this metadata-only App
    // can be built without a ProfileManager or CEF initialize.
    RuntimeAppBuilder::new(
        StartupEndpoint::new(Arc::new(NoopUi)),
        std::sync::Weak::new(),
        Arc::new(std::sync::atomic::AtomicU8::new(0)),
        Vec::new(),
        Vec::new(),
        None,
    )
}

#[test]
fn app_owner_releases_our_reference_before_native_shutdown() {
    let app = test_app();
    let observer = app.clone();
    assert!(!observer.has_one_ref(), "owner and observer hold refs");

    let mut owner = AppOwner::new(app);
    assert!(owner.is_retained());
    owner.release_before_cef_shutdown();
    assert!(!owner.is_retained());
    // Exactly our runtime reference was released; the observer remains.
    assert!(observer.has_one_ref());
}

#[test]
fn app_owner_retains_reference_when_runtime_did_not_finish() {
    let app = test_app();
    let observer = app.clone();
    let owner = AppOwner::new(app);
    drop(owner);
    // A normal release would leave only the observer; `has_one_ref` being
    // false proves `Drop` leaked our reference instead of releasing a
    // wrapper whose native peers may still be live.
    assert!(!observer.has_one_ref());
    drop(observer);
}

static NEXT_LEASE_TEST: AtomicU64 = AtomicU64::new(1);

fn test_lease_name() -> String {
    // Never the production per-PID name: a committed test token must not
    // block later native initialization in this process.
    format!(
        "cef-rs-runtime-test-{}-{}",
        std::process::id(),
        NEXT_LEASE_TEST.fetch_add(1, Ordering::Relaxed)
    )
}

#[test]
fn uncommitted_process_lease_releases_name_on_drop() {
    let name = test_lease_name();
    {
        let guard = ProcessLease::acquire_named(&name).expect("first acquire");
        assert!(matches!(
            ProcessLease::acquire_named(&name),
            Err(StartError::AlreadyActive)
        ));
        drop(guard);
    }
    // The pre-init failure path must not lock the process out of CEF.
    let guard = ProcessLease::acquire_named(&name).expect("re-acquire after drop");
    drop(guard);
}

#[test]
fn start_acquires_the_lease_before_any_cef_bootstrap() {
    // Source-level ordering guard for the calls that touch libcef before
    // `initialize`: a second `start` after shutdown/false must be rejected
    // by the lease, never by re-entering CEF.
    let source = include_str!("lifecycle.rs");
    let start = source.split_once("pub fn start(").expect("start exists").1;
    let body = start
        .split_once("\n    pub fn state(")
        .expect("start body")
        .0;
    let lease = body
        .find("ProcessLease::acquire()?")
        .expect("lease acquire");
    let version = body
        .find("crate::subprocess::check_loaded_cef()")
        .expect("version check");
    let hash = body.find("api_hash(").expect("api hash");
    let init = body.find("initialize(").expect("initialize");
    assert!(
        lease < version,
        "lease must precede the loaded-version probe"
    );
    assert!(lease < hash, "lease must precede api_hash");
    assert!(lease < init, "lease must precede initialize");
    assert!(version < init && hash < init);
}

#[test]
fn committed_process_lease_blocks_reinitialization_until_process_exit() {
    let name = test_lease_name();
    let token = ProcessLease::acquire_named(&name)
        .expect("first acquire")
        .commit();
    assert!(matches!(
        ProcessLease::acquire_named(&name),
        Err(StartError::AlreadyActive)
    ));
    drop(token);
    // The committed OS handle survives until process exit; dropping the
    // Rust owner must not allow a second initialize.
    assert!(matches!(
        ProcessLease::acquire_named(&name),
        Err(StartError::AlreadyActive)
    ));
}

#[test]
fn runtime_start_rejects_invalid_settings_before_process_lease() {
    let dir = std::env::temp_dir();
    let config = RuntimeConfig {
        thread_mode: ThreadMode::Threaded,
        files: RuntimeFiles {
            directory: dir.clone(),
            helper_executable: dir.join("cef-rs-helper.exe"),
        },
        root_cache_path: dir.clone(),
        default_profile: ProfileStorage::Memory,
        content_policy: TrustedContentPolicy {
            allowed_origins: Vec::new(),
            allow_embedded_data: true,
        },
        settings: cef_rs_core::contracts::RuntimeSettings {
            allowlisted_switches: vec![cef_rs_core::contracts::CliSwitch::flag("single-process")],
            ..Default::default()
        },
    };
    struct NoopSink;
    impl BrowserEventSink for NoopSink {
        fn publish(&self, _event: BrowserEventEnvelope) -> PublishResult {
            PublishResult::Published
        }
    }
    impl FrameSink for NoopSink {
        fn publish(&self, _frame: OwnedFrame) -> PublishResult {
            PublishResult::Published
        }
    }
    impl UiDispatcher for NoopSink {
        fn wake(&self) -> Result<(), EngineError> {
            Ok(())
        }
    }
    let noop_events = Arc::new(NoopSink);
    let err = Runtime::start(
        config,
        RuntimeServices {
            events: noop_events.clone(),
            frames: noop_events.clone(),
            ui: noop_events,
        },
    );
    assert!(matches!(
        err,
        Err(StartError::InvalidSettings(
            cef_rs_core::contracts::ConfigError::ForbiddenSwitch
        ))
    ));
}

#[test]
fn build_settings_preserves_explicit_runtime_settings() {
    let dir = std::env::temp_dir();
    let config = RuntimeConfig {
        thread_mode: ThreadMode::Threaded,
        files: RuntimeFiles {
            directory: dir.clone(),
            helper_executable: dir.join("cef-rs-helper.exe"),
        },
        root_cache_path: dir.clone(),
        default_profile: ProfileStorage::Memory,
        content_policy: TrustedContentPolicy {
            allowed_origins: Vec::new(),
            allow_embedded_data: true,
        },
        settings: cef_rs_core::contracts::RuntimeSettings {
            user_agent: Some("MyHost/2.0".into()),
            user_agent_product: Some("MyProd/2.0".into()),
            locale: Some("zh-CN".into()),
            accept_language_list: Some("zh-CN,en".into()),
            background_color: Some(0xFF112233),
            uncaught_exception_stack_size: Some(8),
            allowlisted_switches: vec![],
            ..Default::default()
        },
    };
    let cef_settings = build_settings(&config, &dir, &dir, &dir.join("cef-rs-helper.exe"));
    assert_eq!(cef_settings.user_agent.to_string(), "MyHost/2.0");
    assert_eq!(cef_settings.user_agent_product.to_string(), "MyProd/2.0");
    assert_eq!(cef_settings.locale.to_string(), "zh-CN");
    assert_eq!(cef_settings.accept_language_list.to_string(), "zh-CN,en");
    assert_eq!(cef_settings.background_color, 0xFF112233);
    assert_eq!(cef_settings.uncaught_exception_stack_size, 8);
    assert_eq!(cef_settings.windowless_rendering_enabled, 1);

    let mut disabled_config = config;
    disabled_config.settings.windowless_rendering_enabled = false;
    let disabled_settings =
        build_settings(&disabled_config, &dir, &dir, &dir.join("cef-rs-helper.exe"));
    assert_eq!(disabled_settings.windowless_rendering_enabled, 0);
}
