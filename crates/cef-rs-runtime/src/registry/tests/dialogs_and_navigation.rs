use super::*;

#[test]
fn before_unload_reply_has_its_own_lane_and_preserves_the_cancelled_ticket() {
    let (registry, _, posted, executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 60);
    alive(&registry, id);
    let control = RuntimeBrowserControl::new(id, executor.clone(), registry.clone());
    for _ in 0..256 {
        control.submit(BrowserCommand::Reload).unwrap();
    }
    let cancelled = control.request_close(CloseMode::Graceful);
    let called = Arc::new(AtomicU64::new(0));
    let (reenter, count) = (registry.clone(), called.clone());
    let request = registry
        .dialogs
        .insert_test(
            id,
            close_prompt_cut_in_test(&registry, id),
            std::time::Instant::now(),
            Box::new(move |allow| {
                assert!(!allow);
                assert_eq!(reenter.pending_requests(), 0);
                assert_eq!(reenter.snapshot(id).state, SessionState::Alive);
                count.fetch_add(1, Ordering::Relaxed);
            }),
        )
        .ok()
        .unwrap();
    registry.set_draining();
    executor.begin_drain();
    control
        .submit(BrowserCommand::ResolveBeforeUnload {
            request,
            allow: false,
        })
        .unwrap();
    assert_eq!(
        control.submit(BrowserCommand::ResolveBeforeUnload {
            request,
            allow: false
        }),
        Err(EngineError::InvalidRequest)
    );
    assert!(matches!(
        posted.lock().unwrap().last(),
        Some(TaskPayload::Command(_))
    ));
    registry.answer_before_unload(request, false).unwrap();
    assert_eq!(called.load(Ordering::Acquire), 1);
    assert_eq!(cancelled.result(), CloseResult::Cancelled);
    assert_eq!(
        control.submit(BrowserCommand::Reload),
        Err(EngineError::Closing),
        "drain must not reopen"
    );
    let force = control.request_close(CloseMode::Force);
    assert_ne!(force.sequence, cancelled.sequence);
    registry.before_close(id);
    assert_eq!(force.result(), CloseResult::Closed);
    assert_eq!(cancelled.result(), CloseResult::Cancelled);
}

#[test]
fn stale_before_unload_cannot_revoke_or_join_successor_close() {
    for mode in [CloseMode::Graceful, CloseMode::Force] {
        let (registry, sinks, posted, executor) = registry_with_posting(true);
        let browser = BrowserId::new(registry.runtime_generation(), 88);
        alive(&registry, browser);
        let control = RuntimeBrowserControl::new(browser, executor, registry.clone());
        let old = control.request_close(CloseMode::Graceful);
        let old_cut = close_prompt_cut_in_test(&registry, browser).unwrap();
        let answers = Arc::new(AtomicU64::new(0));
        let (seen, r) = (answers.clone(), registry.clone());
        let stale_id = registry
            .dialogs
            .insert_test(
                browser,
                Some(old_cut.clone()),
                std::time::Instant::now(),
                Box::new(move |allow| {
                    assert!(!allow);
                    assert!(
                        r.state.try_lock().is_ok(),
                        "stale callback answered under Registry lock"
                    );
                    seen.fetch_add(1, Ordering::Relaxed);
                }),
            )
            .ok()
            .unwrap();
        // The old continuation was taken out of the bounded table before
        // the original close was settled. It still owns its old cut.
        let stale = registry.dialogs.take(stale_id).unwrap();
        cancel_graceful_in_test(&registry, browser);
        assert_eq!(old.result(), CloseResult::Cancelled);

        let successor = control.request_close(mode);
        assert_ne!(successor.sequence, old.sequence);
        if mode == CloseMode::Graceful {
            let fresh = close_prompt_cut_in_test(&registry, browser).unwrap();
            assert!(!old_cut.same_attempt(&fresh));
        }
        let before = posted.lock().unwrap().len();
        registry.finish_dialog(stale, mode == CloseMode::Force);
        assert_eq!(answers.load(Ordering::Acquire), 1);
        assert_eq!(posted.lock().unwrap().len(), before);
        assert_eq!(registry.snapshot(browser).state, SessionState::Closing);
        assert_eq!(successor.result(), CloseResult::Pending);
        {
            let state = registry.lock();
            let entry = &state.browsers[&browser];
            assert_eq!(entry.close_mode, Some(mode));
            assert!(entry.deferred_force_dialog.is_none());
        }
        assert_eq!(
            sinks
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| **e == BrowserEvent::CloseCancelled)
                .count(),
            1
        );
        registry.before_close(browser);
        assert_eq!(old.result(), CloseResult::Cancelled);
        assert_eq!(successor.result(), CloseResult::Closed);
    }
}

#[test]
fn before_unload_on_same_attempt_waits_for_force_return() {
    let (registry, _, _, executor) = registry_with_posting(true);
    let browser = BrowserId::new(registry.runtime_generation(), 89);
    alive(&registry, browser);
    let control = RuntimeBrowserControl::new(browser, executor, registry.clone());
    let original = control.request_close(CloseMode::Graceful);
    let cut = close_prompt_cut_in_test(&registry, browser);
    let answers = Arc::new(AtomicU64::new(0));
    let (seen, reenter) = (answers.clone(), registry.clone());
    let request = registry
        .dialogs
        .insert_test(
            browser,
            cut,
            std::time::Instant::now(),
            Box::new(move |allow| {
                assert!(!allow);
                assert!(reenter.state.try_lock().is_ok());
                seen.fetch_add(1, Ordering::Relaxed);
            }),
        )
        .ok()
        .unwrap();
    let force = control.request_close(CloseMode::Force);
    assert_eq!(original.sequence, force.sequence);
    registry.answer_before_unload(request, false).unwrap();
    assert_eq!(answers.load(Ordering::Acquire), 0);
    assert!(
        registry.lock().browsers[&browser]
            .deferred_force_dialog
            .is_some()
    );
    // This isolated fixture has no native Browser. Inject the return cut;
    // it exercises the shared take/answer path, not a CEF call.
    registry.finish_force_close(browser);
    registry.finish_force_close(browser);
    assert_eq!(answers.load(Ordering::Acquire), 1);
    assert_eq!(original.result(), CloseResult::Pending);
    registry.before_close(browser);
    assert_eq!(original.result(), CloseResult::Closed);
}

#[test]
fn before_unload_held_force_callback_retires_on_terminal_or_abandon() {
    struct DropWitness(Weak<UiRegistry>, Arc<AtomicU64>);
    impl Drop for DropWitness {
        fn drop(&mut self) {
            let registry = self.0.upgrade().unwrap();
            assert!(
                registry.state.try_lock().is_ok(),
                "callback dropped under Registry lock"
            );
            self.1.fetch_add(1, Ordering::Relaxed);
        }
    }
    for abandon in [false, true] {
        let (registry, _, _, executor) = registry_with_posting(true);
        let browser = BrowserId::new(registry.runtime_generation(), 90);
        alive(&registry, browser);
        let control = RuntimeBrowserControl::new(browser, executor, registry.clone());
        let close = control.request_close(CloseMode::Graceful);
        let cut = close_prompt_cut_in_test(&registry, browser);
        let dropped = Arc::new(AtomicU64::new(0));
        let witness = DropWitness(Arc::downgrade(&registry), dropped.clone());
        let request = registry
            .dialogs
            .insert_test(
                browser,
                cut,
                std::time::Instant::now(),
                Box::new(move |_| {
                    drop(witness);
                    panic!("terminal/abandon must not explicitly answer an unresolved callback");
                }),
            )
            .ok()
            .unwrap();
        assert_eq!(
            control.request_close(CloseMode::Force).sequence,
            close.sequence
        );
        registry.answer_before_unload(request, false).unwrap();
        assert_eq!(registry.dialogs.pending(), 0);
        assert_eq!(registry.pending_requests(), 1);
        assert!(!registry.native_refs_clear());
        assert_eq!(dropped.load(Ordering::Acquire), 0);
        if abandon {
            registry.abandon_native_refs();
            assert_eq!(close.result(), CloseResult::Pending);
            assert_eq!(registry.dialog_stats().2, 0);
        } else {
            registry.before_close(browser);
            assert_eq!(close.result(), CloseResult::Closed);
            assert_eq!(registry.dialog_stats().2, 1);
        }
        registry.finish_force_close(browser);
        assert_eq!(registry.pending_requests(), 0);
        assert!(registry.native_refs_clear());
        assert_eq!(dropped.load(Ordering::Acquire), 1);
        assert_eq!(registry.dialog_stats().1, 0);
    }
}

#[test]
fn before_unload_post_failure_rolls_back_the_one_shot_reservation() {
    let (registry, _, _, executor) = registry_with_posting(false);
    let id = BrowserId::new(registry.runtime_generation(), 61);
    alive(&registry, id);
    let request = registry
        .dialogs
        .insert_test(id, None, std::time::Instant::now(), Box::new(|_| {}))
        .ok()
        .unwrap();
    let control = RuntimeBrowserControl::new(id, executor.clone(), registry.clone());
    assert_eq!(
        control.submit(BrowserCommand::ResolveBeforeUnload {
            request,
            allow: false
        }),
        Err(EngineError::PostRejected)
    );
    assert!(registry.dialogs.contains(request));
    executor.set_test_post(Arc::new(|_| true));
    control
        .submit(BrowserCommand::ResolveBeforeUnload {
            request,
            allow: false,
        })
        .unwrap();
    registry.answer_before_unload(request, false).unwrap();
    assert_eq!(
        control.submit(BrowserCommand::ResolveBeforeUnload {
            request,
            allow: true
        }),
        Err(EngineError::InvalidRequest)
    );
}

#[test]
fn before_unload_reset_invalidates_replies_without_reviving_terminal_state() {
    let (registry, _) = registry();
    let id = BrowserId::new(registry.runtime_generation(), 62);
    alive(&registry, id);
    registry.note_close_intent(id, CloseMode::Graceful);
    let request = registry
        .dialogs
        .insert_test(
            id,
            close_prompt_cut_in_test(&registry, id),
            std::time::Instant::now(),
            Box::new(|_| {}),
        )
        .ok()
        .unwrap();
    registry.reset_dialogs(id);
    assert!(!registry.dialogs.contains(request));
    assert_eq!(
        registry.answer_before_unload(request, true),
        Err(EngineError::InvalidRequest)
    );
    assert_eq!(registry.snapshot(id).state, SessionState::Alive);
    registry.before_close(id);
    registry.reset_dialogs(id);
    assert_eq!(registry.snapshot(id).state, SessionState::Closed);
}

#[test]
fn before_unload_timeout_and_sweep_post_rejection_default_to_denial() {
    for expired in [false, true] {
        let (registry, _, _, _executor) = registry_with_posting(false);
        let id = BrowserId::new(registry.runtime_generation(), 63);
        alive(&registry, id);
        registry.note_close_intent(id, CloseMode::Graceful);
        let called = Arc::new(AtomicU64::new(0));
        let counter = called.clone();
        let now = if expired {
            std::time::Instant::now() - std::time::Duration::from_secs(12)
        } else {
            std::time::Instant::now()
        };
        let request = registry
            .dialogs
            .insert_test(
                id,
                close_prompt_cut_in_test(&registry, id),
                now,
                Box::new(move |allow| {
                    assert!(!allow);
                    counter.fetch_add(1, Ordering::Relaxed);
                }),
            )
            .ok()
            .unwrap();
        registry.sweep_before_unload(request);
        assert_eq!(called.load(Ordering::Acquire), 1);
        assert_eq!(registry.pending_requests(), 0);
        assert_eq!(registry.snapshot(id).state, SessionState::Alive);
        assert_eq!(registry.dialog_stats().3, u64::from(expired));
    }
}

#[test]
fn navigation_updates_snapshot_and_publishes_outside_the_registry_lock() {
    struct ObservingSink(StdMutex<Weak<UiRegistry>>);
    impl BrowserEventSink for ObservingSink {
        fn publish(&self, event: BrowserEventEnvelope) -> PublishResult {
            let registry = self.0.lock().unwrap().upgrade().unwrap();
            assert!(
                registry.state.try_lock().is_ok(),
                "host callback under registry lock"
            );
            assert_eq!(
                registry.snapshot(event.browser).navigation.title,
                "owned title"
            );
            // Even a dropped ordinary event must leave a resyncable snapshot.
            PublishResult::Rejected
        }
    }
    let events = Arc::new(ObservingSink(StdMutex::new(Weak::new())));
    let sinks = Arc::new(Sinks::default());
    let registry = UiRegistry::new(
        RuntimeGeneration::new(1),
        events.clone(),
        sinks.clone(),
        sinks,
        NativeAudit::new(),
    );
    *events.0.lock().unwrap() = Arc::downgrade(&registry);
    let id = BrowserId::new(registry.runtime_generation(), 45);
    registry.begin_create(id, config()).unwrap();
    registry.navigation_event(id, BrowserEvent::TitleChanged("owned title".into()));
    assert_eq!(registry.snapshot(id).state, SessionState::Creating);
    assert_eq!(registry.snapshot(id).navigation.title, "owned title");
}

#[test]
fn navigation_source_urls_reach_the_common_session_gate() {
    let (registry, sinks) = registry();
    let id = BrowserId::new(registry.runtime_generation(), 47);
    alive(&registry, id);
    for url in ["http://127.0.0.1/a", "http://127.0.0.1/b"] {
        registry.navigation_observation(
            id,
            BrowserEvent::NavigationRequested {
                is_main_frame: true,
                is_redirect: false,
            },
            Some(url.into()),
        );
    }
    let count = sinks.events.lock().unwrap().len();
    registry.navigation_observation(
        id,
        BrowserEvent::LoadFailed {
            is_main_frame: true,
            code: -324,
        },
        Some("http://127.0.0.1/a".into()),
    );
    assert_eq!(sinks.events.lock().unwrap().len(), count);
    assert_eq!(registry.snapshot(id).navigation.last_main_frame_error, None);
    registry.navigation_observation(
        id,
        BrowserEvent::LoadFinished {
            is_main_frame: true,
            http_status_code: 200,
        },
        Some("http://127.0.0.1/b".into()),
    );
    assert_eq!(registry.snapshot(id).navigation.main_http_status, Some(200));
}

#[test]
fn navigation_ignores_foreign_generation_and_terminal_callbacks() {
    let (registry, sinks) = registry();
    let id = BrowserId::new(registry.runtime_generation(), 46);
    let stale = BrowserId::new(RuntimeGeneration::new(999), id.local());
    alive(&registry, id);
    registry.navigation_event(id, BrowserEvent::TitleChanged("current".into()));
    registry.navigation_event(stale, BrowserEvent::TitleChanged("stale".into()));
    assert_eq!(registry.snapshot(id).navigation.title, "current");
    assert_eq!(sinks.events.lock().unwrap().len(), 1);
    registry.before_close(id);
    let before = registry.snapshot(id);
    let count = sinks.events.lock().unwrap().len();
    registry.navigation_event(id, BrowserEvent::AddressChanged("late".into()));
    assert_eq!(registry.snapshot(id), before);
    assert_eq!(sinks.events.lock().unwrap().len(), count);
}
