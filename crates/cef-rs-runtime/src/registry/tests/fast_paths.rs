use super::*;

#[test]
fn writable_cef_string_exposes_non_null_mut_ptr_unlike_default() {
    let mut default_str = CefString::default();
    let default_ptr: *mut cef::sys::_cef_string_utf16_t = (&mut default_str).into();
    assert!(
        default_ptr.is_null(),
        "CefString::default() converts to NULL for mutable out-params"
    );

    let mut writable = WritableCefString::new();
    let mut cef_writable = writable.as_mut_cef();
    let writable_ptr: *mut cef::sys::_cef_string_utf16_t = (&mut cef_writable).into();
    assert!(
        !writable_ptr.is_null(),
        "WritableCefString must provide a non-null writable cef_string_t"
    );
    assert!(cef_writable.try_set("sample pref error"));
    assert_eq!(writable.to_string_lossy(), "sample pref error");
}

#[test]
fn build_browser_settings_maps_frame_rate_encoding_color_and_feature_states() {
    let defaults = build_browser_settings(&BrowserOptions::default(), 0xFFFF_FFFF);
    assert_eq!(defaults.windowless_frame_rate, 120);
    assert_eq!(defaults.background_color, 0xFFFF_FFFF);
    assert_eq!(defaults.javascript, cef::State::DEFAULT);

    let custom = BrowserOptions::default()
        .with_frame_rate(120)
        .with_background_color(0xFF00_AA55)
        .with_default_encoding("UTF-8")
        .with_feature_states(cef_rs_core::contracts::BrowserFeatureStates {
            javascript: CefFeatureState::Disabled,
            local_storage: CefFeatureState::Enabled,
            image_loading: CefFeatureState::Disabled,
            tab_to_links: CefFeatureState::Enabled,
            javascript_access_clipboard: CefFeatureState::Disabled,
        });
    let mapped = build_browser_settings(&custom, 0xFFFF_FFFF);
    assert_eq!(mapped.windowless_frame_rate, 120);
    assert_eq!(mapped.background_color, 0xFF00_AA55);
    assert_eq!(mapped.default_encoding.to_string(), "UTF-8");
    assert_eq!(mapped.javascript, cef::State::DISABLED);
    assert_eq!(mapped.local_storage, cef::State::ENABLED);
    assert_eq!(mapped.image_loading, cef::State::DISABLED);
    assert_eq!(mapped.tab_to_links, cef::State::ENABLED);
    assert_eq!(mapped.javascript_access_clipboard, cef::State::DISABLED);
}

#[test]
fn begin_create_rejects_out_of_range_frame_rate_without_registering() {
    let (r, _, posted, _) = registry_with_posting(true);
    let absent = BrowserId::new(RuntimeGeneration::new(1), 88);
    for fps in [0, 241] {
        let mut invalid = config();
        invalid.options.windowless_frame_rate = Some(fps);
        assert_eq!(
            r.begin_create(absent, invalid),
            Err(CreateError::InvalidOptions)
        );
        assert!(matches!(r.frame_source(absent), Err(EngineError::Closed)));
    }
    assert!(posted.lock().unwrap().is_empty());
}

#[test]
fn ux_events_bounded_cap_64_and_take_ux_events_drains() {
    let (r, _, _, _) = registry_with_posting(true);
    let browser = BrowserId::new(RuntimeGeneration::new(1), 89);
    alive(&r, browser);
    for index in 0..70 {
        r.navigation_event(
            browser,
            BrowserEvent::TooltipChanged(format!("tip-{index}")),
        );
    }
    let drained = r.take_ux_events(browser);
    assert_eq!(drained.len(), MAX_UX_EVENTS);
    assert_eq!(
        drained.first(),
        Some(&BrowserEvent::TooltipChanged("tip-6".into()))
    );
    assert_eq!(
        drained.last(),
        Some(&BrowserEvent::TooltipChanged("tip-69".into()))
    );
    assert!(r.take_ux_events(browser).is_empty());
    assert!(
        r.take_ux_events(BrowserId::new(RuntimeGeneration::new(2), 89))
            .is_empty()
    );
    assert!(
        r.take_ux_events(BrowserId::new(RuntimeGeneration::new(1), 99))
            .is_empty()
    );
}

#[test]
fn evaluate_script_cancels_on_navigation_termination_and_close() {
    let (r, sinks, _, executor) = registry_with_posting(true);
    let b1 = BrowserId::new(RuntimeGeneration::new(1), 91);
    alive(&r, b1);

    let id1 = r
        .submit_eval(b1, &executor, "1 + 1".into(), JsFrameScope::MainFrame, 5000)
        .expect("eval 1 admitted");
    assert_eq!(r.pending_requests(), 1);
    // Main-frame navigation cancels pending evals and bumps document_epoch.
    r.navigation_observation(
        b1,
        BrowserEvent::LoadStarted {
            is_main_frame: true,
        },
        Some("app://local/next.html".into()),
    );
    assert_eq!(r.pending_requests(), 0);
    // Late completion from old epoch is dropped as stale.
    r.complete_eval(id1, Some(1), EvalOutcome::Value("2".into()));
    assert_eq!(r.js_bridge_stats().3, 1);

    let js_evts = r.take_js_events(b1);
    assert!(matches!(
        js_evts.as_slice(),
        [BrowserEvent::EvalCompleted {
            id,
            outcome: EvalOutcome::Err(EvalError::Navigated),
        }] if *id == id1
    ));

    // Renderer termination cancels cleanly.
    let id2 = r
        .submit_eval(b1, &executor, "2 + 2".into(), JsFrameScope::MainFrame, 5000)
        .expect("eval 2 admitted");
    r.renderer_event(
        b1,
        BrowserEvent::RendererTerminated {
            native_status: 1,
            code: Some(9),
        },
    );
    assert_eq!(r.pending_requests(), 0);
    assert!(matches!(
        r.take_js_events(b1).as_slice(),
        [BrowserEvent::EvalCompleted {
            id,
            outcome: EvalOutcome::Err(EvalError::RendererTerminated),
        }] if *id == id2
    ));

    // Bring back b2 to test close + direct unallocated EvaluateScript refusal.
    let b2 = BrowserId::new(RuntimeGeneration::new(1), 92);
    alive(&r, b2);
    let control = RuntimeBrowserControl::new(b2, executor.clone(), r.clone());
    assert_eq!(
        control.submit(BrowserCommand::EvaluateScript {
            id: EvalRequestId {
                browser: b2,
                sequence: 9999,
            },
            script: "1".into(),
            frame_scope: JsFrameScope::MainFrame,
            timeout_ms: 1000,
        }),
        Err(EngineError::InvalidRequest)
    );
    let id3 = control
        .evaluate_script("3 + 3".into(), JsFrameScope::MainFrame, 1000)
        .expect("eval 3 admitted");
    assert_eq!(r.pending_requests(), 1);
    r.before_close(b2);
    assert_eq!(r.pending_requests(), 0);
    let events = sinks.events.lock().unwrap();
    assert!(events.iter().any(|e| {
        matches!(
            e,
            BrowserEvent::EvalCompleted {
                id,
                outcome: EvalOutcome::Err(EvalError::Closed),
            } if *id == id3
        )
    }));
}

#[test]
fn windowless_disabled_rejects_offscreen_and_admits_native_child_hwnd() {
    let (registry, _, _, _executor) = registry_with_posting(true);
    registry.set_windowless_rendering_enabled(false);
    assert!(!registry.windowless_rendering_enabled());

    let offscreen_id = BrowserId::new(registry.runtime_generation(), 93);
    assert_eq!(
        registry.begin_create(offscreen_id, config()),
        Err(CreateError::InvalidOptions)
    );

    let native_id = BrowserId::new(registry.runtime_generation(), 94);
    let native_cfg = cef_rs_core::contracts::NativeChildHwndConfig {
        parent_hwnd: NonZeroUsize::new(0x1234).unwrap(),
        initial_bounds: PixelRect {
            x: 0,
            y: 0,
            width: 640,
            height: 480,
        },
        activate_on_creation: false,
    };
    let mut cfg = config();
    cfg.options.surface_mode = BrowserSurfaceMode::NativeChildHwnd(native_cfg);
    registry.begin_create(native_id, cfg).unwrap();

    let (_source, mode) = registry.claim_view_attachment(native_id).unwrap();
    assert_eq!(mode, BrowserSurfaceMode::NativeChildHwnd(native_cfg));
    assert_eq!(
        registry.surface_mode(native_id),
        Some(BrowserSurfaceMode::NativeChildHwnd(native_cfg))
    );
}

#[test]
fn fast_mouse_move_burst_coalesces_to_one_task_without_backpressure() {
    let (registry, _, posted, executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 195);
    alive(&registry, id);
    let control = RuntimeBrowserControl::new(id, executor, registry.clone());
    assert!(control.is_fast_input_ready());

    for i in 0..1000 {
        assert_eq!(
            control.submit_mouse_move_fast(i, i * 2, false, MouseModifiers::default()),
            Ok(())
        );
    }

    let drain_posts = posted
        .lock()
        .unwrap()
        .iter()
        .filter(
            |payload| matches!(payload, TaskPayload::DrainMouseMoves { browser } if *browser == id),
        )
        .count();
    assert_eq!(drain_posts, 1);

    let queue = Arc::clone(&registry.lock().browsers.get(&id).unwrap().fast_mouse);
    let drained = queue.take_all_for_task();
    assert_eq!(drained.len(), 1000);
    let move_coords = |m: &FastMouseMove| match m.kind {
        FastPointerKind::Move { x, y, .. } => (x, y),
        FastPointerKind::Wheel { .. } => panic!("expected Move"),
    };
    assert_eq!(drained.front().map(move_coords), Some((0, 0)));
    assert_eq!(drained.back().map(move_coords), Some((999, 1998)));
}

#[test]
fn fast_mouse_move_cut_preserves_causal_order_across_button_events() {
    let (registry, _, _posted, executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 196);
    alive(&registry, id);
    let control = RuntimeBrowserControl::new(id, executor, registry.clone());
    let queue = Arc::clone(&registry.lock().browsers.get(&id).unwrap().fast_mouse);

    control
        .submit_mouse_move_fast(10, 20, false, MouseModifiers::default())
        .unwrap();
    control
        .submit_mouse_move_fast(30, 40, false, MouseModifiers::default())
        .unwrap();
    let cut = queue.current_order();

    control
        .submit_mouse_move_fast(50, 60, false, MouseModifiers::default())
        .unwrap();
    control
        .submit_mouse_move_fast(70, 80, false, MouseModifiers::default())
        .unwrap();

    let move_coords = |m: &FastMouseMove| match m.kind {
        FastPointerKind::Move { x, y, .. } => (x, y),
        FastPointerKind::Wheel { .. } => panic!("expected Move"),
    };
    let pre = queue.take_up_to(cut);
    let pre_coords: Vec<(i32, i32)> = pre.iter().map(move_coords).collect();
    assert_eq!(pre_coords, vec![(10, 20), (30, 40)]);

    let post = queue.take_remaining_inline();
    let post_coords: Vec<(i32, i32)> = post.iter().map(move_coords).collect();
    assert_eq!(post_coords, vec![(50, 60), (70, 80)]);
}

#[test]
fn fast_wheel_interleaves_with_mouse_move_and_preserves_button_cut_order() {
    let (registry, _, posted, executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 199);
    alive(&registry, id);
    let control = RuntimeBrowserControl::new(id, executor, registry.clone());
    let queue = Arc::clone(&registry.lock().browsers.get(&id).unwrap().fast_mouse);

    control
        .submit_mouse_move_fast(10, 20, false, MouseModifiers::default())
        .unwrap();
    control
        .submit_mouse_wheel_fast(10, 20, 0, -100, MouseModifiers::default())
        .unwrap();
    let cut = queue.current_order();
    control
        .submit_mouse_wheel_fast(15, 25, 0, -33, MouseModifiers::default())
        .unwrap();

    let drain_posts = posted
        .lock()
        .unwrap()
        .iter()
        .filter(
            |payload| matches!(payload, TaskPayload::DrainMouseMoves { browser } if *browser == id),
        )
        .count();
    assert_eq!(drain_posts, 1);

    let pre = queue.take_up_to(cut);
    assert_eq!(pre.len(), 2);
    assert!(matches!(
        pre[0].kind,
        FastPointerKind::Move { x: 10, y: 20, .. }
    ));
    assert!(matches!(
        pre[1].kind,
        FastPointerKind::Wheel { delta_y: -100, .. }
    ));

    let post = queue.take_remaining_inline();
    assert_eq!(post.len(), 1);
    assert!(matches!(
        post[0].kind,
        FastPointerKind::Wheel {
            x: 15,
            y: 25,
            delta_y: -33,
            ..
        }
    ));
}

#[test]
fn fast_zoom_burst_coalesces_to_latest_level_on_one_task() {
    let (registry, _, posted, executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 200);
    alive(&registry, id);
    let control = RuntimeBrowserControl::new(id, executor, registry.clone());
    let viewport_before = registry.lock().browsers.get(&id).unwrap().viewport.get();

    for step in 1..=25 {
        assert_eq!(
            control.submit_zoom_level_fast(f64::from(step) * 0.1),
            Ok(())
        );
    }

    let posted_guard = posted.lock().unwrap();
    let zoom_posts = posted_guard
        .iter()
        .filter(|payload| matches!(payload, TaskPayload::ApplyZoom { browser } if *browser == id))
        .count();
    assert_eq!(posted_guard.len(), 1);
    assert_eq!(zoom_posts, 1);
    drop(posted_guard);

    let viewport_after = registry.lock().browsers.get(&id).unwrap().viewport.get();
    assert_eq!(viewport_after, viewport_before);

    let slot = Arc::clone(&registry.lock().browsers.get(&id).unwrap().fast_zoom);
    let taken = slot.take_for_task();
    assert!(taken.is_some_and(|v| (v - 2.5).abs() < 1e-9));
    assert_eq!(slot.take_for_task(), None);
}

#[test]
fn fast_zoom_rejected_when_not_ready_or_closed() {
    let (registry, _, _posted, executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 201);
    registry.begin_create(id, config()).unwrap();
    let control = RuntimeBrowserControl::new(id, executor, registry.clone());

    assert_eq!(
        control.submit_zoom_level_fast(0.5),
        Err(EngineError::NotReady)
    );
    assert_eq!(
        control.submit_zoom_level_fast(f64::NAN),
        Err(EngineError::InvalidRequest)
    );
    {
        let mut state = registry.lock();
        let draining = state.draining;
        let entry = state.browsers.get_mut(&id).unwrap();
        entry.session.after_created();
        entry.sync_fast_mouse_ready(draining);
    }
    assert_eq!(control.submit_zoom_level_fast(0.5), Ok(()));
    registry.before_close(id);
    assert_eq!(
        control.submit_zoom_level_fast(1.0),
        Err(EngineError::NotReady)
    );
}

#[test]
fn fast_mouse_move_rejected_when_not_ready_or_closed() {
    let (registry, _, _posted, executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 197);
    registry.begin_create(id, config()).unwrap();
    let control = RuntimeBrowserControl::new(id, executor.clone(), registry.clone());

    assert!(!control.is_fast_input_ready());
    assert_eq!(
        control.submit_mouse_move_fast(1, 2, false, MouseModifiers::default()),
        Err(EngineError::NotReady)
    );

    {
        let mut state = registry.lock();
        let draining = state.draining;
        let entry = state.browsers.get_mut(&id).unwrap();
        entry.session.after_created();
        entry.sync_fast_mouse_ready(draining);
    }
    assert!(control.is_fast_input_ready());
    assert_eq!(
        control.submit_mouse_move_fast(3, 4, false, MouseModifiers::default()),
        Ok(())
    );

    registry.renderer_event(
        id,
        BrowserEvent::RendererTerminated {
            native_status: 1,
            code: Some(9),
        },
    );
    assert!(!control.is_fast_input_ready());
    assert_eq!(
        control.submit_mouse_move_fast(5, 6, false, MouseModifiers::default()),
        Err(EngineError::NotReady)
    );

    let id2 = BrowserId::new(registry.runtime_generation(), 198);
    alive(&registry, id2);
    let control2 = RuntimeBrowserControl::new(id2, executor, registry.clone());
    assert!(control2.is_fast_input_ready());
    registry.before_close(id2);
    assert!(!control2.is_fast_input_ready());
    assert_eq!(
        control2.submit_mouse_move_fast(7, 8, false, MouseModifiers::default()),
        Err(EngineError::NotReady)
    );
}

#[test]
fn fast_pointer_batch_coalesces_adjacent_matching_wheels_preserving_move_order() {
    let plain = MouseModifiers::default();
    let shifted = MouseModifiers {
        shift: true,
        ..MouseModifiers::default()
    };
    let batch = vec![
        FastMouseMove {
            order: 1,
            kind: FastPointerKind::Wheel {
                x: 10,
                y: 20,
                delta_x: 0,
                delta_y: -33,
                modifiers: plain,
            },
        },
        FastMouseMove {
            order: 2,
            kind: FastPointerKind::Wheel {
                x: 12,
                y: 24,
                delta_x: 0,
                delta_y: -67,
                modifiers: plain,
            },
        },
        FastMouseMove {
            order: 3,
            kind: FastPointerKind::Move {
                x: 30,
                y: 40,
                leaving: false,
                modifiers: plain,
            },
        },
        FastMouseMove {
            order: 4,
            kind: FastPointerKind::Wheel {
                x: 30,
                y: 40,
                delta_x: -10,
                delta_y: 0,
                modifiers: shifted,
            },
        },
        FastMouseMove {
            order: 5,
            kind: FastPointerKind::Wheel {
                x: 31,
                y: 41,
                delta_x: -15,
                delta_y: 0,
                modifiers: shifted,
            },
        },
        FastMouseMove {
            order: 6,
            kind: FastPointerKind::Wheel {
                x: 31,
                y: 41,
                delta_x: 0,
                delta_y: -50,
                modifiers: plain,
            },
        },
    ];

    let coalesced = coalesce_fast_pointer_batch(batch);
    assert_eq!(coalesced.len(), 4);
    assert_eq!(
        coalesced[0].kind,
        FastPointerKind::Wheel {
            x: 12,
            y: 24,
            delta_x: 0,
            delta_y: -100,
            modifiers: plain,
        }
    );
    assert_eq!(
        coalesced[1].kind,
        FastPointerKind::Move {
            x: 30,
            y: 40,
            leaving: false,
            modifiers: plain,
        }
    );
    assert_eq!(
        coalesced[2].kind,
        FastPointerKind::Wheel {
            x: 31,
            y: 41,
            delta_x: -25,
            delta_y: 0,
            modifiers: shifted,
        }
    );
    assert_eq!(
        coalesced[3].kind,
        FastPointerKind::Wheel {
            x: 31,
            y: 41,
            delta_x: 0,
            delta_y: -50,
            modifiers: plain,
        }
    );
}

#[test]
fn view_events_seeding_bounded_eviction_and_terminal_cleanup_preserve_ux_events() {
    let (r, _, _, _) = registry_with_posting(true);

    // 1. Pre-attached Created seeds exactly once on claim_view_attachment; later duplicate Created is ignored.
    let b1 = BrowserId::new(RuntimeGeneration::new(1), 210);
    alive(&r, b1);
    assert!(r.take_view_events(b1).is_empty());
    r.claim_view_attachment(b1).unwrap();
    r.emit(b1, BrowserEvent::Created);
    assert_eq!(r.take_view_events(b1), vec![BrowserEvent::Created]);
    assert!(r.take_view_events(b1).is_empty());

    // 2. Attaching during Creating receives Created when emitted later, preserves Created/Closed under cap,
    // and leaves ux_events MAX_UX_EVENTS=64 untouched.
    let b2 = BrowserId::new(RuntimeGeneration::new(1), 211);
    r.begin_create(b2, config()).unwrap();
    r.claim_view_attachment(b2).unwrap();
    assert!(r.take_view_events(b2).is_empty());
    {
        let mut st = r.lock();
        st.browsers.get_mut(&b2).unwrap().session.after_created();
    }
    r.mark_created_reported(b2);
    r.emit(b2, BrowserEvent::Created);
    for i in 0..(MAX_VIEW_EVENTS + 10) {
        r.navigation_event(b2, BrowserEvent::TitleChanged(format!("t-{i}")));
    }
    r.emit(b2, BrowserEvent::Closed);

    let drained = r.take_view_events(b2);
    assert_eq!(drained.len(), MAX_VIEW_EVENTS);
    assert_eq!(drained.first(), Some(&BrowserEvent::Created));
    assert_eq!(drained.last(), Some(&BrowserEvent::Closed));
    // Terminal entry is removed on drain.
    assert!(r.take_view_events(b2).is_empty());
    // UX queue was never polluted by TitleChanged or Created/Closed and stays empty.
    assert!(r.take_ux_events(b2).is_empty());

    // Foreign runtime returns empty.
    assert!(
        r.take_view_events(BrowserId::new(RuntimeGeneration::new(2), 210))
            .is_empty()
    );
}
