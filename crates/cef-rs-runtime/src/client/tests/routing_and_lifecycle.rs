use super::*;

#[test]
fn screen_origin_only_triggers_monitor_change_when_monitor_rects_change() {
    let vp = ViewportState::new(Viewport {
        width: 800,
        height: 600,
        scale: 1.0,
    });
    assert_eq!(vp.set_screen_origin(0, 0), (true, true));
    assert_eq!(vp.set_screen_origin(0, 0), (false, false));
    assert_eq!(vp.set_screen_origin(12, 16), (true, false));
}

#[test]
fn viewport_state_snapshot_is_atomic_for_scale_and_origin() {
    let vp = ViewportState::new(Viewport {
        width: 800,
        height: 600,
        scale: 1.0,
    });
    assert_eq!(
        vp.snapshot(),
        (
            Viewport {
                width: 800,
                height: 600,
                scale: 1.0
            },
            None
        )
    );
    let _ = vp.set_screen_origin(100, 200);
    vp.set(Viewport {
        width: 1200,
        height: 800,
        scale: 1.5,
    });
    assert_eq!(
        vp.snapshot(),
        (
            Viewport {
                width: 1200,
                height: 800,
                scale: 1.5,
            },
            Some((100, 200))
        )
    );
    assert_eq!(vp.screen_point(10, 20), Some((115, 230)));
}

#[test]
fn osr_paint_ignores_zero_and_oversized_16385_frames_without_faulting() {
    let (_registry, state, observers) = frame_fixture();
    let handler = RuntimeRenderHandler::new(state);
    let dummy_px = [1u8, 2, 3, 255];

    // CPU on_paint: 0-dimension and > 16384 frames are dropped without fault.
    handler.on_paint(
        None,
        PaintElementType::VIEW,
        None,
        dummy_px.as_ptr(),
        0,
        100,
    );
    handler.on_paint(
        None,
        PaintElementType::VIEW,
        None,
        dummy_px.as_ptr(),
        100,
        0,
    );
    handler.on_paint(
        None,
        PaintElementType::VIEW,
        None,
        dummy_px.as_ptr(),
        MAX_OSR_TEXTURE_DIMENSION + 1,
        10,
    );
    handler.on_paint(
        None,
        PaintElementType::VIEW,
        None,
        dummy_px.as_ptr(),
        10,
        MAX_OSR_TEXTURE_DIMENSION + 1,
    );

    // GPU on_accelerated_paint: 0-dimension and > 16384 frames are dropped without fault.
    let mut zero_info = cef::AcceleratedPaintInfo::default();
    zero_info.extra.coded_size = cef::Size {
        width: 0,
        height: 100,
    };
    zero_info.extra.visible_rect = cef::Rect {
        x: 0,
        y: 0,
        width: 0,
        height: 100,
    };
    handler.on_accelerated_paint(None, PaintElementType::VIEW, None, Some(&zero_info));

    let mut oversized_info = cef::AcceleratedPaintInfo::default();
    oversized_info.extra.coded_size = cef::Size {
        width: MAX_OSR_TEXTURE_DIMENSION + 1,
        height: 16,
    };
    oversized_info.extra.visible_rect = cef::Rect {
        x: 0,
        y: 0,
        width: MAX_OSR_TEXTURE_DIMENSION + 1,
        height: 16,
    };
    handler.on_accelerated_paint(None, PaintElementType::VIEW, None, Some(&oversized_info));

    assert_eq!(observers.frames.load(Ordering::Relaxed), 0);
    assert_eq!(observers.failures.load(Ordering::Relaxed), 0);
}

#[test]
fn viewport_state_screen_point_uses_client_offset_scale_and_client_to_screen() {
    #[allow(clashing_extern_declarations)]
    #[link(name = "user32")]
    unsafe extern "system" {
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: isize,
            menu: isize,
            instance: isize,
            param: *mut std::ffi::c_void,
        ) -> isize;
        fn DestroyWindow(hwnd: isize) -> i32;
    }
    const WS_POPUP: u32 = 0x8000_0000;
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let raw = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            200,
            160,
            600,
            400,
            0,
            0,
            0,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(raw, 0);
    struct Guard(isize);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
    let _guard = Guard(raw);
    let hwnd = std::num::NonZeroUsize::new(raw as usize).unwrap();

    let vp = ViewportState::new_with_parent(
        Viewport {
            width: 800,
            height: 600,
            scale: 1.5,
        },
        Some(hwnd),
    );
    assert!(vp.set_client_offset(10.0, 44.0));
    assert!(!vp.set_client_offset(10.0, 44.0));
    assert!(!vp.set_client_offset(f32::NAN, 10.0));

    // Expected client physical coords: round((100 + 10) * 1.5) = 165, round((50 + 44) * 1.5) = 141.
    let expected = crate::native_hwnd::client_to_screen(hwnd, 165, 141).unwrap();
    assert_eq!(vp.screen_point(100, 50), Some(expected));
}

#[test]
fn native_context_menu_handler_passes_through_without_intercepting() {
    let (_registry, state, _observers) = frame_fixture();
    assert!(!state.native_context_menu.is_open());
    let handler = NativeContextMenuHandler::new(state.clone());
    handler.on_before_context_menu(None, None, None, None);
    assert_eq!(handler.run_context_menu(None, None, None, None, None), 0);
    assert!(state.native_context_menu.is_open());
    assert_eq!(
        handler.on_context_menu_command(None, None, None, 113, EventFlags::default()),
        0
    );
    handler.on_context_menu_dismissed(None, None);
    assert!(!state.native_context_menu.is_open());
    assert!(
        state
            .native_context_menu
            .was_active_within(std::time::Duration::from_millis(400))
    );
}

#[test]
fn decoupled_popup_routing_matches_cefsharp_defaults_and_overrides() {
    use cef_rs_core::host_capabilities::{
        NavigationDecision, PopupDecision, PopupDisposition, PopupPolicy, PopupRequest,
    };
    let (registry, base_state, observers) = frame_fixture();
    let policy = NativePolicy::new(
        Arc::new(
            crate::policy::CompiledPolicy::compile(&cef_rs_core::contracts::TrustedContentPolicy {
                allowed_origins: vec!["https://allowed.local".into()],
                allow_embedded_data: true,
            })
            .unwrap(),
        ),
        Arc::downgrade(&registry),
    );
    let state = Arc::new(BrowserClientState::new(
        base_state.browser,
        base_state.viewport.clone(),
        base_state.store.clone(),
        observers.clone(),
        observers,
        Arc::downgrade(&registry),
        policy,
        "https://allowed.local/",
    ));
    let make_req = |url: &str| PopupRequest {
        browser: state.browser,
        target_url: url.into(),
        target_frame_name: "_blank".into(),
        disposition: PopupDisposition::NewForegroundTab,
        user_gesture: true,
        policy_allowed: true,
    };

    // 1. Headless unattached Auto -> Cancel + PolicyAction::Popup denial.
    assert_eq!(
        state.resolve_popup_decision(make_req("https://allowed.local/a")),
        (PopupDecision::Cancel, true)
    );

    // 2. View attached with Auto -> AllowNativePopup (CefSharp default).
    state.routing.set_view_attached(true);
    assert_eq!(
        state.resolve_popup_decision(make_req("https://allowed.local/a")),
        (
            PopupDecision::AllowNativePopup {
                no_javascript_access: false
            },
            false
        )
    );

    // 3. Explicit NavigateCurrentTab policy -> NavigateCurrentTab.
    state
        .routing
        .set_popup_policy(PopupPolicy::NavigateCurrentTab);
    assert_eq!(
        state.resolve_popup_decision(make_req("https://allowed.local/a")),
        (PopupDecision::NavigateCurrentTab, false)
    );

    // 4. Binding on_popup UI listener overrides default policy -> Cancel without denial + queues event.
    state.routing.set_popup_policy(PopupPolicy::Auto);
    state.routing.set_popup_ui_listener_active(true);
    assert_eq!(
        state.resolve_popup_decision(make_req("https://allowed.local/b")),
        (PopupDecision::Cancel, false)
    );

    // 5. Synchronous PopupFilter overrides UI listener and policy.
    state.routing.set_popup_filter(Some(Arc::new(|req| {
        if req.target_url.ends_with("/tab") {
            PopupDecision::NavigateCurrentTab
        } else {
            PopupDecision::AllowNativePopup {
                no_javascript_access: true,
            }
        }
    })));
    assert_eq!(
        state.resolve_popup_decision(make_req("https://allowed.local/tab")),
        (PopupDecision::NavigateCurrentTab, false)
    );
    assert_eq!(
        state.resolve_popup_decision(make_req("https://allowed.local/win")),
        (
            PopupDecision::AllowNativePopup {
                no_javascript_access: true
            },
            false
        )
    );

    // 6. on_open_urlfrom_tab follows resolved decision (NavigateCurrentTab -> 0, disallowed -> 1).
    state.routing.set_popup_filter(None);
    state.routing.set_popup_ui_listener_active(false);
    state
        .routing
        .set_popup_policy(PopupPolicy::NavigateCurrentTab);
    let req_handler = RuntimeRequestHandler::new(state.clone());
    let ok_url = CefString::from("https://allowed.local/midclick");
    let bad_url = CefString::from("https://blocked.invalid/midclick");
    assert_eq!(
        req_handler.on_open_urlfrom_tab(
            None,
            None,
            Some(&ok_url),
            WindowOpenDisposition::NEW_BACKGROUND_TAB,
            1
        ),
        0
    );
    assert_eq!(
        req_handler.on_open_urlfrom_tab(
            None,
            None,
            Some(&bad_url),
            WindowOpenDisposition::NEW_BACKGROUND_TAB,
            1
        ),
        1
    );

    // 7. NavigationFilter can inspect/cancel otherwise policy-allowed navigations.
    state.routing.set_navigation_filter(Some(Arc::new(|nav| {
        if nav.url.ends_with("/stop") {
            NavigationDecision::Cancel
        } else {
            NavigationDecision::Allow
        }
    })));
    let nav_filter = state.routing.navigation_filter().unwrap();
    assert_eq!(
        nav_filter(&NavigationRequest {
            browser: state.browser,
            url: "https://allowed.local/stop".into(),
            method: "GET".into(),
            is_main_frame: true,
            is_redirect: false,
            user_gesture: true,
            transition_type: 0,
        }),
        NavigationDecision::Cancel
    );

    // 8. Open-web policy allows subframe blanks/blobs and JS empty popup targets
    // while keeping strict single-origin policies fail-closed.
    assert!(!state.allows_popup_target(""));
    assert!(!state.allows_popup_target("about:blank"));
    assert!(!state.allows_navigation("about:blank", false));
    assert!(!state.allows_resource("blob:https://allowed.local/id", false));

    let (open_registry, open_base, open_observers) = frame_fixture();
    let open_policy = NativePolicy::new(
        Arc::new(
            crate::policy::CompiledPolicy::compile(
                &cef_rs_core::contracts::TrustedContentPolicy::allow_all_http_https(true),
            )
            .unwrap(),
        ),
        Arc::downgrade(&open_registry),
    );
    let open_state = BrowserClientState::new(
        open_base.browser,
        open_base.viewport.clone(),
        open_base.store.clone(),
        open_observers.clone(),
        open_observers,
        Arc::downgrade(&open_registry),
        open_policy,
        "https://cn.bing.com/search?q=cef+rust",
    );
    assert!(open_state.allows_popup_target(""));
    assert!(open_state.allows_popup_target("about:blank"));
    assert!(open_state.allows_navigation("about:blank", false));
    assert!(open_state.allows_navigation("about:srcdoc", false));
    assert!(!open_state.allows_navigation("about:srcdoc", true));
    assert!(open_state.allows_resource("blob:https://cn.bing.com/abc", false));
    assert!(!open_state.allows_resource("blob:null/abc", false));
}

#[test]
fn focus_keyboard_drag_opt_in_audio_and_per_browser_capabilities_work() {
    use cef_rs_core::contracts::{BrowserKeyEventKind, FocusRequestSource};
    use cef_rs_core::host_capabilities::{
        AudioStreamService, DragEnterDecision, FocusDecision, KeyEventDecision, PopupDecision,
        PopupRequest, PopupService, PreKeyDecision,
    };
    use cef_rs_core::ports::EXT_EVENT_DRAGGABLE_REGIONS;

    let (registry, state, _observers) = frame_fixture();
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);

    // 1. FocusHandler: allows by default, cancels only when filter rejects.
    let focus = RuntimeFocusHandler::new(state.clone());
    assert_eq!(focus.on_set_focus(None, FocusSource::NAVIGATION), 0);
    state.routing.set_focus_filter(Some(Arc::new(|_, src| {
        if src == FocusRequestSource::Navigation {
            FocusDecision::Cancel
        } else {
            FocusDecision::Allow
        }
    })));
    assert_eq!(focus.on_set_focus(None, FocusSource::NAVIGATION), 1);
    assert_eq!(focus.on_set_focus(None, FocusSource::SYSTEM), 0);

    // 2. KeyboardHandler: PreKeyEvent shortcut/handled and OnKeyEvent handled.
    let kbd = RuntimeKeyboardHandler::new(state.clone());
    let key = KeyEvent {
        size: std::mem::size_of::<KeyEvent>(),
        type_: KeyEventType::KEYDOWN,
        modifiers: 0,
        windows_key_code: 0x41,
        native_key_code: 30,
        is_system_key: 0,
        character: b'a' as u16,
        unmodified_character: b'a' as u16,
        focus_on_editable_field: 1,
    };
    let mut is_shortcut = 0;
    assert_eq!(
        kbd.on_pre_key_event(None, Some(&key), None, Some(&mut is_shortcut)),
        0
    );
    assert_eq!(is_shortcut, 0);
    state.routing.set_pre_key_filter(Some(Arc::new(|_, ev| {
        assert_eq!(ev.kind, BrowserKeyEventKind::KeyDown);
        if ev.windows_key_code == 0x41 {
            PreKeyDecision::PassAsShortcut
        } else {
            PreKeyDecision::Handled
        }
    })));
    assert_eq!(
        kbd.on_pre_key_event(None, Some(&key), None, Some(&mut is_shortcut)),
        0
    );
    assert_eq!(is_shortcut, 1);

    let key_handled = KeyEvent {
        windows_key_code: 0x42,
        ..key
    };
    assert_eq!(
        kbd.on_pre_key_event(None, Some(&key_handled), None, None),
        1
    );
    state.routing.set_key_event_filter(Some(Arc::new(|_, ev| {
        if ev.windows_key_code == 0x42 {
            KeyEventDecision::Handled
        } else {
            KeyEventDecision::PassThrough
        }
    })));
    assert_eq!(kbd.on_key_event(None, Some(&key), None), 0);
    assert_eq!(kbd.on_key_event(None, Some(&key_handled), None), 1);

    // 3. DragHandler: default allow, filter can cancel, draggable regions gate on EXT_EVENT.
    let drag = crate::client_handlers::RuntimeDragHandler::new(state.clone());
    let drag_copy =
        crate::outbound_drag::core_mask_to_cef(cef_rs_core::outbound_drag::DragOperationMask::COPY);
    assert_eq!(drag.on_drag_enter(None, None, drag_copy), 0);
    let expected_browser = state.browser;
    state
        .routing
        .set_drag_enter_filter(Some(Arc::new(move |info| {
            assert_eq!(info.browser, expected_browser);
            DragEnterDecision::Cancel
        })));
    assert_eq!(drag.on_drag_enter(None, None, drag_copy), 1);
    assert!(!state.wants_extended_event(EXT_EVENT_DRAGGABLE_REGIONS));
    let region = DraggableRegion {
        bounds: Rect {
            x: 1,
            y: 2,
            width: 100,
            height: 24,
        },
        draggable: 1,
    };
    drag.on_draggable_regions_changed(None, None, Some(&[region]));
    assert!(registry.take_view_events(state.browser).is_empty());

    state
        .routing
        .set_extended_event_mask(EXT_EVENT_DRAGGABLE_REGIONS);
    assert!(state.wants_extended_event(EXT_EVENT_DRAGGABLE_REGIONS));

    // 4. Opt-in AudioHandler: None when audio is unset, Some when set (per-browser or runtime).
    let client = BrowserClientBuilder::build(state.clone());
    assert!(client.audio_handler().is_none());
    assert!(client.drag_handler().is_some());
    assert!(client.frame_handler().is_some());

    struct TestAudio;
    impl AudioStreamService for TestAudio {}
    state
        .routing
        .set_browser_host_capabilities(Some(HostCapabilities {
            audio: Some(Arc::new(TestAudio)),
            ..Default::default()
        }));
    assert!(client.audio_handler().is_some());

    // 5. Per-browser HostCapabilities popup override merges with runtime fallback.
    struct RuntimePopup;
    impl PopupService for RuntimePopup {
        fn decide_popup(&self, _request: PopupRequest) -> PopupDecision {
            PopupDecision::NavigateCurrentTab
        }
    }
    state.policy.set_host_capabilities(HostCapabilities {
        popup: Some(Arc::new(RuntimePopup)),
        ..Default::default()
    });
    let sample_popup = PopupRequest {
        browser: state.browser,
        target_url: "https://allowed.local/next".into(),
        target_frame_name: "_blank".into(),
        disposition: cef_rs_core::host_capabilities::PopupDisposition::NewWindow,
        user_gesture: true,
        policy_allowed: true,
    };
    assert_eq!(
        state.resolve_popup_decision(sample_popup.clone()),
        (PopupDecision::NavigateCurrentTab, false)
    );
    struct BrowserPopup;
    impl PopupService for BrowserPopup {
        fn decide_popup(&self, _request: PopupRequest) -> PopupDecision {
            PopupDecision::AllowNativePopup {
                no_javascript_access: true,
            }
        }
    }
    state
        .routing
        .set_browser_host_capabilities(Some(HostCapabilities {
            popup: Some(Arc::new(BrowserPopup)),
            audio: Some(Arc::new(TestAudio)),
            ..Default::default()
        }));
    assert_eq!(
        state.resolve_popup_decision(sample_popup),
        (
            PopupDecision::AllowNativePopup {
                no_javascript_access: true
            },
            false
        )
    );
}

#[test]
fn pending_post_bootstrap_claims_once_matches_origin_and_supersedes() {
    let (_registry, state, _observers) = frame_fixture();
    let boot1 = state.arm_pending_post(
        "https://allowed.local".into(),
        "https://allowed.local/PostDataTest.html".into(),
        b"a=1".to_vec(),
        None,
    );
    assert!(state.is_post_bootstrap_url(&boot1));
    assert!(!state.claim_post_bootstrap_response(&boot1, "POST"));
    assert!(state.claim_post_bootstrap_response(&boot1, "GET"));
    assert!(!state.claim_post_bootstrap_response(&boot1, "GET"));
    let taken = state
        .take_ready_pending_post(&boot1)
        .expect("bootstrap origin matches");
    assert_eq!(taken.url, "https://allowed.local/PostDataTest.html");
    assert_eq!(taken.post_data, b"a=1");
    assert!(!state.is_post_bootstrap_url(&boot1));
    assert!(state.take_ready_pending_post(&boot1).is_none());

    let boot2 = state.arm_pending_post(
        "https://allowed.local".into(),
        "https://allowed.local/PostDataTest.html".into(),
        b"b=2".to_vec(),
        Some("text/plain".into()),
    );
    assert_ne!(boot1, boot2);
    state.clear_pending_post();
    assert!(!state.is_post_bootstrap_url(&boot2));
    assert!(!state.claim_post_bootstrap_response(&boot2, "GET"));
}
