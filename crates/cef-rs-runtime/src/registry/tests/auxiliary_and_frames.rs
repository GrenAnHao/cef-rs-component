use super::*;

#[test]
fn auxiliary_created_supplement_never_retries_a_refused_close_post() {
    let (r, _, _, executor) = registry_with_posting(false);
    let owner = BrowserId::new(RuntimeGeneration::new(1), 78);
    alive(&r, owner);
    r.devtools
        .configure(std::num::NonZeroUsize::new(1).unwrap())
        .unwrap();
    let id = r.devtools.reserve(owner, 1, 101).unwrap();
    r.devtools.issued(id).unwrap();
    r.devtools.created(id, 201).unwrap();
    r.devtools.native_adopted(id, 201).unwrap();
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = attempts.clone();
    executor.set_test_post(Arc::new(move |payload| {
        if matches!(payload, TaskPayload::AuxiliaryClose(_)) {
            seen.fetch_add(1, Ordering::AcqRel);
        }
        false
    }));
    r.note_close_intent(owner, CloseMode::Force);
    assert_eq!(attempts.load(Ordering::Acquire), 1);
    assert_eq!(r.devtools.close_post_failures(), 1);
    r.schedule_auxiliary_close(id);
    r.set_draining();
    assert_eq!(attempts.load(Ordering::Acquire), 1);
    assert_eq!(r.pending_requests(), 1);
    r.devtools.retry_close(id).unwrap();
    r.schedule_auxiliary_close(id);
    assert_eq!(attempts.load(Ordering::Acquire), 2);
    assert_eq!(r.devtools.close_post_failures(), 2);
    assert_eq!(r.pending_requests(), 1);
}

#[test]
fn auxiliary_close_post_is_outside_parent_lifecycle_lock_and_coalesced() {
    let (r, _, _, executor) = registry_with_posting(true);
    let owner = BrowserId::new(RuntimeGeneration::new(1), 77);
    alive(&r, owner);
    r.devtools
        .configure(std::num::NonZeroUsize::new(1).unwrap())
        .unwrap();
    let id = r.devtools.reserve(owner, 1, 101).unwrap();
    r.devtools.issued(id).unwrap();
    r.devtools.created(id, 201).unwrap();
    r.devtools.native_adopted(id, 201).unwrap();
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let output = seen.clone();
    let weak = Arc::downgrade(&r);
    executor.set_test_post(Arc::new(move |payload| {
        let r = weak.upgrade().unwrap();
        assert!(r.state.try_lock().is_ok());
        assert_eq!(r.devtools.pending(), 1);
        if let TaskPayload::AuxiliaryClose(ticket) = payload {
            output.lock().unwrap().push(*ticket);
        }
        true
    }));
    r.note_close_intent(owner, CloseMode::Force);
    assert_eq!(r.snapshot(owner).state, SessionState::Closing);
    assert_eq!(seen.lock().unwrap().len(), 1);
    r.note_close_intent(owner, CloseMode::Force);
    r.set_draining();
    assert_eq!(seen.lock().unwrap().len(), 1);
    let ticket = seen.lock().unwrap()[0];
    assert!(r.devtools.take_close(ticket));
    assert!(!r.devtools.take_close(ticket));
    assert_eq!(r.pending_requests(), 1);
}

#[test]
fn auxiliary_original_profile_metadata_never_falls_back_after_parent_close() {
    let (r, _) = registry();
    let a = BrowserId::new(RuntimeGeneration::new(1), 75);
    let b = BrowserId::new(RuntimeGeneration::new(1), 76);
    let profile = cef_rs_core::contracts::ProfileHandle::new(RuntimeGeneration::new(1), 7);
    let mut configured = config();
    configured.profile = Some(profile);
    r.begin_create(a, configured).unwrap();
    assert_eq!(r.recorded_auxiliary_profile(a), Ok(profile));
    r.before_close(a);
    assert_eq!(r.recorded_auxiliary_profile(a), Ok(profile));
    r.begin_create(b, config()).unwrap();
    assert_eq!(r.recorded_auxiliary_profile(b), Err(EngineError::NotReady));
    assert_eq!(
        r.recorded_auxiliary_profile(BrowserId::new(RuntimeGeneration::new(2), 75)),
        Err(EngineError::WrongRuntime)
    );
}

#[test]
fn devtools_close_admission_covers_refused_post_before_late_aux_creation() {
    let (r, _, posted, _executor) = registry_with_posting(false);
    let a = BrowserId::new(RuntimeGeneration::new(1), 73);
    let b = BrowserId::new(RuntimeGeneration::new(1), 74);
    alive(&r, a);
    alive(&r, b);
    r.devtools
        .configure(std::num::NonZeroUsize::new(2).unwrap())
        .unwrap();
    let aux = r.devtools.reserve(a, 1, 101).unwrap();
    let peer = r.devtools.reserve(b, 2, 102).unwrap();
    r.devtools.issued(aux).unwrap();
    r.devtools.issued(peer).unwrap();
    r.close_browser(a, CloseMode::Force);
    assert_eq!(r.snapshot(a).state, SessionState::Closing);
    assert!(posted.lock().unwrap().is_empty());
    assert!(r.lock().browsers[&a].close_posted.is_none());
    assert!(r.devtools.created(aux, 201).unwrap());
    assert!(!r.devtools.created(peer, 202).unwrap());
    assert_eq!(r.pending_requests(), 2);
    assert_eq!(r.devtools.pending_for(a), 1);
    assert_eq!(r.devtools.pending_for(b), 1);
}

#[test]
fn devtools_registry_barrier_keeps_aux_after_parent_close_and_drain() {
    let (r, _) = registry();
    let a = BrowserId::new(RuntimeGeneration::new(1), 71);
    let b = BrowserId::new(RuntimeGeneration::new(1), 72);
    alive(&r, a);
    alive(&r, b);
    r.devtools
        .configure(std::num::NonZeroUsize::new(2).unwrap())
        .unwrap();
    let aux = r.devtools.reserve(a, 1, 101).unwrap();
    let peer = r.devtools.reserve(b, 2, 102).unwrap();
    r.devtools.issued(aux).unwrap();
    r.devtools.issued(peer).unwrap();
    r.before_close(a);
    assert_eq!(r.pending_requests(), 2);
    assert!(r.devtools.created(aux, 201).unwrap());
    assert!(!r.devtools.created(peer, 202).unwrap());
    r.set_draining();
    r.cancel_all_requests(true);
    assert_eq!(r.pending_requests(), 2);
    r.devtools.before_close(aux, 201).unwrap();
    r.devtools.references_released(aux, 201).unwrap();
    assert_eq!(r.pending_requests(), 2);
    r.devtools.callback_returned(aux, 201).unwrap();
    assert_eq!(r.devtools.pending_for(a), 0);
    assert_eq!(r.pending_requests(), 1);
    r.before_close(b);
    assert_eq!(r.pending_requests(), 1);
    r.devtools.before_close(peer, 202).unwrap();
    r.devtools.callback_returned(peer, 202).unwrap();
    assert_eq!(r.pending_requests(), 1);
    r.devtools.references_released(peer, 202).unwrap();
    assert_eq!(r.pending_requests(), 0);
    assert_eq!(r.devtools.reserve(a, 3, 101), Err(EngineError::Closing));
}

#[test]
fn frame_source_identity_viewport_admission_and_same_mailbox_close() {
    use cef_rs_core::contracts::Viewport;
    let (r, _, posted, executor) = registry_with_posting(true);
    let id = BrowserId::new(RuntimeGeneration::new(1), 51);
    alive(&r, id);
    let source = r.frame_source(id).unwrap();
    let foreign = BrowserId::new(RuntimeGeneration::new(2), 51);
    assert!(matches!(
        r.frame_source(foreign),
        Err(EngineError::WrongRuntime)
    ));
    assert_eq!(
        r.frame_budget_stats(foreign),
        Err(EngineError::WrongRuntime)
    );
    let absent = BrowserId::new(RuntimeGeneration::new(1), 52);
    assert!(matches!(r.frame_source(absent), Err(EngineError::Closed)));
    let mut invalid = config();
    invalid.viewport.scale = f32::NAN;
    assert_eq!(
        r.begin_create(absent, invalid),
        Err(CreateError::InvalidViewport)
    );
    assert!(matches!(r.frame_source(absent), Err(EngineError::Closed)));
    assert_eq!(
        r.submit_command(
            id,
            &executor,
            BrowserCommand::SetViewport(Viewport {
                width: 8193,
                height: 8192,
                scale: 1.0,
            })
        ),
        Err(EngineError::InvalidRequest)
    );
    assert!(posted.lock().unwrap().is_empty());
    r.before_close(id);
    assert!(source.snapshot().closed);
    assert!(source.snapshot().view.frame.is_none());
    assert!(Arc::ptr_eq(&source, &r.frame_source(id).unwrap()));
    assert_eq!(r.frame_budget_stats(id).unwrap().used, 0);
}

#[test]
fn renderer_observations_require_the_full_live_browser_identity() {
    use cef_rs_core::contracts::RendererState;
    let (r, sinks) = registry();
    let id = BrowserId::new(RuntimeGeneration::new(1), 1);
    alive(&r, id);
    r.renderer_event(
        BrowserId::new(RuntimeGeneration::new(2), 1),
        BrowserEvent::Unresponsive,
    );
    r.renderer_event(
        BrowserId::new(RuntimeGeneration::new(1), 2),
        BrowserEvent::Unresponsive,
    );
    assert!(sinks.events.lock().unwrap().is_empty());
    r.renderer_event(
        id,
        BrowserEvent::RendererTerminated {
            native_status: 701,
            code: Some(-987),
        },
    );
    assert_eq!(r.snapshot(id).state, SessionState::Alive);
    assert_eq!(r.snapshot(id).renderer.state, RendererState::Terminated);
    assert_eq!(sinks.events.lock().unwrap().len(), 1);
    r.lock().browsers.get_mut(&id).unwrap().cleanup_started = true;
    r.renderer_event(id, BrowserEvent::RenderViewReady);
    assert_eq!(sinks.events.lock().unwrap().len(), 1);
    r.lock().browsers.get_mut(&id).unwrap().session.closed();
    r.renderer_event(id, BrowserEvent::Unresponsive);
    assert_eq!(sinks.events.lock().unwrap().len(), 1);
}

struct AuxiliaryMenuTarget {
    lease: cef_rs_core::menu_lease::MenuLease,
}
impl cef_rs_core::ports::ContextMenuDeliverySink for AuxiliaryMenuTarget {
    fn capture(
        &self,
    ) -> Result<cef_rs_core::menu_lease::MenuLeaseStamp, cef_rs_core::ports::MenuDeliveryError>
    {
        self.lease
            .capture()
            .map_err(cef_rs_core::ports::MenuDeliveryError::Lease)
    }
    fn publish(
        &self,
        _: cef_rs_core::menu_context::MenuPresentation,
        _: Arc<dyn cef_rs_core::ports::ContextMenuResponseSink>,
        _: cef_rs_core::menu_lease::MenuLeaseStamp,
    ) -> Result<(), cef_rs_core::ports::MenuDeliveryError> {
        Ok(())
    }
    fn dismiss(
        &self,
        _: cef_rs_core::menu::ContextMenuRequestId,
    ) -> Result<(), cef_rs_core::ports::MenuDeliveryError> {
        Ok(())
    }
}
fn auxiliary_menu_scope_fixture() -> (
    Arc<UiRegistry>,
    cef_rs_core::menu_lease::MenuLeaseOwner,
    Arc<crate::menu_bridge::Binding>,
    crate::menu_bridge::Scope,
) {
    use cef_rs_core::{
        menu::MenuLimits,
        menu_context::MenuContextLimits,
        menu_lease::MenuLeaseOwner,
        ports::{ContextMenuTarget, WindowBinding},
    };
    let nz = |v| std::num::NonZeroUsize::new(v).unwrap();
    let (r, _) = registry();
    let id = BrowserId::new(RuntimeGeneration::new(1), 77);
    let mut c = config();
    c.profile = Some(cef_rs_core::contracts::ProfileHandle::new(
        RuntimeGeneration::new(1),
        7,
    ));
    r.begin_create(id, c).unwrap();
    r.lock()
        .browsers
        .get_mut(&id)
        .unwrap()
        .session
        .after_created();
    r.devtools.configure(nz(1)).unwrap();
    r.configure_context_menus(crate::ContextMenuConfig {
        capacity: nz(1),
        model_limits: MenuLimits {
            max_entries: nz(8),
            max_label_bytes: nz(64),
            max_total_label_bytes: nz(256),
        },
        context_limits: MenuContextLimits {
            max_frame_id_bytes: nz(64),
            max_text_bytes: nz(64),
            max_suggestions: nz(5),
            max_total_bytes: nz(256),
        },
    })
    .unwrap();
    let owner = MenuLeaseOwner::new(
        WindowBinding {
            browser: id,
            window: 9,
        },
        nz(1),
    )
    .unwrap();
    let lease = owner.lease();
    let target = ContextMenuTarget {
        lease: lease.clone(),
        delivery: Arc::new(AuxiliaryMenuTarget {
            lease: lease.clone(),
        }),
    };
    let registration = r.bind_context_menu(target).unwrap();
    let b = registration.binding.clone();
    let stamp = lease.capture().unwrap();
    let context = Arc::new(cef_rs_core::menu_context::MenuContext {
        binding: stamp.binding(),
        binding_revision: stamp.revision(),
        x: 17,
        y: 23,
        frame_id: "synthetic-original-frame".into(),
        selection: String::new(),
        misspelled_word: String::new(),
        dictionary_suggestions: Vec::new(),
    });
    let scope = crate::menu_bridge::Scope {
        browser: id,
        native_id: 101,
        frame_id: "synthetic-original-frame".into(),
        context,
        lease,
        stamp,
        registry: Arc::downgrade(&r),
        registration: Arc::downgrade(&b),
        serial: b.serial,
        epoch: b.epoch.load(Ordering::Acquire),
        spelling_opening: b.spelling.opening(),
        delivery: Arc::downgrade(&b.target.delivery),
        target: crate::menu_bridge::TargetMenuContext::default(),
        synthesized_target: false,
    };
    (r, owner, b, scope)
}
#[test]
fn auxiliary_menu_reservation_uses_original_scope_and_exact_preissue_cleanup() {
    let (r, owner, b, scope) = auxiliary_menu_scope_fixture();
    let menu = cef_rs_core::menu::ContextMenuRequestId {
        browser: scope.browser,
        sequence: 5,
    };
    assert!(scope.admission());
    let permit = scope.lease.try_enter(&scope.stamp).unwrap();
    let id = r.reserve_auxiliary_menu(&scope, menu).unwrap();
    assert_eq!(id.owner, scope.browser);
    assert_eq!(id.serial, b.serial);
    assert_eq!(r.devtools.pending(), 1);
    assert_eq!(
        r.reserve_auxiliary_menu(&scope, menu),
        Err(EngineError::Backpressure)
    );
    r.devtools.abandon_preissue(id).unwrap();
    assert_eq!(r.devtools.pending(), 0);
    assert_eq!(owner.lease().snapshot().unwrap().in_flight, 1);
    drop(permit);
    assert_eq!(owner.lease().snapshot().unwrap().in_flight, 0);
    let next = r.reserve_auxiliary_menu(&scope, menu).unwrap();
    assert_ne!(id, next);
    assert_eq!(
        r.devtools.abandon_preissue(id),
        Err(EngineError::InvalidRequest)
    );
    assert_eq!(r.devtools.pending(), 1);
    r.devtools.abandon_preissue(next).unwrap();
}
#[test]
fn auxiliary_menu_reservation_rejects_foreign_stamp_epoch_registry_and_draining() {
    use cef_rs_core::{menu::ContextMenuRequestId, menu_lease::MenuLeaseOwner};
    let (r, mut owner, b, mut scope) = auxiliary_menu_scope_fixture();
    let menu = ContextMenuRequestId {
        browser: scope.browser,
        sequence: 5,
    };
    let (foreign, _) = registry();
    assert_eq!(
        foreign.reserve_auxiliary_menu(&scope, menu),
        Err(EngineError::WrongRuntime)
    );
    let imposter = MenuLeaseOwner::new(
        scope.stamp.binding(),
        std::num::NonZeroUsize::new(1).unwrap(),
    )
    .unwrap();
    let original = scope.stamp.clone();
    scope.stamp = imposter.lease().capture().unwrap();
    assert_eq!(
        r.reserve_auxiliary_menu(&scope, menu),
        Err(EngineError::InvalidRequest)
    );
    scope.stamp = original;
    b.advance();
    assert_eq!(
        r.reserve_auxiliary_menu(&scope, menu),
        Err(EngineError::InvalidRequest)
    );
    scope.epoch = b.epoch.load(Ordering::Acquire);
    owner.invalidate().unwrap();
    assert_eq!(
        r.reserve_auxiliary_menu(&scope, menu),
        Err(EngineError::InvalidRequest)
    );
    scope.stamp = scope.lease.capture().unwrap();
    Arc::make_mut(&mut scope.context).binding_revision = scope.stamp.revision();
    r.lock().draining = true;
    assert_eq!(
        r.reserve_auxiliary_menu(&scope, menu),
        Err(EngineError::Closing)
    );
    assert_eq!(r.devtools.pending(), 0);
}
#[test]
fn auxiliary_preparation_rechecks_frame_owner_and_revoked_epoch_before_attach() {
    let (r, _owner, binding, mut scope) = auxiliary_menu_scope_fixture();
    let menu = cef_rs_core::menu::ContextMenuRequestId {
        browser: scope.browser,
        sequence: 5,
    };
    let permit = scope.lease.try_enter(&scope.stamp).unwrap();
    let id = r.reserve_auxiliary_menu(&scope, menu).unwrap();
    assert_eq!(r.preflight_auxiliary_menu_preparation(&scope, id), Ok(()));

    scope.native_id += 1;
    assert_eq!(
        r.attach_auxiliary_menu_context(&scope, id),
        Err(EngineError::InvalidRequest)
    );
    scope.native_id -= 1;
    scope.frame_id.push('x');
    assert_eq!(
        r.attach_auxiliary_menu_context(&scope, id),
        Err(EngineError::InvalidRequest)
    );
    scope.frame_id.pop();
    assert_eq!(r.preflight_auxiliary_menu_preparation(&scope, id), Ok(()));
    // Model a navigation/reentrant getter between initial preflight and
    // the caller's return with newly-owned native values.
    binding.advance();
    assert_eq!(
        r.attach_auxiliary_menu_context(&scope, id),
        Err(EngineError::InvalidRequest)
    );
    assert_eq!(
        r.attach_auxiliary_menu_client(&scope, id),
        Err(EngineError::InvalidRequest)
    );
    r.devtools.abandon_preissue(id).unwrap();
    assert_eq!(
        r.devtools.pending(),
        0,
        "no unqualified native owners were counted"
    );
    drop(permit);
}

#[test]
fn auxiliary_preparation_refuses_after_close_intent_even_if_menu_lease_is_current() {
    let (r, _owner, _binding, scope) = auxiliary_menu_scope_fixture();
    let menu = cef_rs_core::menu::ContextMenuRequestId {
        browser: scope.browser,
        sequence: 5,
    };
    let _permit = scope.lease.try_enter(&scope.stamp).unwrap();
    let id = r.reserve_auxiliary_menu(&scope, menu).unwrap();
    assert_eq!(r.preflight_auxiliary_menu_preparation(&scope, id), Ok(()));
    r.note_close_intent(scope.browser, CloseMode::Force);
    assert!(scope.current());
    assert_eq!(
        r.preflight_auxiliary_menu_preparation(&scope, id),
        Err(EngineError::Closing)
    );
    assert_eq!(
        r.attach_auxiliary_menu_context(&scope, id),
        Err(EngineError::Closing)
    );
    assert_eq!(
        r.attach_auxiliary_menu_client(&scope, id),
        Err(EngineError::Closing)
    );
    assert_eq!(r.devtools.pending(), 1);
    r.devtools.abandon_preissue(id).unwrap();
    assert_eq!(r.devtools.pending(), 0);
}
