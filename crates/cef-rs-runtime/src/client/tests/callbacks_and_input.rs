use super::*;

#[test]
fn paint_callbacks_use_both_runtime_slots_and_one_pending_frame_wake() {
    let (registry, state, observers) = frame_fixture();
    let source = registry.frame_source(state.browser).unwrap();
    let handler = RuntimeRenderHandler::new(state.clone());
    let first = [1, 2, 3, 255].repeat(4);
    handler.on_paint(None, PaintElementType::VIEW, None, first.as_ptr(), 2, 2);
    let detached_pixels = source
        .latest(SurfaceKind::View)
        .unwrap()
        .cpu_pixels()
        .unwrap()
        .clone();
    let next = [4, 5, 6, 127].repeat(4);
    handler.on_paint(None, PaintElementType::VIEW, None, next.as_ptr(), 2, 2);
    assert_eq!(observers.wakes.load(Ordering::Relaxed), 1);
    assert_eq!(observers.frames.load(Ordering::Relaxed), 2);
    assert_eq!(registry.frame_budget_stats(state.browser).unwrap().used, 32);
    assert_eq!(
        source
            .latest(SurfaceKind::View)
            .unwrap()
            .cpu_pixels()
            .unwrap()
            .as_slice(),
        next.as_slice()
    );
    assert_eq!(detached_pixels.as_slice(), first.as_slice());
    assert!(source.take_update().is_some());
    assert!(source.take_update().is_none());

    handler.on_popup_show(None, 1);
    handler.on_popup_size(
        None,
        Some(&Rect {
            x: 1,
            y: 1,
            width: 1,
            height: 1,
        }),
    );
    let popup = [9, 8, 7, 127];
    handler.on_paint(None, PaintElementType::POPUP, None, popup.as_ptr(), 1, 1);
    assert_eq!(observers.wakes.load(Ordering::Relaxed), 2);
    assert_eq!(
        source
            .latest(SurfaceKind::Popup)
            .unwrap()
            .cpu_pixels()
            .unwrap()
            .as_slice(),
        &popup
    );
    assert_eq!(registry.frame_budget_stats(state.browser).unwrap().used, 36);
    assert!(source.take_update().is_some());
    let view_generation = source.snapshot().view.generation;
    handler.on_popup_show(None, 0);
    assert!(source.latest(SurfaceKind::Popup).is_none());
    assert_eq!(source.snapshot().view.generation, view_generation);
    assert!(source.latest(SurfaceKind::View).is_some());

    // Actual life-span adapter revokes the same Source and captured handler.
    RuntimeLifeSpanHandler::new(state.clone()).on_before_close(None);
    assert!(source.snapshot().closed);
    assert!(source.latest(SurfaceKind::View).is_none());
    handler.on_paint(None, PaintElementType::VIEW, None, next.as_ptr(), 2, 2);
    assert_eq!(observers.frames.load(Ordering::Relaxed), 3);
    assert_eq!(registry.frame_budget_stats(state.browser).unwrap().used, 16);
    drop(detached_pixels);
    assert_eq!(registry.frame_budget_stats(state.browser).unwrap().used, 0);
    assert_eq!(observers.failures.load(Ordering::Relaxed), 0);
}

#[test]
fn viewport_change_revokes_capture_tokens_and_discards_old_callback_sizes() {
    let (_registry, state, observers) = frame_fixture();
    let token = state.store.capture_token(SurfaceKind::View, 2, 2).unwrap();
    let old = [1, 2, 3, 255].repeat(4);
    let old_frame = state.store.copy_frame(&token, &old).unwrap();
    state
        .set_viewport(Viewport {
            width: 3,
            height: 2,
            scale: 1.0,
        })
        .unwrap();
    assert_eq!(
        state.store.publish(old_frame).unwrap_err(),
        FrameError::StaleGeneration
    );
    let handler = RuntimeRenderHandler::new(state.clone());
    handler.on_paint(None, PaintElementType::VIEW, None, old.as_ptr(), 2, 2);
    assert_eq!(observers.frames.load(Ordering::Relaxed), 0);
    assert_eq!(observers.failures.load(Ordering::Relaxed), 0);
    assert_eq!(
        pixel_extent(1, 1, f32::NAN),
        Err(FrameError::InvalidDimensions)
    );
    assert_eq!(
        pixel_extent(i32::MAX, i32::MAX, 1.),
        Err(FrameError::InvalidDimensions)
    );
    assert_eq!(
        pixel_extent(8193, 8192, 1.),
        Err(FrameError::InvalidDimensions)
    );
    assert_eq!(pixel_extent(3, 2, 1.5).unwrap(), (5, 3));
    assert_eq!(pixel_extent(10, 10, 1.1).unwrap(), (11, 11));
    assert_eq!(
        pixel_extent(1, 1, f32::EPSILON),
        Err(FrameError::InvalidDimensions)
    );

    state
        .set_viewport(Viewport {
            width: 2,
            height: 2,
            scale: 1.1,
        })
        .unwrap();
    handler.on_popup_show(None, 1);
    handler.on_popup_size(
        None,
        Some(&Rect {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        }),
    );
    assert_eq!(
        state.store.snapshot().viewport,
        Some(Viewport {
            width: 2,
            height: 2,
            scale: 1.1
        })
    );
    let view = state.store.capture_token(SurfaceKind::View, 3, 3).unwrap();
    let popup = state.store.capture_token(SurfaceKind::Popup, 3, 3).unwrap();
    let old_view = state.store.copy_frame(&view, &[255; 36]).unwrap();
    let old_popup = state.store.copy_frame(&popup, &[255; 36]).unwrap();
    state
        .set_viewport(Viewport {
            width: 2,
            height: 2,
            scale: 1.2,
        })
        .unwrap();
    assert_eq!(
        pixel_extent(2, 2, 1.1).unwrap(),
        pixel_extent(2, 2, 1.2).unwrap()
    );
    assert_eq!(
        state.store.snapshot().viewport,
        Some(Viewport {
            width: 2,
            height: 2,
            scale: 1.2
        })
    );
    assert_eq!(
        state.store.publish(old_view).unwrap_err(),
        FrameError::StaleGeneration
    );
    assert_eq!(
        state.store.publish(old_popup).unwrap_err(),
        FrameError::StaleGeneration
    );
    assert!(state.store.snapshot().view.generation > view.generation());
    assert!(state.store.snapshot().popup.generation > popup.generation());
    assert!(
        state.store.snapshot().popup.visible,
        "DPI does not synthesize PopupHide"
    );
    handler.on_paint(
        None,
        PaintElementType::POPUP,
        None,
        [255; 36].as_ptr(),
        3,
        3,
    );
    assert!(state.store.latest(SurfaceKind::Popup).is_some());
    assert_eq!(
        observers.frames.load(Ordering::Relaxed),
        1,
        "no second PopupShow needed"
    );
}

#[test]
fn renderer_callback_routes_status_and_suppresses_default_hang_ui() {
    use cef_rs_core::{contracts::*, ports::*};
    struct Sinks;
    impl BrowserEventSink for Sinks {
        fn publish(&self, _: BrowserEventEnvelope) -> PublishResult {
            PublishResult::Published
        }
    }
    impl FrameSink for Sinks {
        fn publish(&self, _: OwnedFrame) -> PublishResult {
            PublishResult::Published
        }
    }
    impl UiDispatcher for Sinks {
        fn wake(&self) -> Result<(), EngineError> {
            Ok(())
        }
    }
    let sinks = Arc::new(Sinks);
    let generation = RuntimeGeneration::new(1);
    let id = BrowserId::new(generation, 1);
    let registry = UiRegistry::new(
        generation,
        sinks.clone(),
        sinks.clone(),
        sinks.clone(),
        crate::executor::NativeAudit::new(),
    );
    let viewport = Viewport {
        width: 320,
        height: 240,
        scale: 1.,
    };
    registry
        .begin_create(
            id,
            BrowserConfig {
                initial_url: "data:text/html,fixture".into(),
                profile: None,
                render_preference: RenderPreference::SoftwareRequired,
                viewport,
                options: Default::default(),
            },
        )
        .unwrap();
    let policy = NativePolicy::new(
        Arc::new(
            crate::policy::CompiledPolicy::compile(&TrustedContentPolicy {
                allowed_origins: vec![],
                allow_embedded_data: true,
            })
            .unwrap(),
        ),
        Arc::downgrade(&registry),
    );
    let state = Arc::new(BrowserClientState::new(
        id,
        Arc::new(ViewportState::new(viewport)),
        new_frame_mailbox(id, viewport).unwrap(),
        sinks.clone(),
        sinks,
        Arc::downgrade(&registry),
        policy,
        "data:text/html,fixture",
    ));
    let handler = RuntimeRequestHandler::new(state);
    handler.on_render_view_ready(None);
    assert_eq!(registry.snapshot(id).renderer.state, RendererState::Running);
    assert_eq!(handler.on_render_process_unresponsive(None, None), 1);
    assert_eq!(
        registry.snapshot(id).renderer.state,
        RendererState::Unresponsive
    );
    handler.on_render_process_responsive(None);
    assert_eq!(registry.snapshot(id).renderer.state, RendererState::Running);
    handler.on_render_process_terminated(None, TerminationStatus::PROCESS_CRASHED, -987, None);
    let snapshot = registry.snapshot(id);
    assert_eq!(
        snapshot.state,
        SessionState::Creating,
        "fault does not synthesize lifecycle"
    );
    assert_eq!(
        snapshot.renderer.last_termination,
        Some(RendererTermination {
            native_status: TerminationStatus::PROCESS_CRASHED.get_raw(),
            code: Some(-987)
        })
    );
}

#[test]
fn aborted_load_is_observable_cancellation_not_network_failure() {
    assert_eq!(
        frame_load_error(true, Errorcode::ABORTED),
        BrowserEvent::LoadCancelled {
            is_main_frame: true,
            code: -3
        }
    );
    assert_eq!(
        frame_load_error(false, Errorcode::ABORTED),
        BrowserEvent::LoadCancelled {
            is_main_frame: false,
            code: -3
        }
    );
    assert_eq!(
        frame_load_error(false, Errorcode::FAILED),
        BrowserEvent::LoadFailed {
            is_main_frame: false,
            code: Errorcode::FAILED.get_raw()
        }
    );
}

#[test]
fn ime_callback_copies_bounded_owned_geometry_and_wakes_without_a_frame() {
    use cef_rs_core::ime::{ImeRejection, ImeStatus};
    let (registry, state, observers) = frame_fixture();
    state.prepare_ime_adapter_test();
    registry.prepare_ime_test_entry(state.browser);
    let handler = RuntimeRenderHandler::new(state.clone());

    let rects = [
        Rect {
            x: 10,
            y: 20,
            width: 12,
            height: 18,
        },
        Rect {
            x: 22,
            y: 20,
            width: 12,
            height: 18,
        },
    ];
    let selected = Range { from: 7, to: 9 };
    handler.on_ime_composition_range_changed(None, Some(&selected), Some(rects.as_slice()));
    let snapshot = registry.ime_snapshot(state.browser).unwrap();
    assert_eq!(snapshot.status, ImeStatus::Ready);
    assert_eq!(snapshot.revision, 1);
    assert_eq!(
        snapshot.range,
        Some(Utf16Range { start: 7, end: 9 }),
        "the reported range is kept, never replaced by a caret guess"
    );
    assert_eq!(snapshot.character_bounds.len(), 2);
    assert_eq!(snapshot.character_bounds[1].x, 22);
    assert_eq!(snapshot.observed_input_epoch, 1);
    assert_eq!(observers.frames.load(Ordering::Relaxed), 0);
    assert_eq!(observers.wakes.load(Ordering::Relaxed), 1);

    // A missing array is a distinct state, not an empty composition.
    handler.on_ime_composition_range_changed(None, Some(&selected), None);
    assert_eq!(
        registry.ime_snapshot(state.browser).unwrap().status,
        ImeStatus::Rejected(ImeRejection::MissingGeometry)
    );
    // An over-cap array is refused before collection.
    let oversized = vec![
        Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1
        };
        cef_rs_core::ime::MAX_IME_CHARACTER_BOUNDS + 1
    ];
    handler.on_ime_composition_range_changed(None, Some(&selected), Some(oversized.as_slice()));
    let overflow = registry.ime_snapshot(state.browser).unwrap();
    assert_eq!(
        overflow.status,
        ImeStatus::Rejected(ImeRejection::OverflowAllocation)
    );
    assert!(overflow.character_bounds.is_empty());

    // Late geometry after OnBeforeClose is dropped, not resurrected.
    RuntimeLifeSpanHandler::new(state.clone()).on_before_close(None);
    let wakes = observers.wakes.load(Ordering::Relaxed);
    let frames = observers.frames.load(Ordering::Relaxed);
    handler.on_ime_composition_range_changed(None, Some(&selected), Some(rects.as_slice()));
    assert_eq!(
        registry.ime_snapshot(state.browser),
        Err(cef_rs_core::ports::EngineError::Closed)
    );
    assert_eq!(observers.wakes.load(Ordering::Relaxed), wakes);
    assert_eq!(observers.frames.load(Ordering::Relaxed), frames);
}

#[test]
fn cursor_and_severity_mappings_cover_all_standard_types() {
    let cases = [
        (CursorType::POINTER, BrowserCursor::Arrow),
        (CursorType::IBEAM, BrowserCursor::IBeam),
        (CursorType::CROSS, BrowserCursor::Crosshair),
        (CursorType::GRABBING, BrowserCursor::ClosedHand),
        (CursorType::GRAB, BrowserCursor::OpenHand),
        (CursorType::HAND, BrowserCursor::PointingHand),
        (CursorType::WESTRESIZE, BrowserCursor::ResizeLeft),
        (CursorType::EASTRESIZE, BrowserCursor::ResizeRight),
        (CursorType::EASTWESTRESIZE, BrowserCursor::ResizeLeftRight),
        (CursorType::NORTHRESIZE, BrowserCursor::ResizeUp),
        (CursorType::SOUTHRESIZE, BrowserCursor::ResizeDown),
        (CursorType::NORTHSOUTHRESIZE, BrowserCursor::ResizeUpDown),
        (
            CursorType::NORTHWESTSOUTHEASTRESIZE,
            BrowserCursor::ResizeUpLeftDownRight,
        ),
        (
            CursorType::NORTHEASTSOUTHWESTRESIZE,
            BrowserCursor::ResizeUpRightDownLeft,
        ),
        (CursorType::COLUMNRESIZE, BrowserCursor::ResizeColumn),
        (CursorType::ROWRESIZE, BrowserCursor::ResizeRow),
        (CursorType::VERTICALTEXT, BrowserCursor::IBeamVertical),
        (CursorType::NOTALLOWED, BrowserCursor::OperationNotAllowed),
        (CursorType::ALIAS, BrowserCursor::DragLink),
        (CursorType::COPY, BrowserCursor::DragCopy),
        (CursorType::CONTEXTMENU, BrowserCursor::ContextualMenu),
        (CursorType::CUSTOM, BrowserCursor::CustomUnsupported),
        (CursorType::WAIT, BrowserCursor::Arrow),
    ];
    for (cef_cursor, expected) in cases {
        assert_eq!(map_cef_cursor(cef_cursor), expected);
    }

    assert_eq!(
        map_log_severity(LogSeverity::VERBOSE),
        ConsoleSeverity::Verbose
    );
    assert_eq!(map_log_severity(LogSeverity::INFO), ConsoleSeverity::Info);
    assert_eq!(
        map_log_severity(LogSeverity::WARNING),
        ConsoleSeverity::Warning
    );
    assert_eq!(map_log_severity(LogSeverity::ERROR), ConsoleSeverity::Error);
    assert_eq!(map_log_severity(LogSeverity::FATAL), ConsoleSeverity::Fatal);
    assert_eq!(
        map_log_severity(LogSeverity::DEFAULT),
        ConsoleSeverity::Default
    );
}

#[test]
fn read_cef_string_list_enforces_item_and_utf8_byte_bounds() {
    let mut list = CefStringList::new();
    for index in 0..10 {
        let entry = format!("https://example.com/{index}/你好世界");
        assert!(list.append(&entry));
    }
    let read = read_cef_string_list(&mut list, 8, 28);
    assert_eq!(read.len(), 8);
    for item in &read {
        assert!(item.len() <= 28);
        assert!(std::str::from_utf8(item.as_bytes()).is_ok());
    }
}

#[test]
fn shortcut_filter_pre_key_consumes_only_matched_keydown() {
    use cef_rs_core::{
        contracts::{ShortcutFilter, ShortcutId, ShortcutRule},
        keymap::EVENTFLAG_CONTROL_DOWN,
    };
    let filter = ShortcutFilter::new(vec![ShortcutRule {
        id: ShortcutId(7),
        windows_key_code: 0x4D,
        shift: false,
        control: true,
        alt: false,
        platform: false,
    }])
    .unwrap();
    assert_eq!(
        filter.match_key(0x4D, EVENTFLAG_CONTROL_DOWN),
        Some(ShortcutId(7))
    );
    assert_eq!(filter.match_key(0x4D, 0), None);
}

#[test]
fn popup_and_auth_preserve_default_deny_and_block_native_popups_on_opt_in() {
    use cef_rs_core::{
        contracts::{RuntimeGeneration, TrustedContentPolicy},
        host_capabilities::{HostCapabilities, PopupRequest, PopupService},
        ports::*,
    };
    struct Sinks;
    impl BrowserEventSink for Sinks {
        fn publish(&self, _: BrowserEventEnvelope) -> PublishResult {
            PublishResult::Published
        }
    }
    impl FrameSink for Sinks {
        fn publish(&self, _: OwnedFrame) -> PublishResult {
            PublishResult::Published
        }
    }
    impl UiDispatcher for Sinks {
        fn wake(&self) -> Result<(), EngineError> {
            Ok(())
        }
    }

    struct Recorder(std::sync::Mutex<Vec<PopupRequest>>);
    impl PopupService for Recorder {
        fn on_popup_request(&self, request: PopupRequest) {
            self.0.lock().unwrap().push(request);
        }
    }

    let viewport = Viewport {
        width: 320,
        height: 240,
        scale: 1.0,
    };
    let sinks = Arc::new(Sinks);
    let id = BrowserId::new(RuntimeGeneration::new(1), 42);
    let policy = NativePolicy::new(
        Arc::new(
            crate::policy::CompiledPolicy::compile(&TrustedContentPolicy {
                allowed_origins: vec!["https://allowed.local".into()],
                allow_embedded_data: true,
            })
            .unwrap(),
        ),
        Weak::new(),
    );
    let state = Arc::new(BrowserClientState::new(
        id,
        Arc::new(ViewportState::new(viewport)),
        new_frame_mailbox(id, viewport).unwrap(),
        sinks.clone(),
        sinks,
        Weak::new(),
        policy.clone(),
        "https://allowed.local/index.html",
    ));
    let lifespan = RuntimeLifeSpanHandler::new(state.clone());
    let request = RuntimeRequestHandler::new(state);
    let url = CefString::from("https://allowed.local/next");

    // Default deny: blocks popup, denies auth and cert.
    assert_eq!(
        lifespan.on_before_popup(
            None,
            None,
            0,
            Some(&url),
            None,
            WindowOpenDisposition::NEW_POPUP,
            1,
            None,
            None,
            None,
            None,
            None,
            None,
        ),
        1
    );
    assert_eq!(
        request.auth_credentials(None, None, 0, None, 0, None, None, None),
        0
    );
    assert_eq!(
        request.on_certificate_error(None, Errorcode::FAILED, None, None, None),
        0
    );
    let (counts, _) = policy.snapshot();
    assert_eq!(counts[PolicyAction::Popup as usize], 1);
    assert_eq!(counts[PolicyAction::Authentication as usize], 1);
    assert_eq!(counts[PolicyAction::Certificate as usize], 1);

    // Opt-in popup still returns 1 so zero unmanaged native popups spawn.
    let rec = Arc::new(Recorder(std::sync::Mutex::new(Vec::new())));
    policy.set_host_capabilities(HostCapabilities {
        popup: Some(rec.clone()),
        ..Default::default()
    });
    assert_eq!(
        lifespan.on_before_popup(
            None,
            None,
            1,
            Some(&url),
            None,
            WindowOpenDisposition::NEW_FOREGROUND_TAB,
            1,
            None,
            None,
            None,
            None,
            None,
            None,
        ),
        1
    );
    let captured = rec.0.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert!(captured[0].policy_allowed);
    assert!(captured[0].user_gesture);
}
