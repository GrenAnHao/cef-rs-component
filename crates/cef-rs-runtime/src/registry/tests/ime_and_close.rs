use super::*;

#[derive(Default)]
struct RecordedClicks(StdMutex<Vec<String>>);

impl MouseClickTarget for RecordedClicks {
    fn focus(&mut self, focused: bool) {
        self.0.lock().unwrap().push(format!("focus {focused}"));
    }

    fn move_to(&mut self, x: i32, y: i32, modifiers: u32) {
        self.0
            .lock()
            .unwrap()
            .push(format!("move {x} {y} {modifiers}"));
    }

    fn button(&mut self, x: i32, y: i32, modifiers: u32, up: bool, click_count: i32) {
        self.0
            .lock()
            .unwrap()
            .push(format!("button {x} {y} {modifiers} {up} {click_count}"));
    }
}

#[test]
fn mouse_click_dispatches_focus_move_down_up_with_core_modifier_flags() {
    use cef_rs_core::ports::MouseModifiers;
    use std::num::NonZeroU8;

    let audit = NativeAudit::new();
    let mut sink = RecordedClicks::default();
    dispatch_mouse_click(
        MouseClick {
            x: 37,
            y: 41,
            modifiers: MouseModifiers {
                shift: true,
                control: false,
                alt: true,
                platform: true,
            },
            click_count: NonZeroU8::new(2).unwrap(),
        },
        &audit,
        &mut sink,
    );

    let flags = cef_rs_core::keymap::modifier_flags(true, false, true, true);
    // DIPs are passed through unchanged; the same count reaches both halves.
    assert_eq!(
        sink.0.into_inner().unwrap(),
        [
            "focus true".to_owned(),
            format!("move 37 41 {flags}"),
            format!("button 37 41 {flags} false 2"),
            format!("button 37 41 {flags} true 2"),
        ]
    );
    // Exactly one audit entry per native call.
    assert_eq!(audit.snapshot(), (4, 0));
}

// ---- IME geometry slot -------------------------------------------------

fn ime_report(bounds: &[ImeRect]) -> ImeReportedBounds {
    ImeReportedBounds::Reported {
        count: bounds.len(),
        retained: bounds.to_vec(),
    }
}

#[test]
fn ime_snapshot_is_not_ready_until_a_callback_is_observed() {
    let (registry, sinks) = ime_registry();
    let browser = BrowserId::new(RuntimeGeneration::new(1), 81);
    alive(&registry, browser);
    let handle = BrowserHandle::new(RuntimeBrowserControl::new(
        browser,
        Executor::new(registry.runtime_generation(), &registry, NativeAudit::new()),
        registry.clone(),
    ));
    // A live instance that never produced a real callback reports NotReady,
    // never a synthesized zero observation.
    assert_eq!(handle.ime_snapshot(), Err(EngineError::NotReady));
    let wakes = sinks.wakes.load(Ordering::Acquire);
    assert_eq!(
        registry.observe_ime(
            browser,
            Some(Utf16Range { start: 0, end: 1 }),
            ime_report(&[])
        ),
        Ok(Some(1)),
        "an empty report is a real observation"
    );
    let snapshot = handle.ime_snapshot().unwrap();
    assert_eq!(snapshot.browser, browser);
    assert_eq!(snapshot.status, ImeStatus::Cleared);
    assert_eq!(snapshot.observed_input_epoch, 1);
    assert_eq!(sinks.wakes.load(Ordering::Acquire), wakes + 1);
    assert!(sinks.events.lock().unwrap().is_empty());
}

#[test]
fn ime_geometry_is_bounded_and_invalid_reports_clear_previous_bounds() {
    let (registry, sinks) = ime_registry();
    let browser = BrowserId::new(RuntimeGeneration::new(1), 82);
    alive(&registry, browser);
    let wakes = sinks.wakes.load(Ordering::Acquire);
    let range = Some(Utf16Range { start: 0, end: 2 });
    let bounds = [ime_rect(4, 6, 8, 18), ime_rect(12, 6, 8, 18)];
    assert_eq!(
        registry.observe_ime(browser, range, ime_report(&bounds)),
        Ok(Some(1))
    );
    let ready = registry.ime_snapshot(browser).unwrap();
    assert_eq!(ready.status, ImeStatus::Ready);
    assert_eq!(ready.character_bounds, bounds.to_vec());
    assert_eq!(ready.range, range);
    assert_eq!(sinks.wakes.load(Ordering::Acquire), wakes + 1);

    // Over-cap is refused before collection and wakes without a frame.
    let over = ImeReportedBounds::from_reported(MAX_IME_CHARACTER_BOUNDS + 1, || {
        Some(ime_rect(0, 0, 1, 1))
    });
    assert_eq!(registry.observe_ime(browser, range, over), Ok(Some(2)));
    let rejected = registry.ime_snapshot(browser).unwrap();
    assert_eq!(
        rejected.status,
        ImeStatus::Rejected(ImeRejection::OverflowAllocation)
    );
    assert!(rejected.character_bounds.is_empty());
    assert_eq!(sinks.wakes.load(Ordering::Acquire), wakes + 2);

    // Bad geometry rejects and clears the old rectangles.
    assert_eq!(
        registry.observe_ime(browser, range, ime_report(&bounds)),
        Ok(Some(3))
    );
    assert_eq!(
        registry.observe_ime(browser, range, ime_report(&[ime_rect(0, 0, -4, 18)])),
        Ok(Some(4))
    );
    let invalid = registry.ime_snapshot(browser).unwrap();
    assert_eq!(
        invalid.status,
        ImeStatus::Rejected(ImeRejection::InvalidGeometry)
    );
    assert!(invalid.character_bounds.is_empty());

    // A missing array is not an empty one.
    assert_eq!(
        registry.observe_ime(browser, range, ImeReportedBounds::Missing),
        Ok(Some(5))
    );
    assert_eq!(
        registry.ime_snapshot(browser).unwrap().status,
        ImeStatus::Rejected(ImeRejection::MissingGeometry)
    );
}

struct CloseWakeFixture {
    registry: Arc<UiRegistry>,
    sinks: Arc<ImeSinks>,
    control: Arc<RuntimeBrowserControl>,
    browser: BrowserId,
    posts: Arc<StdMutex<Vec<CloseMode>>>,
}

impl CloseWakeFixture {
    fn new() -> Self {
        let (registry, sinks) = ime_registry();
        let browser = BrowserId::new(registry.runtime_generation(), 85);
        alive(&registry, browser);
        assert_eq!(
            registry.observe_ime(
                browser,
                Some(Utf16Range { start: 0, end: 1 }),
                ime_report(&[ime_rect(1, 2, 3, 4)]),
            ),
            Ok(Some(1))
        );
        let executor = Executor::new(registry.runtime_generation(), &registry, NativeAudit::new());
        registry.attach_executor(&executor);
        let posts = Arc::new(StdMutex::new(Vec::new()));
        let recorded = posts.clone();
        executor.set_test_post(Arc::new(move |payload| {
            let TaskPayload::Close {
                browser: actual,
                mode,
                ..
            } = payload
            else {
                panic!("unexpected post in close wake fixture")
            };
            assert_eq!(*actual, browser);
            recorded.lock().unwrap().push(*mode);
            true
        }));
        let control = RuntimeBrowserControl::new(browser, executor, registry.clone());
        Self {
            registry,
            sinks,
            control,
            browser,
            posts,
        }
    }
}

#[test]
fn close_ticket_is_reused_when_its_ime_wake_reenters_with_force() {
    let f = CloseWakeFixture::new();
    let nested_ticket = Arc::new(StdMutex::new(None));
    let (control, output) = (f.control.clone(), nested_ticket.clone());
    *f.sinks.on_wake.lock().unwrap() = Some(Box::new(move || {
        // Detect the old lock inversion without making a broken run hang.
        assert!(
            control.active_close.try_lock().is_ok(),
            "close wake retained the ticket lock"
        );
        *output.lock().unwrap() = Some(control.request_close(CloseMode::Force));
    }));
    let first = f.control.request_close(CloseMode::Graceful);
    let nested = nested_ticket.lock().unwrap().take().unwrap();
    assert_eq!(
        (first.browser, first.sequence),
        (nested.browser, nested.sequence)
    );
    assert_eq!(first.result(), CloseResult::Pending);
    assert_eq!(nested.result(), CloseResult::Pending);
    assert_eq!(f.posts.lock().unwrap().as_slice(), &[CloseMode::Force]);
    f.registry.before_close(f.browser);
    assert_eq!(first.result(), CloseResult::Closed);
    assert_eq!(nested.result(), CloseResult::Closed);
}

#[test]
fn close_ticket_cancelled_during_its_ime_wake_does_not_post() {
    let f = CloseWakeFixture::new();
    let (registry, browser) = (f.registry.clone(), f.browser);
    *f.sinks.on_wake.lock().unwrap() = Some(Box::new(move || {
        let request = registry
            .dialogs
            .insert_test(
                browser,
                close_prompt_cut_in_test(&registry, browser),
                std::time::Instant::now(),
                Box::new(|allow| assert!(!allow)),
            )
            .ok()
            .unwrap();
        registry.answer_before_unload(request, false).unwrap();
    }));
    let cancelled = f.control.request_close(CloseMode::Graceful);
    assert_eq!(cancelled.result(), CloseResult::Cancelled);
    assert_eq!(f.registry.snapshot(f.browser).state, SessionState::Alive);
    assert!(f.posts.lock().unwrap().is_empty());
    let second = f.control.request_close(CloseMode::Graceful);
    assert_ne!(second.sequence, cancelled.sequence);
    assert_eq!(second.result(), CloseResult::Pending);
    assert!(
        f.registry
            .schedule_browser_close(f.browser, CloseMode::Force, Some(&cancelled))
            .is_none()
    );
    assert_eq!(f.posts.lock().unwrap().as_slice(), &[CloseMode::Graceful]);
    f.registry.before_close(f.browser);
    assert_eq!(second.result(), CloseResult::Closed);
    assert_eq!(cancelled.result(), CloseResult::Cancelled);
}

#[test]
fn queued_close_of_cancelled_ticket_cannot_reclose_original_browser() {
    let (registry, _, posted, executor) = registry_with_posting(true);
    let browser = BrowserId::new(registry.runtime_generation(), 86);
    alive(&registry, browser);
    let control = RuntimeBrowserControl::new(browser, executor, registry.clone());
    let old = control.request_close(CloseMode::Graceful);
    let queued = posted.lock().unwrap()[0].clone();
    assert!(matches!(&queued, TaskPayload::Close { ticket: Some(ticket), .. } if ticket == &old));

    cancel_graceful_in_test(&registry, browser);
    assert_eq!(old.result(), CloseResult::Cancelled);
    admit_queued_close_in_test(&registry, &queued);
    assert_eq!(registry.snapshot(browser).state, SessionState::Alive);
    assert!(registry.lock().browsers[&browser].close_mode.is_none());
    assert!(registry.lock().browsers[&browser].close_posted.is_none());
    assert_eq!(posted.lock().unwrap().len(), 1);

    let new = control.request_close(CloseMode::Force);
    assert_ne!(new.sequence, old.sequence);
    assert!(
        matches!(&posted.lock().unwrap()[1], TaskPayload::Close { mode: CloseMode::Force, ticket: Some(ticket), .. } if ticket == &new)
    );
    registry.before_close(browser);
    assert_eq!(old.result(), CloseResult::Cancelled);
    assert_eq!(new.result(), CloseResult::Closed);
}

#[test]
fn input_deferred_close_carries_cancelled_ticket_across_cleanup_handoff() {
    let (registry, _, posted, executor) = registry_with_posting(true);
    let browser = BrowserId::new(registry.runtime_generation(), 87);
    alive(&registry, browser);
    let control = RuntimeBrowserControl::new(browser, executor, registry.clone());
    control
        .submit(BrowserCommand::ResetInput(InputResetReason::FocusLost))
        .unwrap();
    let old = control.request_close(CloseMode::Graceful);
    let queued = posted.lock().unwrap().last().unwrap().clone();
    admit_queued_close_in_test(&registry, &queued);
    let handed_off = registry
        .lock()
        .browsers
        .get_mut(&browser)
        .unwrap()
        .close_waiting_input
        .take()
        .unwrap();
    assert_eq!(handed_off.ticket.as_ref(), Some(&old));

    // Model a cancel during the unlocked wake after the reset code has
    // already moved this deferred close to a local variable.
    cancel_graceful_in_test(&registry, browser);
    assert_eq!(old.result(), CloseResult::Cancelled);
    registry.close_now_inner(
        browser,
        handed_off.mode,
        handed_off.ticket.as_ref(),
        #[cfg(feature = "test-support")]
        None,
    );
    let state = registry.lock();
    let entry = &state.browsers[&browser];
    assert_eq!(entry.session.snapshot().state, SessionState::Alive);
    assert!(entry.close_waiting_input.is_none());
    assert!(entry.close_mode.is_none());
}

#[test]
fn ime_reset_and_close_refuse_late_geometry_and_wake_outside_the_lock() {
    let (registry, sinks) = ime_registry();
    let browser = BrowserId::new(RuntimeGeneration::new(1), 83);
    alive(&registry, browser);
    let range = Some(Utf16Range { start: 0, end: 1 });
    let bounds = [ime_rect(1, 2, 3, 4)];
    assert_eq!(
        registry.observe_ime(browser, range, ime_report(&bounds)),
        Ok(Some(1))
    );
    let wakes = sinks.wakes.load(Ordering::Acquire);

    // Losing the text target invalidates the retained anchor outside the
    // lock. The flag is a stream observation, not a permanent gate: fixed
    // CEF reports it only through OnVirtualKeyboardRequested.
    registry.set_accepts_text(browser, false);
    let cleared = registry.ime_snapshot(browser).unwrap();
    assert_eq!(cleared.status, ImeStatus::Unavailable);
    assert!(cleared.character_bounds.is_empty());
    assert_eq!(sinks.wakes.load(Ordering::Acquire), wakes + 1);

    // Close intent retires the anchor, and a late callback cannot revive it.
    assert_eq!(
        registry.observe_ime(browser, range, ime_report(&bounds)),
        Ok(Some(3))
    );
    registry.note_close_intent(browser, CloseMode::Graceful);
    assert_eq!(
        registry.ime_snapshot(browser).unwrap().status,
        ImeStatus::Unavailable
    );
    assert_eq!(
        registry.observe_ime(browser, range, ime_report(&bounds)),
        Ok(None)
    );

    registry.before_close(browser);
    assert_eq!(
        registry.ime_snapshot(browser),
        Err(EngineError::Closed),
        "a closed instance never reports a stale slot"
    );
    assert_eq!(
        registry.observe_ime(browser, range, ime_report(&bounds)),
        Ok(None)
    );
}

#[test]
fn ime_dispatch_effects_and_stale_guard_match_commit_semantics() {
    let (registry, sinks) = ime_registry();
    let browser = BrowserId::new(RuntimeGeneration::new(1), 84);
    alive(&registry, browser);
    let range = Some(Utf16Range { start: 0, end: 1 });
    let bounds = [ime_rect(5, 5, 5, 15)];

    // Only a new composition clears before dispatch; commit/finish/cancel
    // clear after a successful native call; everything else leaves it.
    let effect = |kind| ime_dispatch_effect(Some(&InputEvent { epoch: 1, kind }));
    assert_eq!(
        effect(InputKind::ImeSet {
            text: "x".into(),
            selection: Utf16Range { start: 0, end: 1 },
            replacement: None,
        }),
        ImeDispatchEffect::ClearBefore
    );
    for kind in [
        InputKind::Text("x".into()),
        InputKind::ImeFinish {
            keep_selection: false,
        },
        InputKind::ImeCancel,
    ] {
        assert_eq!(effect(kind), ImeDispatchEffect::ClearAfter);
    }
    assert_eq!(
        effect(InputKind::ImeFinish {
            keep_selection: true,
        }),
        ImeDispatchEffect::ClearAfter
    );
    assert_eq!(
        ime_dispatch_effect(None),
        ImeDispatchEffect::None,
        "a non-input command must not retire geometry"
    );

    assert_eq!(
        registry.observe_ime(browser, range, ime_report(&bounds)),
        Ok(Some(1))
    );
    let observed = registry.ime_revision(browser).unwrap();
    // A synchronous callback the native call itself produced is newer than
    // the anchor this commit retires, so the stale guard leaves it alone.
    assert_eq!(
        registry.observe_ime(browser, range, ime_report(&bounds)),
        Ok(Some(2))
    );
    assert!(!registry.invalidate_stale_ime(browser, observed));
    assert_eq!(
        registry.ime_snapshot(browser).unwrap().status,
        ImeStatus::Ready
    );
    // The unchanged revision is still clearable.
    let unchanged = registry.ime_revision(browser).unwrap();
    assert!(registry.invalidate_stale_ime(browser, unchanged));
    assert_eq!(
        registry.ime_snapshot(browser).unwrap().status,
        ImeStatus::Unavailable
    );
    assert!(sinks.wakes.load(Ordering::Acquire) >= 2);
}

#[test]
fn ime_failure_cutpoints_wake_after_unlock_even_without_a_reset_task() {
    for path in ["validation", "post", "execution"] {
        let (registry, sinks) = ime_registry();
        let browser = BrowserId::new(RuntimeGeneration::new(1), 87);
        alive(&registry, browser);
        let executor = Executor::new(registry.runtime_generation(), &registry, NativeAudit::new());
        registry.attach_executor(&executor);
        let posted = Arc::new(StdMutex::new(Vec::new()));
        let observed = posted.clone();
        executor.set_test_post(Arc::new(move |payload| {
            if path == "post" {
                return false;
            }
            observed.lock().unwrap().push(payload.clone());
            true
        }));
        registry
            .observe_ime(
                browser,
                Some(Utf16Range { start: 0, end: 1 }),
                ime_report(&[ime_rect(1, 2, 3, 4)]),
            )
            .unwrap();
        let before = sinks.wakes.load(Ordering::Acquire);
        let kind = if path == "validation" {
            InputKind::ReplaceText {
                text: "x".into(),
                replacement: Utf16Range { start: 0, end: 1 },
            }
        } else {
            InputKind::Text("x".into())
        };
        let result = registry.submit_command(
            browser,
            &executor,
            BrowserCommand::Input(InputEvent { epoch: 1, kind }),
        );
        match path {
            "validation" => assert_eq!(result, Err(EngineError::UnsupportedInputReplacement)),
            "post" => assert_eq!(result, Err(EngineError::PostRejected)),
            _ => {
                assert!(result.is_ok());
                let payload = posted.lock().unwrap()[0].clone();
                let TaskPayload::Command(envelope) = payload else {
                    panic!("expected the admitted command");
                };
                // Real run_command failure branch, but no native Browser or
                // CEF input call: this is protocol evidence, not native IME.
                registry.run_command(envelope);
            }
        }
        assert_eq!(
            registry.ime_snapshot(browser).unwrap().status,
            ImeStatus::Unavailable,
            "{path}"
        );
        assert_eq!(
            sinks.wakes.load(Ordering::Acquire),
            before + 1,
            "{path}: reset may never execute"
        );
    }
}

#[test]
fn ime_snapshot_rejects_a_foreign_runtime_and_an_unknown_browser() {
    let (registry, _) = ime_registry();
    let browser = BrowserId::new(RuntimeGeneration::new(1), 85);
    alive(&registry, browser);
    assert_eq!(
        registry.ime_snapshot(BrowserId::new(RuntimeGeneration::new(2), 85)),
        Err(EngineError::WrongRuntime)
    );
    assert_eq!(
        registry.ime_snapshot(BrowserId::new(RuntimeGeneration::new(1), 86)),
        Err(EngineError::Closed)
    );
    // An unobserved live browser is NotReady, not zeros from another
    // identity; a foreign/absent identity is refused before that check.
    assert_eq!(registry.ime_snapshot(browser), Err(EngineError::NotReady));
}
