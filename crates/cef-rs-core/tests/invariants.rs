use cef_rs_core::{
    contracts::{
        BrowserId, BrowserOptions, BrowserSurfaceMode, CliSwitch, ConfigError, CreateError,
        MAX_NATIVE_BOUND, MAX_NATIVE_COORD, NativeChildHwndConfig, PixelRect, RuntimeConfig,
        RuntimeFiles, RuntimeGeneration, RuntimeSettings, ThreadMode,
    },
    custom_schemes::{CustomSchemeConfig, CustomSchemeOptions, InterceptAction, MemoryAsset},
    file_drop::FileDropPaths,
    frame_budget::DEFAULT_CPU_FRAME_BUDGET,
    host_capabilities::{
        HostCapabilityError, MAX_CONSUMED_HOST_REQUEST_TOKENS, PopupPolicy, RedactedSecret,
        SingleUseLedger,
    },
    js_bridge::{
        EvalError, EvalOutcome, MAX_JS_JSON_DEPTH, MAX_JS_PAYLOAD_BYTES, MAX_JS_SCRIPT_BYTES,
        MAX_PENDING_EVALS_PER_BROWSER,
    },
    outbound_drag::OutboundDragPolicy,
    ports::{EngineError, SHARED_TEXTURE_SLOT_COUNT},
    source_view::SourceText,
    url_request::{
        MAX_URL_REQUEST_TIMEOUT_MS, MIN_URL_REQUEST_TIMEOUT_MS, UrlRequestMethod, UrlRequestSpec,
        UrlRequestTarget,
    },
};
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::PathBuf;

const SENTINEL: &str = "SECRET_SENTINEL_987654";

#[test]
fn debug_formatting_redacts_sensitive_payloads() {
    let secret = RedactedSecret::new(SENTINEL);
    assert!(!format!("{secret:?}").contains(SENTINEL));

    let js_err = EvalError::JsException {
        message: SENTINEL.to_owned(),
        line: 7,
    };
    assert!(!format!("{js_err:?}").contains(SENTINEL));

    let eval_val = EvalOutcome::Value(format!("{{\"token\":\"{SENTINEL}\"}}"));
    assert!(!format!("{eval_val:?}").contains(SENTINEL));

    let src = SourceText::new(
        format!("<html>{SENTINEL}</html>"),
        NonZeroUsize::new(1024).unwrap(),
    )
    .unwrap();
    assert!(!format!("{src:?}").contains(SENTINEL));

    let drop_path = if cfg!(windows) {
        PathBuf::from(format!(r"C:\Users\alice\{SENTINEL}\secret.txt"))
    } else {
        PathBuf::from(format!("/tmp/{SENTINEL}/secret.txt"))
    };
    let paths = FileDropPaths::new(vec![drop_path]).unwrap();
    assert!(!format!("{paths:?}").contains(SENTINEL));

    let mut req = UrlRequestSpec::post(
        UrlRequestTarget::DefaultProfile,
        "https://example.invalid/api",
        SENTINEL.as_bytes().to_vec(),
        "text/plain",
    );
    req.headers
        .push(("Authorization".into(), format!("Bearer {SENTINEL}")));
    req.headers
        .push(("Cookie".into(), format!("sid={SENTINEL}")));
    let req_dbg = format!("{req:?}");
    assert!(
        !req_dbg.contains(SENTINEL),
        "leaked secret in UrlRequestSpec Debug: {req_dbg}"
    );
    assert_eq!(req.method, UrlRequestMethod::Post);
}

#[test]
fn browser_options_default_is_fail_closed_and_osr() {
    let opts = BrowserOptions::default();
    assert_eq!(opts.surface_mode, BrowserSurfaceMode::Offscreen);
    assert!(!opts.js_bridge.enabled);
    assert!(opts.js_bridge.allowed_origins.is_empty());
    assert_eq!(opts.outbound_drag_policy, OutboundDragPolicy::Deny);
    assert!(!opts.headless_cdp_enabled);
    assert_eq!(opts.popup_policy, PopupPolicy::Auto);
}

#[test]
fn forbidden_cli_switches_are_rejected() {
    for bad in [
        "no-sandbox",
        "single-process",
        "remote-debugging-port",
        "user-data-dir",
        "cache-path",
        "root-cache-path",
        "disable-web-security",
        "rust-cef-custom-schemes",
        "--lang",
    ] {
        let mut settings = RuntimeSettings::default();
        settings.allowlisted_switches.push(CliSwitch::flag(bad));
        assert_eq!(
            settings.validate(),
            Err(ConfigError::ForbiddenSwitch),
            "switch {bad} should be rejected"
        );
    }
    let mut settings = RuntimeSettings::default();
    settings
        .allowlisted_switches
        .push(CliSwitch::flag("mute-audio"));
    assert_eq!(settings.validate(), Ok(()));
}

#[test]
fn native_hwnd_bounds_and_offscreen_runtime_gate_are_enforced() {
    let bad_coord = PixelRect {
        x: MAX_NATIVE_COORD + 1,
        y: 0,
        width: 100,
        height: 100,
    };
    assert_eq!(bad_coord.validate(), Err(CreateError::InvalidOptions));

    let bad_bound = PixelRect {
        x: 0,
        y: 0,
        width: MAX_NATIVE_BOUND + 1,
        height: 100,
    };
    assert_eq!(bad_bound.validate(), Err(CreateError::InvalidOptions));

    assert_eq!(
        BrowserSurfaceMode::Offscreen.validate_for_runtime(false),
        Err(CreateError::InvalidOptions)
    );
    let native = BrowserSurfaceMode::NativeChildHwnd(NativeChildHwndConfig {
        parent_hwnd: NonZeroUsize::new(1).unwrap(),
        initial_bounds: PixelRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        },
        activate_on_creation: false,
    });
    assert_eq!(native.validate_for_runtime(false), Ok(()));
    let _ = (
        BrowserId::new(RuntimeGeneration::new(1), 1),
        NonZeroU64::new(1),
    );
}

#[test]
fn core_safety_and_budget_constants_match_contract() {
    assert_eq!(MAX_JS_SCRIPT_BYTES, 256 * 1024);
    assert_eq!(MAX_JS_PAYLOAD_BYTES, 256 * 1024);
    assert_eq!(MAX_JS_JSON_DEPTH, 32);
    assert_eq!(MAX_PENDING_EVALS_PER_BROWSER, 64);
    assert_eq!(DEFAULT_CPU_FRAME_BUDGET, 256 * 1024 * 1024);
    assert_eq!(SHARED_TEXTURE_SLOT_COUNT, 4);
}

#[test]
fn custom_scheme_config_constructors_and_asset_redaction_match_contract() {
    let app = CustomSchemeConfig::standard_app("app", Some("demo".into()));
    assert_eq!(app.scheme, "app");
    assert_eq!(app.domain.as_deref(), Some("demo"));
    assert_eq!(app.options, CustomSchemeOptions::standard_app());
    assert!(app.asset_source.is_none());

    let custom = CustomSchemeConfig::new("local", None, CustomSchemeOptions::default());
    assert_eq!(custom.options, CustomSchemeOptions::default());

    let asset = MemoryAsset::html(SENTINEL.as_bytes().to_vec());
    assert!(!format!("{asset:?}").contains(SENTINEL));

    let resp = InterceptAction::Respond {
        status_code: 200,
        mime_type: "text/plain".into(),
        headers: vec![("Authorization".into(), format!("Bearer {SENTINEL}"))],
        body: SENTINEL.as_bytes().to_vec(),
    };
    assert!(!format!("{resp:?}").contains(SENTINEL));
}

#[test]
fn url_request_spec_validation_fails_closed_on_malformed_inputs() {
    let mut bad_url = UrlRequestSpec::get(UrlRequestTarget::DefaultProfile, "https://a.invalid/\n");
    assert_eq!(bad_url.validate(), Err(EngineError::InvalidRequest));
    bad_url.url = "   ".into();
    assert_eq!(bad_url.validate(), Err(EngineError::InvalidRequest));

    let mut bad_header =
        UrlRequestSpec::get(UrlRequestTarget::DefaultProfile, "https://a.invalid/");
    bad_header
        .headers
        .push(("X-Test".into(), "val\r\ninjected".into()));
    assert_eq!(bad_header.validate(), Err(EngineError::InvalidRequest));

    let mut get_with_body =
        UrlRequestSpec::get(UrlRequestTarget::DefaultProfile, "https://a.invalid/");
    get_with_body.upload_body = Some(b"payload".to_vec());
    assert_eq!(get_with_body.validate(), Err(EngineError::InvalidRequest));

    let mut head_with_body =
        UrlRequestSpec::get(UrlRequestTarget::DefaultProfile, "https://a.invalid/");
    head_with_body.method = UrlRequestMethod::Head;
    head_with_body.upload_body = Some(b"payload".to_vec());
    assert_eq!(head_with_body.validate(), Err(EngineError::InvalidRequest));

    let mut zero_resp = UrlRequestSpec::get(UrlRequestTarget::DefaultProfile, "https://a.invalid/");
    zero_resp.max_response_bytes = 0;
    assert_eq!(zero_resp.validate(), Err(EngineError::InvalidRequest));

    let mut low_timeout =
        UrlRequestSpec::get(UrlRequestTarget::DefaultProfile, "https://a.invalid/");
    low_timeout.timeout_ms = MIN_URL_REQUEST_TIMEOUT_MS - 1;
    assert_eq!(low_timeout.validate(), Err(EngineError::InvalidRequest));

    let mut high_timeout =
        UrlRequestSpec::get(UrlRequestTarget::DefaultProfile, "https://a.invalid/");
    high_timeout.timeout_ms = MAX_URL_REQUEST_TIMEOUT_MS + 1;
    assert_eq!(high_timeout.validate(), Err(EngineError::InvalidRequest));
}

#[test]
fn runtime_config_builder_fails_closed_when_required_fields_are_missing() {
    assert_eq!(
        RuntimeConfig::builder().build(),
        Err(ConfigError::MissingThreadMode)
    );
    assert_eq!(
        RuntimeConfig::builder()
            .thread_mode(ThreadMode::Threaded)
            .build(),
        Err(ConfigError::MissingRuntimeFiles)
    );
    let dir = std::env::temp_dir();
    assert_eq!(
        RuntimeConfig::builder()
            .thread_mode(ThreadMode::Threaded)
            .files(RuntimeFiles {
                directory: dir.clone(),
                helper_executable: dir.join("cef-rs-helper.exe"),
            })
            .build(),
        Err(ConfigError::MissingRootCachePath)
    );
}

#[test]
fn single_use_ledger_evicts_consumed_history_at_named_cap() {
    let mut ledger = SingleUseLedger::new(8);
    let total = (MAX_CONSUMED_HOST_REQUEST_TOKENS + 16) as u64;
    for id in 1..=total {
        ledger.insert(id).unwrap();
        ledger.take(&id).unwrap();
    }
    assert!(ledger.is_empty());
    // Oldest entries past MAX_CONSUMED_HOST_REQUEST_TOKENS are evicted fail-closed as unknown.
    assert_eq!(
        ledger.take(&1),
        Err(HostCapabilityError::UnknownOrStaleToken)
    );
    // Recent entries remain marked AlreadyConsumed.
    assert_eq!(
        ledger.take(&total),
        Err(HostCapabilityError::AlreadyConsumed)
    );
}
