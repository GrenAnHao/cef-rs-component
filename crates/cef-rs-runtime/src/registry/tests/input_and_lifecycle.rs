use super::*;

#[test]
fn unready_or_terminal_reset_does_not_poison_input_cleanup() {
    let (registry, _, posted, executor) = registry_with_posting(true);
    let browser = BrowserId::new(RuntimeGeneration::new(1), 72);
    registry.begin_create(browser, config()).unwrap();
    assert_eq!(
        registry.submit_command(
            browser,
            &executor,
            BrowserCommand::ResetInput(InputResetReason::FocusLost)
        ),
        Err(EngineError::NotReady)
    );
    let before = registry.input_snapshot(browser).unwrap();
    assert!(!before.cleanup_pending && !before.cleanup_failed);
    assert_eq!(before.last_native_error, None);
    assert_eq!(before.epoch, 1);
    assert!(posted.lock().unwrap().is_empty());
    assert!(!registry.input_cleanup_pending());
    registry
        .lock()
        .browsers
        .get_mut(&browser)
        .unwrap()
        .session
        .after_created();
    let ready = registry.input_snapshot(browser).unwrap();
    assert!(!ready.cleanup_failed && ready.last_native_error.is_none());
    registry
        .lock()
        .browsers
        .get_mut(&browser)
        .unwrap()
        .session
        .closed();
    assert_eq!(
        registry.submit_command(
            browser,
            &executor,
            BrowserCommand::ResetInput(InputResetReason::FocusLost)
        ),
        Err(EngineError::Closed)
    );
    assert!(posted.lock().unwrap().is_empty());
    assert!(!registry.input_cleanup_pending());
}

#[test]
fn input_post_rejection_requests_one_durable_cleanup_slot() {
    use cef_rs_core::input::{InputEvent, InputKind};
    let (registry, _, _, executor) = registry_with_posting(false);
    let browser = BrowserId::new(RuntimeGeneration::new(1), 73);
    alive(&registry, browser);
    let error = registry.submit_command(
        browser,
        &executor,
        BrowserCommand::Input(InputEvent {
            epoch: 1,
            kind: InputKind::Text("hi".into()),
        }),
    );
    assert_eq!(error, Err(EngineError::PostRejected));
    let snapshot = registry.input_snapshot(browser).unwrap();
    assert_eq!(snapshot.admitted, 1);
    assert_eq!(snapshot.rejected, 1);
    assert_eq!(snapshot.inflight, 0);
    assert!(snapshot.cleanup_pending && snapshot.cleanup_failed);
    assert_eq!(snapshot.epoch, 2);
    assert!(registry.input_cleanup_pending());
    assert!(!executor.try_seal_if_idle());
    let posted = Arc::new(StdMutex::new(Vec::<TaskPayload>::new()));
    let captured = posted.clone();
    executor.set_test_post(Arc::new(move |payload| {
        captured.lock().unwrap().push(payload.clone());
        true
    }));
    let first = registry
        .submit_command(
            browser,
            &executor,
            BrowserCommand::ResetInput(InputResetReason::Rejected),
        )
        .unwrap();
    let second = registry
        .submit_command(
            browser,
            &executor,
            BrowserCommand::ResetInput(InputResetReason::FocusLost),
        )
        .unwrap();
    assert_eq!(first, second);
    assert!(
        matches!(posted.lock().unwrap().as_slice(), [TaskPayload::InputReset(id)] if *id == first)
    );
    assert!(registry.input_snapshot(browser).unwrap().cleanup_pending);
}

#[test]
fn full_normal_lane_keeps_input_epoch_for_explicit_host_retry() {
    use cef_rs_core::input::{InputEvent, InputKind};
    let (registry, _, _, executor) = registry_with_posting(true);
    let browser = BrowserId::new(RuntimeGeneration::new(1), 76);
    alive(&registry, browser);
    for _ in 0..cef_rs_core::session::COMMAND_CAPACITY {
        registry
            .submit_command(browser, &executor, BrowserCommand::Back)
            .unwrap();
    }
    assert_eq!(
        registry.submit_command(
            browser,
            &executor,
            BrowserCommand::Input(InputEvent {
                epoch: 1,
                kind: InputKind::Text("z".into()),
            })
        ),
        Err(EngineError::Backpressure)
    );
    let snapshot = registry.input_snapshot(browser).unwrap();
    assert_eq!(snapshot.epoch, 1);
    assert!(!snapshot.cleanup_pending);
    assert_eq!(snapshot.rejected, 1);
}

#[test]
fn checked_out_native_ledger_keeps_admission_counters_and_pressed_snapshot() {
    use cef_rs_core::input::{InputEvent, InputKind};
    let (registry, _, _, executor) = registry_with_posting(true);
    let browser = BrowserId::new(RuntimeGeneration::new(1), 74);
    alive(&registry, browser);
    let mut ledger = {
        let mut state = registry.lock();
        let entry = state.browsers.get_mut(&browser).unwrap();
        let mut ledger = entry.input.take().unwrap();
        ledger.admitted = 2;
        entry.input_shadow = ledger.clone();
        ledger
    };
    assert!(
        registry
            .input_snapshot(browser)
            .unwrap()
            .native_execution_unconfirmed
    );
    registry
        .submit_command(
            browser,
            &executor,
            BrowserCommand::Input(InputEvent {
                epoch: 1,
                kind: InputKind::Text("a".into()),
            }),
        )
        .unwrap();
    assert_eq!(registry.input_snapshot(browser).unwrap().admitted, 3);
    // The same production restore merges concurrently accepted counters.
    let mut state = registry.lock();
    let entry = state.browsers.get_mut(&browser).unwrap();
    ledger.executed = 1;
    entry.restore_input(ledger);
    drop(state);
    let snapshot = registry.input_snapshot(browser).unwrap();
    assert_eq!((snapshot.admitted, snapshot.executed), (3, 1));
    assert!(!snapshot.native_execution_unconfirmed);
    assert_eq!(snapshot.inflight, 1);
}

#[test]
fn cleanup_cutpoint_waits_for_legacy_click_and_new_input() {
    use cef_rs_core::input::{InputEvent, InputKind};
    let (registry, _, _, executor) = registry_with_posting(true);
    let browser = BrowserId::new(RuntimeGeneration::new(1), 77);
    alive(&registry, browser);
    registry
        .submit_command(
            browser,
            &executor,
            BrowserCommand::MouseClick(MouseClick {
                x: 1,
                y: 2,
                modifiers: Default::default(),
                click_count: std::num::NonZeroU8::new(1).unwrap(),
            }),
        )
        .unwrap();
    registry
        .submit_command(
            browser,
            &executor,
            BrowserCommand::Input(InputEvent {
                epoch: 1,
                kind: InputKind::Text("x".into()),
            }),
        )
        .unwrap();
    let reset = registry
        .submit_command(
            browser,
            &executor,
            BrowserCommand::ResetInput(InputResetReason::FocusLost),
        )
        .unwrap();
    registry.run_input_reset(reset);
    let state = registry.lock();
    let entry = &state.browsers[&browser];
    assert!(entry.input_reset_ready);
    assert_eq!(entry.input_outstanding.len(), 2);
    assert!(entry.session.input_reset_pending());
    assert!(!entry.input_shadow.cleanup_failed);
    drop(state);
    assert_eq!(
        registry.submit_command(
            browser,
            &executor,
            BrowserCommand::MouseClick(MouseClick {
                x: 1,
                y: 2,
                modifiers: Default::default(),
                click_count: std::num::NonZeroU8::new(1).unwrap(),
            })
        ),
        Err(EngineError::Closing)
    );
    assert_eq!(
        registry.submit_command(browser, &executor, BrowserCommand::SetFocus(true)),
        Err(EngineError::Closing)
    );
    assert_eq!(registry.input_snapshot(browser).unwrap().rejected, 2);
}

#[test]
fn out_of_order_input_task_waits_for_earlier_native_execution() {
    use cef_rs_core::input::{InputEvent, InputKind};
    let (registry, _, posted, executor) = registry_with_posting(true);
    let browser = BrowserId::new(RuntimeGeneration::new(1), 75);
    alive(&registry, browser);
    for _ in 0..2 {
        registry
            .submit_command(
                browser,
                &executor,
                BrowserCommand::Input(InputEvent {
                    epoch: 1,
                    kind: InputKind::Text("x".into()),
                }),
            )
            .unwrap();
    }
    let second = match &posted.lock().unwrap()[1] {
        TaskPayload::Command(command) => command.clone(),
        _ => unreachable!(),
    };
    registry.run_command(second.clone());
    registry.run_command(second);
    let state = registry.lock();
    let entry = &state.browsers[&browser];
    assert_eq!(entry.input_deferred.len(), 1);
    assert_eq!(entry.input_outstanding.len(), 2);
    assert_eq!(entry.session.pending_commands(), 2);
}

#[test]
fn force_upgrades_a_graceful_close_intent() {
    let (registry, _, _, _executor) = registry_with_posting(true);
    let id = BrowserId::new(RuntimeGeneration::new(1), 10);
    alive(&registry, id);
    registry.note_close_intent(id, CloseMode::Graceful);
    assert_eq!(
        registry.lock().browsers[&id].close_mode,
        Some(CloseMode::Graceful)
    );
    registry.note_close_intent(id, CloseMode::Force);
    assert_eq!(
        registry.lock().browsers[&id].close_mode,
        Some(CloseMode::Force),
        "a host Force escalation must not be discarded by the first intent"
    );
}

#[test]
fn deferred_close_is_not_consumed_by_close_sent() {
    let (registry, _, posted, _executor) = registry_with_posting(true);
    let id = BrowserId::new(RuntimeGeneration::new(1), 11);
    alive(&registry, id);
    registry.note_close_intent(id, CloseMode::Graceful);
    registry.set_close_deferred(id, true).unwrap();
    // The queued close task observes the deferred flag and must keep the
    // tombstone without consuming close_sent.
    registry.close_now(id, CloseMode::Graceful);
    {
        let state = registry.lock();
        let entry = &state.browsers[&id];
        assert!(entry.close_deferred);
        assert!(!entry.close_sent);
        assert_eq!(entry.session.snapshot().state, SessionState::Closing);
    }
    assert_eq!(registry.open_browsers(), vec![id]);
    registry.set_close_deferred(id, false).unwrap();
    assert_eq!(posted.lock().unwrap().len(), 1);
    assert!(matches!(
        posted.lock().unwrap().first(),
        Some(TaskPayload::Close { .. })
    ));
    registry.set_close_deferred(id, false).unwrap();
    assert_eq!(
        posted.lock().unwrap().len(),
        1,
        "clearing the deferral must schedule one release, not one per call"
    );
    assert!(!registry.lock().browsers[&id].close_deferred);
}

#[test]
fn pending_request_is_cancelled_once_outside_the_lock() {
    let (registry, _, _, _executor) = registry_with_posting(true);
    let id = BrowserId::new(RuntimeGeneration::new(1), 12);
    alive(&registry, id);
    let cancelled = Arc::new(AtomicU64::new(0));
    let callback = cancelled.clone();
    let request = registry
        .inject_request(id, move || {
            callback.fetch_add(1, Ordering::AcqRel);
        })
        .unwrap();
    assert_eq!(request.browser, id);
    assert_eq!(registry.pending_requests(), 1);
    registry.set_draining();
    assert!(matches!(
        registry.inject_request(id, || {}),
        Err(EngineError::Closing)
    ));
    assert_eq!(registry.cancelled_requests(), 0);
    registry.cancel_all_requests(true);
    assert_eq!(cancelled.load(Ordering::Acquire), 1);
    assert_eq!(registry.pending_requests(), 0);
    assert_eq!(registry.cancelled_requests(), 1);
    registry.cancel_all_requests(true);
    assert_eq!(
        cancelled.load(Ordering::Acquire),
        1,
        "a drained continuation must not be cancelled twice"
    );
}

#[test]
fn rejected_drain_post_keeps_requests_pending() {
    let (registry, _, _, _executor) = registry_with_posting(false);
    let id = BrowserId::new(RuntimeGeneration::new(1), 13);
    alive(&registry, id);
    registry.inject_request(id, || {}).unwrap();
    registry.set_draining();
    assert_eq!(
        registry.post_drain_requests().unwrap_err(),
        EngineError::PostRejected
    );
    assert_eq!(registry.pending_requests(), 1);
    assert_eq!(registry.cancelled_requests(), 0);
}

#[test]
fn before_close_cancels_only_its_browser_requests_once() {
    let (registry, _, _, _executor) = registry_with_posting(true);
    let first = BrowserId::new(RuntimeGeneration::new(1), 14);
    let second = BrowserId::new(RuntimeGeneration::new(1), 15);
    alive(&registry, first);
    alive(&registry, second);
    registry.inject_request(first, || {}).unwrap();
    registry.inject_request(second, || {}).unwrap();
    registry.before_close(first);
    assert_eq!(registry.pending_requests(), 1);
    assert_eq!(registry.cancelled_requests(), 1);
    registry.before_close(first);
    assert_eq!(registry.pending_requests(), 1);
    assert_eq!(registry.cancelled_requests(), 1);
    registry.before_close(second);
    assert_eq!(registry.pending_requests(), 0);
    assert_eq!(registry.cancelled_requests(), 2);
}

#[test]
fn two_browsers_one_closed_is_not_ready() {
    let (registry, _, _, _executor) = registry_with_posting(true);
    let first = BrowserId::new(RuntimeGeneration::new(1), 16);
    let second = BrowserId::new(RuntimeGeneration::new(1), 17);
    alive(&registry, first);
    alive(&registry, second);
    let now = std::time::Instant::now();
    let mut barrier = cef_rs_core::runtime::ShutdownBarrier::new(
        cef_rs_core::contracts::InitializeOutcome::Accepted,
    );
    barrier
        .request(now + std::time::Duration::from_secs(1))
        .unwrap();
    registry.note_close_intent(first, CloseMode::Force);
    registry.before_close(first);
    let observed = barrier.observe(&registry.snapshots(), 0, registry.pending_requests(), now);
    assert!(matches!(
        observed,
        cef_rs_core::runtime::ShutdownDecision::Draining { ref open_browsers, .. }
            if open_browsers == &[second]
    ));
    assert!(!barrier.may_finish());
    registry.before_close(second);
    assert_eq!(
        barrier.observe(&registry.snapshots(), 0, registry.pending_requests(), now),
        cef_rs_core::runtime::ShutdownDecision::Ready
    );
    assert!(barrier.may_finish());
}

#[test]
fn creating_instance_keeps_the_barrier_until_terminal() {
    let (registry, _, _, _executor) = registry_with_posting(true);
    let id = BrowserId::new(RuntimeGeneration::new(1), 18);
    registry.begin_create(id, config()).unwrap();
    let now = std::time::Instant::now();
    let mut barrier = cef_rs_core::runtime::ShutdownBarrier::new(
        cef_rs_core::contracts::InitializeOutcome::Accepted,
    );
    barrier
        .request(now + std::time::Duration::from_secs(1))
        .unwrap();
    registry.note_close_intent(id, CloseMode::Force);
    assert_eq!(registry.snapshot(id).state, SessionState::Creating);
    assert!(matches!(
        barrier.observe(&registry.snapshots(), 0, 0, now),
        cef_rs_core::runtime::ShutdownDecision::Draining { ref open_browsers, .. }
            if open_browsers == &[id]
    ));
    assert!(!barrier.may_finish());
    // The queued Create rejects itself during drainage; the tombstone is
    // terminal only then, never merely because close was requested.
    registry.reject_create(id, EngineError::Closing);
    assert_eq!(
        barrier.observe(&registry.snapshots(), 0, 0, now),
        cef_rs_core::runtime::ShutdownDecision::Ready
    );
}

#[test]
fn close_post_failure_does_not_make_the_instance_terminal() {
    let (registry, _, _, _executor) = registry_with_posting(false);
    let id = BrowserId::new(RuntimeGeneration::new(1), 19);
    alive(&registry, id);
    registry.close_browser(id, CloseMode::Graceful);
    assert_eq!(registry.snapshot(id).state, SessionState::Closing);
    assert!(!registry.all_terminal());
    assert_eq!(registry.open_browsers(), vec![id]);
    let now = std::time::Instant::now();
    let mut barrier = cef_rs_core::runtime::ShutdownBarrier::new(
        cef_rs_core::contracts::InitializeOutcome::Accepted,
    );
    barrier
        .request(now + std::time::Duration::from_secs(1))
        .unwrap();
    assert!(matches!(
        barrier.observe(&registry.snapshots(), 0, 0, now),
        cef_rs_core::runtime::ShutdownDecision::Draining { .. }
    ));
    assert!(!barrier.may_finish());
}

#[test]
fn closing_an_unissued_creation_is_terminal() {
    let (registry, _, _, _executor) = registry_with_posting(true);
    let id = BrowserId::new(RuntimeGeneration::new(1), 29);
    registry.begin_create(id, config()).unwrap();
    registry.close_now(id, CloseMode::Force);
    // No native browser was ever issued, so there is nothing to wait for:
    // the instance must reach a terminal state, not stay Closing forever.
    assert_eq!(registry.snapshot(id).state, SessionState::CreateFailed);
    assert!(registry.all_terminal());
    assert_eq!(registry.open_browsers(), Vec::<BrowserId>::new());
}

#[test]
fn before_close_stays_closing_until_callbacks_return() {
    let (registry, sinks) = registry();
    let id = BrowserId::new(RuntimeGeneration::new(1), 30);
    alive(&registry, id);
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    registry
        .inject_request(id, move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        })
        .unwrap();
    let worker_registry = registry.clone();
    let worker = std::thread::spawn(move || worker_registry.before_close(id));
    started_rx.recv().unwrap();
    // The cancel callback is deliberately still running. The instance must
    // not be reported terminal, and the native-reference predicate must not
    // claim cleanup finished.
    assert_eq!(registry.snapshot(id).state, SessionState::Closing);
    assert!(!registry.native_refs_clear());
    let now = std::time::Instant::now();
    let mut barrier = cef_rs_core::runtime::ShutdownBarrier::new(
        cef_rs_core::contracts::InitializeOutcome::Accepted,
    );
    barrier
        .request(now + std::time::Duration::from_secs(1))
        .unwrap();
    assert!(matches!(
        barrier.observe(&registry.snapshots(), 0, 0, now),
        cef_rs_core::runtime::ShutdownDecision::Draining { .. }
    ));
    assert!(!barrier.may_finish());
    // A duplicate notification while cleanup is pinned must be ignored.
    registry.before_close(id);
    release_tx.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(registry.snapshot(id).state, SessionState::Closed);
    assert!(registry.native_refs_clear());
    assert_eq!(registry.pending_requests(), 0);
    assert_eq!(registry.cancelled_requests(), 1);
    assert_eq!(
        sinks
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| **event == BrowserEvent::Closed)
            .count(),
        1
    );
    assert_eq!(
        barrier.observe(&registry.snapshots(), 0, 0, now),
        cef_rs_core::runtime::ShutdownDecision::Ready
    );
}

#[test]
fn repeated_before_close_reports_one_closed_event() {
    let (registry, sinks) = registry();
    let id = BrowserId::new(RuntimeGeneration::new(1), 20);
    alive(&registry, id);
    registry.before_close(id);
    registry.before_close(id);
    assert_eq!(registry.snapshot(id).state, SessionState::Closed);
    let events = sinks.events.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| **event == BrowserEvent::Closed)
            .count(),
        1
    );
}

#[test]
fn repeated_close_posts_one_graceful_task_and_one_force_upgrade() {
    let (registry, _, posted, _executor) = registry_with_posting(true);
    let id = BrowserId::new(RuntimeGeneration::new(1), 27);
    alive(&registry, id);
    registry.close_browser(id, CloseMode::Graceful);
    registry.close_browser(id, CloseMode::Graceful);
    assert_eq!(
        posted.lock().unwrap().len(),
        1,
        "a repeated graceful close must not schedule duplicate work"
    );
    // A host Force escalation must reach the instance exactly once.
    registry.close_browser(id, CloseMode::Force);
    registry.close_browser(id, CloseMode::Force);
    let tasks = posted.lock().unwrap();
    assert_eq!(tasks.len(), 2);
    assert!(matches!(
        tasks[0],
        TaskPayload::Close {
            mode: CloseMode::Graceful,
            ..
        }
    ));
    assert!(matches!(
        tasks[1],
        TaskPayload::Close {
            mode: CloseMode::Force,
            ..
        }
    ));
    drop(tasks);
    let entry = &registry.lock().browsers[&id];
    assert_eq!(entry.close_mode, Some(CloseMode::Force));
    assert_eq!(entry.close_posted, Some(CloseMode::Force));
}

#[test]
fn double_close_delivers_one_closed_event() {
    let (registry, sinks) = registry();
    let id = BrowserId::new(RuntimeGeneration::new(1), 28);
    alive(&registry, id);
    // A second close intent after the first must be idempotent; the
    // terminal callback remains the only Closed source.
    registry.note_close_intent(id, CloseMode::Graceful);
    registry.note_close_intent(id, CloseMode::Graceful);
    registry.before_close(id);
    registry.before_close(id);
    let events = sinks.events.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| **event == BrowserEvent::Closed)
            .count(),
        1
    );
    assert_eq!(registry.open_browsers(), Vec::<BrowserId>::new());
}

#[test]
fn pending_requests_keep_the_barrier_from_ready_after_all_browsers_close() {
    let (registry, _, _, _executor) = registry_with_posting(true);
    let id = BrowserId::new(RuntimeGeneration::new(1), 23);
    alive(&registry, id);
    registry.inject_request(id, || {}).unwrap();
    registry.note_close_intent(id, CloseMode::Graceful);
    registry.before_close(id);
    // OnBeforeClose terminates that browser's continuation only; an
    // unrelated pending request must still block the ready decision.
    let other = BrowserId::new(RuntimeGeneration::new(1), 24);
    assert_eq!(registry.pending_requests(), 0);
    alive(&registry, other);
    registry.inject_request(other, || {}).unwrap();
    registry.before_close(other);
    assert_eq!(registry.pending_requests(), 0);
    let now = std::time::Instant::now();
    let mut barrier = cef_rs_core::runtime::ShutdownBarrier::new(
        cef_rs_core::contracts::InitializeOutcome::Accepted,
    );
    barrier
        .request(now + std::time::Duration::from_secs(1))
        .unwrap();
    assert_eq!(
        barrier.observe(&registry.snapshots(), 0, 1, now),
        cef_rs_core::runtime::ShutdownDecision::Draining {
            open_browsers: vec![],
            pending_tasks: 0,
            pending_requests: 1,
        }
    );
    assert!(!barrier.may_finish());
    assert_eq!(
        barrier.observe(&registry.snapshots(), 0, 0, now),
        cef_rs_core::runtime::ShutdownDecision::Ready
    );
}

#[test]
fn drain_request_scheduling_uses_the_private_payload() {
    let (registry, _, posted, _executor) = registry_with_posting(true);
    let id = BrowserId::new(RuntimeGeneration::new(1), 25);
    alive(&registry, id);
    registry.inject_request(id, || {}).unwrap();
    registry.set_draining();
    registry.post_drain_requests().unwrap();
    assert!(matches!(
        posted.lock().unwrap().as_slice(),
        [TaskPayload::DrainRequests]
    ));
    assert_eq!(
        registry.pending_requests(),
        1,
        "scheduling alone must not pretend the continuation was cancelled"
    );
}

#[test]
fn deferred_close_cannot_be_set_after_close_was_already_dispatched() {
    let (registry, _, _, _executor) = registry_with_posting(true);
    let id = BrowserId::new(RuntimeGeneration::new(1), 26);
    registry.begin_create(id, config()).unwrap();
    // No native browser was issued, so this close retires the tombstone and
    // consumes close_sent. A later deferral would silently undo the intent.
    registry.close_now(id, CloseMode::Force);
    assert!(registry.lock().browsers[&id].close_sent);
    assert_eq!(
        registry.set_close_deferred(id, true).unwrap_err(),
        EngineError::Closing
    );
    assert!(registry.lock().browsers[&id].close_deferred == false);
}

#[test]
fn native_refs_are_clear_after_terminal_instances() {
    let (registry, _, _, _executor) = registry_with_posting(true);
    let closed = BrowserId::new(RuntimeGeneration::new(1), 21);
    alive(&registry, closed);
    registry.before_close(closed);
    let failed = BrowserId::new(RuntimeGeneration::new(1), 22);
    registry.begin_create(failed, config()).unwrap();
    registry.reject_create(failed, EngineError::Closing);
    assert!(registry.all_terminal());
    assert!(registry.native_refs_clear());
}

#[test]
fn acceptance_is_not_alive_and_failure_is_terminal() {
    let (registry, sinks) = registry();
    let id = BrowserId::new(RuntimeGeneration::new(1), 1);
    registry.begin_create(id, config()).unwrap();
    assert_eq!(registry.snapshot(id).state, SessionState::Creating);
    assert!(!registry.snapshot(id).is_ready());
    registry.reject_create(id, EngineError::PostRejected);
    assert_eq!(registry.snapshot(id).state, SessionState::CreateFailed);
    assert!(registry.all_terminal());
    assert_eq!(
        sinks.events.lock().unwrap().last(),
        Some(&BrowserEvent::CreateFailed(EngineError::PostRejected))
    );
}

#[test]
fn close_intent_keeps_creating_instance_inside_the_barrier() {
    let (registry, _) = registry();
    let id = BrowserId::new(RuntimeGeneration::new(1), 2);
    registry.begin_create(id, config()).unwrap();
    assert!(!registry.all_terminal());
    assert_eq!(registry.open_browsers(), vec![id]);
    registry.note_close_intent(id, CloseMode::Force);
    // Still Creating: the queued Create rejects itself during drainage and
    // a native OnAfterCreated would observe the close intent.
    assert_eq!(registry.snapshot(id).state, SessionState::Creating);
    assert!(!registry.snapshot(id).creation_accepted);
    registry.before_close(id);
    assert_eq!(registry.snapshot(id).state, SessionState::Closed);
    assert!(registry.all_terminal());
}

#[test]
fn policy_denials_coalesce_and_never_publish_after_closed() {
    let (registry, sinks, posted, _executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 59);
    alive(&registry, id);
    for _ in 0..1000 {
        registry.note_policy_denial(id, PolicyAction::Resource);
    }
    assert_eq!(posted.lock().unwrap().len(), 1);
    registry.before_close(id);
    let count = sinks.events.lock().unwrap().len();
    registry.flush_policy_events(id);
    assert_eq!(sinks.events.lock().unwrap().len(), count);
    assert!(
        !sinks
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, BrowserEvent::PolicyDenied { .. }))
    );
}
