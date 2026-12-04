use super::*;

#[derive(Default)]
struct CommandRecorder(Vec<CommandEnvelope>);
impl BrowserEngine for CommandRecorder {
    fn execute(&mut self, command: CommandEnvelope) -> Result<(), EngineError> {
        self.0.push(command);
        Ok(())
    }
}

#[test]
fn command_capacity_consumption_and_close_use_the_real_control_path() {
    let (registry, _, posted, executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 40);
    alive(&registry, id);
    assert!(registry.snapshot(id).is_ready());
    assert_eq!(registry.frame_count(), 0, "Ready does not wait for a frame");
    let control = RuntimeBrowserControl::new(id, executor, registry.clone());
    for expected in 1..=256 {
        assert_eq!(
            control.submit(BrowserCommand::Reload).unwrap().sequence,
            expected
        );
    }
    assert_eq!(
        control.submit(BrowserCommand::Reload),
        Err(EngineError::Backpressure)
    );
    let first = match posted.lock().unwrap()[0].clone() {
        TaskPayload::Command(envelope) => envelope,
        _ => panic!("not a command"),
    };
    let mut engine = CommandRecorder::default();
    registry
        .take_command(first)
        .unwrap()
        .0
        .execute(&mut engine)
        .unwrap();
    assert_eq!(
        control
            .submit(BrowserCommand::StopLoading)
            .unwrap()
            .sequence,
        257
    );
    control.request_close(CloseMode::Force);
    assert_eq!(
        control.submit(BrowserCommand::Back),
        Err(EngineError::Closing)
    );
    let tasks = posted.lock().unwrap().clone();
    assert_eq!(tasks.len(), 258);
    assert!(matches!(tasks.last(), Some(TaskPayload::Close { .. })));
    for task in tasks.into_iter().skip(1) {
        if let TaskPayload::Command(envelope) = task {
            // Closing must not silently discard previously accepted work.
            let command = registry.take_command(envelope).unwrap().0;
            assert!(registry.state.try_lock().is_ok());
            command.execute(&mut engine).unwrap();
        }
    }
    assert_eq!(engine.0.len(), 257);
    assert_eq!(registry.lock().browsers[&id].session.pending_commands(), 0);
}

#[test]
fn command_post_rejection_returns_the_reserved_capacity() {
    let (registry, _, _, executor) = registry_with_posting(false);
    let id = BrowserId::new(registry.runtime_generation(), 41);
    alive(&registry, id);
    let control = RuntimeBrowserControl::new(id, executor.clone(), registry.clone());
    assert_eq!(
        control.submit(BrowserCommand::Reload),
        Err(EngineError::PostRejected)
    );
    assert_eq!(registry.lock().browsers[&id].session.pending_commands(), 0);
    executor.set_test_post(Arc::new(|_| true));
    assert_eq!(control.submit(BrowserCommand::Reload).unwrap().sequence, 2);
    for _ in 1..256 {
        control.submit(BrowserCommand::Reload).unwrap();
    }
    assert_eq!(
        control.submit(BrowserCommand::Reload),
        Err(EngineError::Backpressure)
    );
    assert_eq!(
        registry.lock().browsers[&id].session.pending_commands(),
        256
    );
}

#[test]
fn concurrent_command_sequence_matches_native_post_order() {
    let (registry, _, posted, executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 42);
    alive(&registry, id);
    let control = RuntimeBrowserControl::new(id, executor, registry);
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let control = control.clone();
            std::thread::spawn(move || {
                for _ in 0..64 {
                    control.submit(BrowserCommand::Reload).unwrap();
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    let sequences: Vec<_> = posted
        .lock()
        .unwrap()
        .iter()
        .map(|task| match task {
            TaskPayload::Command(envelope) => envelope.id.sequence,
            _ => panic!("unexpected task"),
        })
        .collect();
    assert_eq!(sequences, (1..=256).collect::<Vec<_>>());
}

#[test]
fn close_cutpoint_cannot_overtake_an_inflight_command_post() {
    let (registry, _, posted, executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 43);
    alive(&registry, id);
    let control = RuntimeBrowserControl::new(id, executor.clone(), registry);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = StdMutex::new(release_rx);
    let observed = posted.clone();
    executor.set_test_post(Arc::new(move |payload| {
        if matches!(payload, TaskPayload::Command(_)) {
            entered_tx.send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
        }
        observed.lock().unwrap().push(payload.clone());
        true
    }));
    let sender = control.clone();
    let submit = std::thread::spawn(move || sender.submit(BrowserCommand::Reload));
    entered_rx.recv().unwrap();
    let closer = control.clone();
    let close = std::thread::spawn(move || closer.request_close(CloseMode::Graceful));
    release_tx.send(()).unwrap();
    submit.join().unwrap().unwrap();
    close.join().unwrap();
    let tasks = posted.lock().unwrap();
    assert!(matches!(
        tasks.as_slice(),
        [TaskPayload::Command(_), TaskPayload::Close { .. }]
    ));
    drop(tasks);
    assert_eq!(
        control.submit(BrowserCommand::Forward),
        Err(EngineError::Closing)
    );
}

#[test]
fn stale_generation_with_same_local_cannot_mutate_or_consume_the_instance() {
    let (registry, sinks, _, executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 44);
    let stale = BrowserId::new(RuntimeGeneration::new(999), id.local());
    alive(&registry, id);
    let foreign = RuntimeBrowserControl::new(stale, executor.clone(), registry.clone());
    assert_eq!(
        foreign.submit(BrowserCommand::Reload),
        Err(EngineError::WrongRuntime)
    );
    assert_eq!(
        registry.begin_create(stale, config()),
        Err(CreateError::WrongRuntime)
    );
    registry.note_close_intent(stale, CloseMode::Force);
    registry.before_close(stale);
    registry.reject_create(stale, EngineError::PostRejected);
    assert!(registry.snapshot(id).is_ready());
    assert_eq!(registry.snapshot(stale).browser, stale);
    assert_eq!(registry.snapshot(stale).state, SessionState::CreateFailed);
    assert!(sinks.events.lock().unwrap().is_empty());
    let control = RuntimeBrowserControl::new(id, executor, registry.clone());
    let command = control.submit(BrowserCommand::Reload).unwrap();
    let foreign = CommandEnvelope {
        id: CommandId {
            browser: stale,
            sequence: command.sequence,
        },
        command: BrowserCommand::Back,
    };
    assert!(registry.take_command(foreign).is_none());
    assert_eq!(registry.lock().browsers[&id].session.pending_commands(), 1);
    assert!(
        registry
            .take_command(CommandEnvelope {
                id: command,
                command: BrowserCommand::Reload,
            })
            .is_some()
    );
}

#[test]
fn capture_failure_is_not_published_after_abandon_closed_the_same_source() {
    let (registry, sinks) = registry();
    let id = BrowserId::new(RuntimeGeneration::new(1), 91);
    registry.begin_create(id, config()).unwrap();
    registry
        .lock()
        .browsers
        .get_mut(&id)
        .unwrap()
        .session
        .after_created();
    let error = EngineError::Capture {
        kind: cef_rs_core::ports::CaptureFailureKind::Map,
        code: Some(-17),
    };
    registry.capture_failed(id, error.clone());
    assert_eq!(sinks.events.lock().unwrap().len(), 1);
    registry.note_close_intent(id, CloseMode::Force);
    registry.abandon_native_refs();
    registry.capture_failed(id, error);
    assert_eq!(sinks.events.lock().unwrap().len(), 1);
}

#[test]
fn backend_is_only_observed_after_a_real_frame() {
    let (registry, _) = registry();
    assert_eq!(registry.observed_backend(), None);
    registry.note_software_frame();
    assert_eq!(
        registry.observed_backend(),
        Some(RenderPreference::SoftwareRequired)
    );
    assert_eq!(registry.frame_count(), 1);
}

#[test]
fn view_attachment_claims_once_per_browser_and_reuses_the_runtime_source() {
    let (registry, _, _, _executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 61);
    alive(&registry, id);
    let (source, mode) = registry.claim_view_attachment(id).unwrap();
    assert_eq!(mode, BrowserSurfaceMode::Offscreen);
    assert!(Arc::ptr_eq(&source, &registry.frame_source(id).unwrap()));
    assert!(matches!(
        registry.claim_view_attachment(id),
        Err(AttachmentError::AlreadyAttached)
    ));
    // The claim is sticky even though the first token was dropped unused.
    drop(source);
    assert!(matches!(
        registry.claim_view_attachment(id),
        Err(AttachmentError::AlreadyAttached)
    ));

    // An already-accepted but not yet Alive Browser can be attached; this
    // path only reads the existing entry and never creates anything.
    let creating = BrowserId::new(registry.runtime_generation(), 62);
    registry.begin_create(creating, config()).unwrap();
    assert_eq!(registry.snapshot(creating).state, SessionState::Creating);
    let (creating_source, _) = registry.claim_view_attachment(creating).unwrap();
    assert!(Arc::ptr_eq(
        &creating_source,
        &registry.frame_source(creating).unwrap()
    ));
    assert!(matches!(
        registry.claim_view_attachment(creating),
        Err(AttachmentError::AlreadyAttached)
    ));

    // Merely reading the authoritative endpoint (the existing public
    // `frame_source`) is not a claim and clones no second source: the
    // Browser is still attachable exactly once and gets that same Arc.
    let read_only = BrowserId::new(registry.runtime_generation(), 70);
    alive(&registry, read_only);
    let first_read = registry.frame_source(read_only).unwrap();
    let second_read = registry.frame_source(read_only).unwrap();
    assert!(Arc::ptr_eq(&first_read, &second_read));
    let (claimed, _) = registry.claim_view_attachment(read_only).unwrap();
    assert!(Arc::ptr_eq(&claimed, &first_read));
    assert!(matches!(
        registry.claim_view_attachment(read_only),
        Err(AttachmentError::AlreadyAttached)
    ));
}

#[test]
fn view_attachment_rejects_foreign_draining_and_terminal_ids_without_consuming_local() {
    let (registry, _, _, _executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 63);
    alive(&registry, id);
    let foreign = BrowserId::new(RuntimeGeneration::new(999), id.local());
    assert!(matches!(
        registry.claim_view_attachment(foreign),
        Err(AttachmentError::Engine(EngineError::WrongRuntime))
    ));
    // The failed foreign claim must not occupy the local identity.
    assert!(registry.claim_view_attachment(id).is_ok());

    let absent = BrowserId::new(registry.runtime_generation(), 64);
    assert!(matches!(
        registry.claim_view_attachment(absent),
        Err(AttachmentError::Engine(EngineError::Closed))
    ));

    // A terminal create and an OnBeforeClose-closed source are both refused.
    let failed = BrowserId::new(registry.runtime_generation(), 65);
    registry.begin_create(failed, config()).unwrap();
    registry.reject_create(failed, EngineError::PostRejected);
    assert!(matches!(
        registry.claim_view_attachment(failed),
        Err(AttachmentError::Engine(EngineError::Closed))
    ));
    let closed = BrowserId::new(registry.runtime_generation(), 66);
    alive(&registry, closed);
    registry.before_close(closed);
    assert!(matches!(
        registry.claim_view_attachment(closed),
        Err(AttachmentError::Engine(EngineError::Closed))
    ));
    // A sealed frame source is refused even while the session state is not
    // yet terminal: the claim never hands out a permanently closed source.
    let sealed = BrowserId::new(registry.runtime_generation(), 69);
    alive(&registry, sealed);
    // Dropping the returned ticket is fine; the store itself stays the
    // same permanently closed instance.
    let sealed_store = registry.lock().browsers[&sealed].store.clone();
    let _ = sealed_store.close();
    assert!(matches!(
        registry.claim_view_attachment(sealed),
        Err(AttachmentError::Engine(EngineError::Closed))
    ));

    // Drainage is checked in the same state lock as the claim.
    let draining = BrowserId::new(registry.runtime_generation(), 67);
    alive(&registry, draining);
    registry.set_draining();
    assert!(matches!(
        registry.claim_view_attachment(draining),
        Err(AttachmentError::Engine(EngineError::Closing))
    ));
}

#[test]
fn dropping_an_unused_attachment_requests_one_graceful_close_on_the_original_handle() {
    let (registry, _, posted, executor) = registry_with_posting(true);
    let id = BrowserId::new(registry.runtime_generation(), 68);
    alive(&registry, id);
    let control = RuntimeBrowserControl::new(id, executor, registry.clone());
    let handle = BrowserHandle::new(control);
    let (source, mode) = registry.claim_view_attachment(id).unwrap();
    assert_eq!(mode, BrowserSurfaceMode::Offscreen);
    let attachment = BrowserAttachment::new(id, handle.clone(), source).with_surface_mode(mode);
    assert_eq!(attachment.browser(), id);
    assert_eq!(attachment.handle().snapshot().browser, id);
    assert!(Arc::ptr_eq(
        attachment.frame_source(),
        &registry.frame_source(id).unwrap()
    ));
    drop(attachment);
    // Drop is pure data: it submits one ordinary Graceful close and never
    // pumps, shuts down or touches a native object itself.
    let closes: Vec<_> = posted
        .lock()
        .unwrap()
        .iter()
        .filter(|task| matches!(task, TaskPayload::Close { .. }))
        .cloned()
        .collect();
    assert!(matches!(closes.as_slice(), [TaskPayload::Close {
        browser, mode: CloseMode::Graceful, ticket: Some(ticket),
    }] if *browser == id && ticket.browser == id && ticket.sequence > 0 && ticket.result() == CloseResult::Pending));
    assert_eq!(
        registry.lock().browsers[&id].close_mode,
        Some(CloseMode::Graceful)
    );
    assert_eq!(registry.snapshot(id).state, SessionState::Closing);
}
