use super::*;

impl UiRegistry {
    pub(crate) fn execute(
        self: &Arc<Self>,
        payload: TaskPayload,
        #[cfg(feature = "test-support")] task: cef_rs_core::ports::TaskId,
    ) {
        let on_ui = currently_on(ThreadId::UI) != 0;
        match payload {
            #[cfg(feature = "test-support")]
            TaskPayload::ProbePrint { browser } => {
                if on_ui {
                    let native = {
                        let state = self.lock();
                        state
                            .browsers
                            .get(&browser)
                            .and_then(|entry| entry.native.clone())
                    };
                    if let Some(host) = native.as_ref().and_then(|b| b.host()) {
                        eprintln!("probe-print host-print");
                        host.print();
                    } else {
                        eprintln!("probe-print no-host");
                    }
                }
            }
            TaskPayload::ResolvePrintDialog { browser, accept } => {
                if on_ui {
                    crate::print_provider::resolve(browser, accept);
                }
            }
            TaskPayload::OpenDevTools {
                browser,
                inspect_at,
            } => {
                // Staged diagnostics stay available to real test-support probes;
                // they are a no-op in normal builds and never gate behaviour.
                if !on_ui {
                    Self::aux_open_stage("off-ui");
                } else {
                    let native = {
                        let state = self.lock();
                        state
                            .browsers
                            .get(&browser)
                            .filter(|entry| {
                                entry.session.snapshot().is_ready() && !entry.cleanup_started
                            })
                            .and_then(|entry| entry.native.clone())
                    };
                    let host = native
                        .as_ref()
                        .filter(|n| n.is_valid() != 0)
                        .and_then(|n| n.host());
                    if native.is_none() {
                        Self::aux_open_stage("no-ready-native");
                    } else if host.is_none() {
                        Self::aux_open_stage("no-host");
                    } else if let (Some(native), Some(host)) = (native.as_ref(), host) {
                        let inspect_point = inspect_at.map(|(x, y)| cef::Point { x, y });
                        if host.has_dev_tools() != 0 && self.devtools.pending() > 0 {
                            // DevTools is already open for this browser: focus and
                            // re-target Inspect Element without reserving a second slot.
                            self.note_auxiliary_native_call();
                            host.show_dev_tools(None, None, None, inspect_point.as_ref());
                            Self::aux_open_stage("show-associated");
                        } else {
                            let native_id = native.identifier();
                            if native_id <= 0 {
                                Self::aux_open_stage("bad-native-id");
                            } else {
                                match self.devtools.begin_request() {
                                    Err(e) => Self::aux_open_stage(&format!("begin-request:{e:?}")),
                                    Ok(serial) => {
                                        match self.devtools.reserve(browser, serial, native_id) {
                                            Err(e) => {
                                                Self::aux_open_stage(&format!("reserve:{e:?}"))
                                            }
                                            Ok(id) => {
                                                match crate::devtools::context::ExpectedContext::capture_host(
                                                    self, id, native, native_id,
                                                ) {
                                                    Err(e) => {
                                                        Self::aux_open_stage(&format!(
                                                            "capture:{e:?}"
                                                        ));
                                                        let _ = self.devtools.rollback(id);
                                                    }
                                                    Ok(context) => match self.devtools.issued(id) {
                                                        Err(e) => {
                                                            Self::aux_open_stage(&format!(
                                                                "issued:{e:?}"
                                                            ));
                                                            drop(context);
                                                            let _ = self.devtools.rollback(id);
                                                        }
                                                        Ok(()) => {
                                                            match crate::devtools::native::build_for_host(
                                                                self,
                                                                id,
                                                                std::sync::Arc::downgrade(&context),
                                                            ) {
                                                                Err(e) => {
                                                                    Self::aux_open_stage(&format!(
                                                                        "build:{e:?}"
                                                                    ));
                                                                    drop(context);
                                                                    let _ = self
                                                                        .devtools
                                                                        .abandon_issued(id);
                                                                }
                                                                Ok(mut client) => {
                                                                    let info = crate::devtools::show::window_info(
                                                                        0, "CEF-RS DevTools",
                                                                    );
                                                                    let settings =
                                                                        crate::devtools::show::settings();
                                                                    self.note_auxiliary_native_call();
                                                                    host.show_dev_tools(
                                                                        Some(&info),
                                                                        Some(&mut client),
                                                                        Some(&settings),
                                                                        inspect_point.as_ref(),
                                                                    );
                                                                    // Same association check CefSharp uses
                                                                    // (CefBrowserHostWrapper::HasDevTools): a real
                                                                    // DevTools browser must be associated with this one.
                                                                    let associated =
                                                                        host.has_dev_tools();
                                                                    self.devtools.note_associated(
                                                                        id,
                                                                        associated != 0,
                                                                    );
                                                                    drop(client);
                                                                    Self::aux_open_stage(
                                                                        if associated != 0 {
                                                                            "show-associated"
                                                                        } else {
                                                                            "show-unassociated"
                                                                        },
                                                                    );
                                                                }
                                                            }
                                                        }
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeRendererControl { browser, action } => {
                if on_ui {
                    let native = {
                        let state = self.lock();
                        state
                            .browsers
                            .get(&browser)
                            .filter(|entry| entry.session.snapshot().is_ready())
                            .and_then(|entry| entry.native.clone())
                    };
                    if let Some(native) = native
                        && let Some(host) = native.host()
                    {
                        let previous = self
                            .probe_renderers
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&browser);
                        let probe = previous.unwrap_or_else(|| {
                            crate::renderer_probe::RendererProbe::new(&native, &host, &self.audit)
                        });
                        probe.send(&host, action, &self.audit);
                        let keep = self.lock().browsers.get(&browser).is_some_and(|entry| {
                            entry.native.is_some()
                                && !entry.cleanup_started
                                && !matches!(
                                    entry.session.snapshot().state,
                                    SessionState::Closed | SessionState::CreateFailed
                                )
                        });
                        if keep {
                            let previous = self
                                .probe_renderers
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(browser, probe);
                            if let Some(previous) = previous {
                                previous.retire();
                            }
                        } else {
                            probe.retire();
                        }
                    }
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeDialogControl { browser, action } => {
                if on_ui {
                    let native = {
                        let state = self.lock();
                        state
                            .browsers
                            .get(&browser)
                            .filter(|entry| entry.session.snapshot().is_ready())
                            .and_then(|entry| entry.native.clone())
                    };
                    if let Some(native) = native
                        && let Some(host) = native.host()
                    {
                        // No native SDK call or observer registration destruction
                        // while the registry/probe table lock is held.
                        let previous = self
                            .probe_dialogs
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&browser);
                        let probe = previous.unwrap_or_else(|| {
                            crate::dialog_probe::DialogProbe::new(&native, &host, &self.audit)
                        });
                        probe.send(&host, action, &self.audit);
                        let keep = self.lock().browsers.get(&browser).is_some_and(|entry| {
                            entry.native.is_some()
                                && !entry.cleanup_started
                                && !matches!(
                                    entry.session.snapshot().state,
                                    SessionState::Closed | SessionState::CreateFailed
                                )
                        });
                        if keep {
                            let replaced = self
                                .probe_dialogs
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(browser, probe);
                            if let Some(previous) = replaced {
                                previous.retire();
                            }
                        } else {
                            probe.retire();
                        }
                    }
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeDataNavigation { browser, target } => {
                if on_ui {
                    let native = {
                        let state = self.lock();
                        state
                            .browsers
                            .get(&browser)
                            .filter(|entry| entry.session.snapshot().state == SessionState::Alive)
                            .and_then(|entry| entry.native.clone())
                    };
                    if let Some(native) = native {
                        self.audit.record();
                        if let Some(frame) = native.main_frame() {
                            self.audit.record();
                            if CefString::from(&frame.url())
                                .to_string()
                                .starts_with("data:")
                            {
                                // Deliberately no approve_host_navigation: native CEF
                                // must pass through this Browser's actual policy callback.
                                // This is not the ordinary host Navigate command.
                                self.audit.record();
                                frame.load_url(Some(&CefString::from(target.as_str())));
                            }
                        }
                    }
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeMenuOpen { browser } => {
                if on_ui {
                    self.menu_probe_open_now(browser);
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeMouse { browser, x, y, up } => {
                if on_ui {
                    let native = {
                        let state = self.lock();
                        state
                            .browsers
                            .get(&browser)
                            .filter(|entry| entry.session.snapshot().state == SessionState::Alive)
                            .and_then(|entry| entry.native.clone())
                    };
                    if let Some(native) = native
                        && let Some(host) = native.host()
                    {
                        let event = MouseEvent {
                            x,
                            y,
                            modifiers: if up {
                                0
                            } else {
                                cef_rs_core::keymap::EVENTFLAG_LEFT_MOUSE_BUTTON
                            },
                        };
                        self.audit.record();
                        host.send_mouse_move_event(Some(&event), 0);
                        self.audit.record();
                        host.send_mouse_click_event(
                            Some(&event),
                            MouseButtonType::LEFT,
                            up as i32,
                            1,
                        );
                    }
                }
            }
            TaskPayload::ResizeRefresh { browser, ticket } => {
                if on_ui {
                    self.resize_tick(browser, ticket);
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::CreateDeviceFailureProbe { browser, config } => {
                if on_ui {
                    self.create_now_with_capture(
                        browser,
                        config,
                        0xFFFF_FFFF,
                        |capture, backend, _| {
                            capture
                                .prepare_device_failure_probe(backend)
                                .map(|()| false)
                        },
                    );
                } else {
                    self.reject_create(browser, EngineError::WrongThread);
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::CreateThenCloseProbe { browser, config } => {
                if !on_ui {
                    self.reject_create(browser, EngineError::WrongThread);
                    return;
                }
                self.create_now(browser, config);
                let armed = self.lock().browsers.get_mut(&browser).is_some_and(|entry| {
                    let snapshot = entry.session.snapshot();
                    if snapshot.state != SessionState::Creating
                        || !snapshot.creation_accepted
                        || entry.native.is_some()
                        || entry.close_mode.is_some()
                    {
                        return false;
                    }
                    entry.late_create_probe = Some(0);
                    true
                });
                if armed {
                    // Same UI task, after the native call accepted the request.
                    // Leave the real callback to adopt and close the Browser.
                    self.note_close_intent(browser, CloseMode::Force);
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::CreateCaptureProbe { browser, config } => {
                if on_ui {
                    self.create_now_with_capture(browser, config, 0, |capture, backend, accel| {
                        capture.prepare_with_options(backend, accel, false)
                    });
                } else {
                    self.reject_create(browser, EngineError::WrongThread);
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbePressureTitle { browser, step } => {
                if on_ui {
                    self.probe_pressure_title_now(browser, step);
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeCommandPressureClose {
                browser,
                expectation,
            } => {
                if on_ui {
                    self.run_command_pressure_close(browser, expectation);
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeFrameControl { browser, control } => {
                if on_ui {
                    use crate::test_support::FrameProbeControl;
                    let (client, invalidate) = {
                        let state = self.lock();
                        let Some(entry) = state
                            .browsers
                            .get(&browser)
                            .filter(|entry| entry.session.snapshot().is_ready())
                        else {
                            return;
                        };
                        let invalidate = matches!(
                            control,
                            FrameProbeControl::CaptureFaultAndInvalidate
                                | FrameProbeControl::ResumeCaptureAndInvalidate
                                | FrameProbeControl::InvalidateView
                        ) && !state.draining
                            && !entry.cleanup_started;
                        (
                            entry.client_state.clone(),
                            invalidate.then(|| entry.native.clone()).flatten(),
                        )
                    };
                    if let Some(client) = client
                        && client.frame_probe_control(control)
                        && let Some(native) = invalidate
                    {
                        self.audit.record();
                        if let Some(host) = native.host() {
                            self.audit.record();
                            host.invalidate(PaintElementType::VIEW);
                        }
                    }
                }
            }
            TaskPayload::RetireCapture { browser } => {
                if on_ui {
                    let resume = {
                        let mut state = self.lock();
                        state.browsers.get_mut(&browser).is_some_and(|entry| {
                            if entry.cleanup_started && entry.capture_cleanup_deferred {
                                entry.cleanup_started = false;
                                entry.capture_cleanup_deferred = false;
                                true
                            } else {
                                false
                            }
                        })
                    };
                    if resume {
                        self.before_close(browser);
                    }
                }
            }
            TaskPayload::ProfilePolicyIoBarrier { handle } => {
                if currently_on(ThreadId::IO) != 0
                    && let Some(profiles) = self.profiles()
                {
                    profiles.policy_io_ready(handle);
                }
            }
            TaskPayload::ProfilePolicyReady { handle } => {
                if on_ui && let Some(profiles) = self.profiles() {
                    profiles.policy_ready(handle);
                }
            }
            TaskPayload::RegisterProfileScheme {
                sequence,
                handle,
                binding,
            } => {
                if let Some(profiles) = self.profiles() {
                    if on_ui {
                        profiles.register_scheme_now(sequence, handle, binding);
                    } else {
                        profiles.fail_scheme_registration(
                            sequence,
                            crate::profiles::ProfileCreateError::PostFailed(
                                EngineError::WrongThread,
                            ),
                        );
                    }
                }
            }
            TaskPayload::ProfileSchemeIoBarrier { sequence } => {
                if currently_on(ThreadId::IO) != 0
                    && let Some(profiles) = self.profiles()
                {
                    profiles.scheme_io_ready(sequence);
                }
            }
            TaskPayload::ProfileSchemeReady { sequence } => {
                if on_ui && let Some(profiles) = self.profiles() {
                    profiles.scheme_ready(sequence);
                }
            }
            TaskPayload::PolicyEvents { browser } => {
                if on_ui {
                    self.flush_policy_events(browser);
                }
            }
            TaskPayload::BeforeUnloadSweep { request } => {
                if on_ui {
                    self.sweep_before_unload(request);
                }
            }
            TaskPayload::Create { browser, config } => {
                if !on_ui {
                    self.reject_create(browser, EngineError::WrongThread);
                    return;
                }
                self.create_now(browser, config);
            }
            TaskPayload::Command(envelope) => {
                if !on_ui {
                    return;
                }
                self.run_command(envelope);
            }
            TaskPayload::DrainMouseMoves { browser } => {
                if !on_ui {
                    return;
                }
                self.drain_fast_mouse_moves(browser, true);
            }
            TaskPayload::UpdateOsrDrag { browser } => {
                if !on_ui {
                    return;
                }
                self.apply_fast_osr_drag(browser);
            }
            TaskPayload::ApplyZoom { browser } => {
                if !on_ui {
                    return;
                }
                self.apply_fast_zoom(browser);
            }
            TaskPayload::InputReset(id) => {
                if !on_ui {
                    return;
                }
                self.run_input_reset(id);
            }
            TaskPayload::Close {
                browser,
                mode,
                ticket,
            } => {
                if !on_ui {
                    return;
                }
                self.close_now_inner(
                    browser,
                    mode,
                    ticket.as_ref(),
                    #[cfg(feature = "test-support")]
                    Some(task),
                );
            }
            TaskPayload::CloseDevTools { browser } => {
                if on_ui {
                    let native = {
                        let state = self.lock();
                        state
                            .browsers
                            .get(&browser)
                            .and_then(|entry| entry.native.clone())
                    };
                    let host = native
                        .as_ref()
                        .filter(|n| n.is_valid() != 0)
                        .and_then(|n| n.host());
                    if let Some(host) = host {
                        self.note_auxiliary_native_call();
                        host.close_dev_tools();
                        // The association may stay true until the DevTools browser
                        // actually goes away, so this is a sample, not a verdict.
                        let still = host.has_dev_tools();
                        self.devtools.note_after_close(browser, still != 0);
                        if let Some(id) = self.devtools.row_id(browser) {
                            self.devtools.note_associated(id, still != 0);
                        }
                    }
                }
            }
            TaskPayload::CloseAfterCreated { browser } => {
                if on_ui {
                    self.finish_input_reset(browser);
                    let mode = self
                        .lock()
                        .browsers
                        .get(&browser)
                        .and_then(|entry| entry.close_mode);
                    if let Some(mode) = mode {
                        self.close_now(browser, mode);
                    }
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeMenuSpellingOpen {
                browser,
                dictionary,
            } => {
                if on_ui {
                    self.menu_bridge_open_now(browser, if dictionary { 6 } else { 5 });
                }
            }
            TaskPayload::SpellingPreferences { browser } => {
                if on_ui {
                    self.apply_spelling_preferences(browser);
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeMenuFindOpen { browser } => {
                if on_ui {
                    self.menu_bridge_open_now(browser, 4);
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeMenuSourceOpen { browser } => {
                if on_ui {
                    self.menu_bridge_open_now(browser, 3);
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeMenuBridgeOpen { browser, print } => {
                if on_ui {
                    self.menu_bridge_open_now(browser, if print { 2 } else { 1 });
                }
            }
            TaskPayload::SourceResult { id, result } => {
                if on_ui {
                    self.deliver_source(id, result);
                } else {
                    self.sources
                        .fault(id, cef_rs_core::source_view::SourceFailure::WrongThread);
                }
            }
            TaskPayload::FindCancel(id) => {
                if on_ui {
                    self.cancel_find_now(id);
                } else {
                    self.finds.fault();
                }
            }
            TaskPayload::HostFind {
                id,
                forward,
                match_case,
                find_next,
            } => {
                if on_ui {
                    self.execute_host_find(id, forward, match_case, find_next);
                } else {
                    self.finds.fault();
                }
            }
            TaskPayload::HostStopFinding {
                browser,
                clear_selection,
                cutoff_sequence,
            } => {
                if on_ui {
                    self.execute_host_stop_finding(browser, clear_selection, cutoff_sequence);
                } else {
                    self.finds.fault();
                }
            }
            TaskPayload::HostViewSource { id } => {
                if on_ui {
                    self.execute_host_view_source(id);
                } else {
                    self.sources
                        .fault(id, cef_rs_core::source_view::SourceFailure::WrongThread);
                }
            }
            TaskPayload::AuxiliaryClose(ticket) => {
                if !on_ui {
                    self.devtools.fault();
                } else {
                    // The auxiliary DevTools browser lives in its own top-level
                    // window; closing only that Browser can leave CEF holding
                    // the Client. Ask the original host to close its DevTools
                    // association first, then keep the per-ticket Browser close.
                    let parent = {
                        let state = self.lock();
                        state
                            .browsers
                            .get(&ticket.id.owner)
                            .and_then(|entry| entry.native.clone())
                    };
                    if let Some(host) = parent.as_ref().and_then(|b| b.host()) {
                        self.note_auxiliary_native_call();
                        host.close_dev_tools();
                    }
                    if self.devtools.take_close(ticket)
                        && self.auxiliary_native.close(self, ticket).is_err()
                    {
                        self.devtools.fault();
                    }
                }
            }
            TaskPayload::AuxiliaryNativeReleased { id, native_id } => {
                if !on_ui
                    || self
                        .devtools
                        .native_references_released(id, native_id)
                        .is_err()
                    || self.observe_auxiliary_window(id, native_id).is_err()
                {
                    self.devtools.fault();
                }
            }
            TaskPayload::AuxiliaryReferencesReleased { id, native_id } => {
                if !on_ui
                    || self.devtools.references_released(id, native_id).is_err()
                    || self.observe_auxiliary_window(id, native_id).is_err()
                {
                    self.devtools.fault();
                }
            }
            TaskPayload::AuxiliaryClientReleased { id, native_id } => {
                if !on_ui
                    || self.devtools.client_returned(id, native_id).is_err()
                    || self.observe_auxiliary_window(id, native_id).is_err()
                {
                    self.devtools.fault();
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeReleaseSourceVisitor(id) => {
                if on_ui {
                    self.sources.release_visitor_probe(id);
                } else {
                    self.sources
                        .fault(id, cef_rs_core::source_view::SourceFailure::WrongThread);
                }
            }
            TaskPayload::SourceReleased(id) => {
                if on_ui {
                    self.sources.released(id);
                } else {
                    self.sources
                        .fault(id, cef_rs_core::source_view::SourceFailure::WrongThread);
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::ProbeAuxiliaryPreparation {
                request,
                reservation,
                witness,
            } => {
                let result = if !on_ui {
                    self.menus.rollback(reservation);
                    Err(EngineError::WrongThread)
                } else if let Some(work) = self.menus.take_cancel(reservation) {
                    let result = self.probe_prepare_unissued_auxiliary(request, &work);
                    work.cancel(&self.audit);
                    result
                } else {
                    Err(EngineError::InvalidRequest)
                };
                witness.complete(result);
            }
            TaskPayload::MenuReply(ticket) => {
                if on_ui && let Some((work, response)) = self.menus.take_reply(ticket) {
                    self.perform_menu_reply(work, response);
                }
            }
            TaskPayload::RetireMenuBinding { browser, serial } => {
                if on_ui {
                    let _ = self.sources.cancel(Some(browser), Some(serial), None);
                    self.cancel_finds(Some(browser), Some(serial));
                }
                if on_ui
                    && self
                        .menu_bridge
                        .get(browser)
                        .is_some_and(|b| b.serial == serial)
                    && let Some(work) = self.menus.take_browser(browser)
                {
                    work.cancel(&self.audit);
                }
            }
            #[cfg(feature = "test-support")]
            TaskPayload::MenuCancel(ticket) => {
                if on_ui {
                    if let Some(work) = self.menus.take_cancel(ticket) {
                        work.cancel(&self.audit);
                    }
                }
            }
            TaskPayload::DrainRequests => {
                if !on_ui {
                    return;
                }
                self.cancel_all_requests(true);
            }
            TaskPayload::CreateProfile { handle } => {
                if !on_ui {
                    // Plain-data failure transition: no CEF call, and the
                    // profile must not stay Pending (which would block the
                    // shutdown gate forever).
                    if let Some(profiles) = self.profiles() {
                        profiles.fail_creation(handle);
                    }
                    return;
                }
                // Drain is sampled on this UI sequence, so a task that never
                // issued a native context terminates as Failed instead of
                // starting a new context during shutdown.
                let draining = self.is_draining();
                if let Some(profiles) = self.profiles() {
                    profiles.create_profile_now(handle, draining);
                }
            }
            TaskPayload::CompareContexts {
                sequence,
                left,
                right,
            } => {
                if !on_ui {
                    if let Some(profiles) = self.profiles() {
                        profiles.record_comparison(
                            sequence,
                            Err(crate::profiles::ProfileCreateError::PostFailed(
                                EngineError::WrongThread,
                            )),
                        );
                    }
                    return;
                }
                if let Some(profiles) = self.profiles() {
                    profiles.run_comparison(sequence, left, right);
                }
            }
            TaskPayload::ProfileInitialized { handle } => {
                if !on_ui {
                    return;
                }
                if let Some(profiles) = self.profiles() {
                    // Runs after the CEF callback frame returned: the handler's
                    // borrowed context is already gone.
                    profiles.mark_initialized(handle);
                }
            }
            TaskPayload::BeginCookieFlush { sequence, handle } => {
                if on_ui && let Some(flushes) = self.flushes.get().and_then(Weak::upgrade) {
                    flushes.begin_now(sequence, handle);
                }
            }
            TaskPayload::CookieManagerReady { sequence, handle } => {
                if on_ui && let Some(flushes) = self.flushes.get().and_then(Weak::upgrade) {
                    flushes.manager_ready(sequence, handle);
                }
            }
            TaskPayload::CookieFlushCompleted { sequence } => {
                if on_ui && let Some(flushes) = self.flushes.get().and_then(Weak::upgrade) {
                    flushes.completed(sequence);
                }
            }
            TaskPayload::EvalTimeout { id } => {
                if on_ui {
                    self.complete_eval(id, None, EvalOutcome::Err(EvalError::Timeout));
                }
            }
            TaskPayload::StartDownload { browser, url } => {
                if !on_ui {
                    return;
                }
                let native = {
                    let state = self.lock();
                    state
                        .browsers
                        .get(&browser)
                        .filter(|entry| {
                            !entry.cleanup_started
                                && !matches!(
                                    entry.session.snapshot().state,
                                    SessionState::Closed
                                        | SessionState::Closing
                                        | SessionState::CreateFailed
                                )
                        })
                        .and_then(|entry| entry.native.clone())
                };
                if let Some(host) = native
                    .as_ref()
                    .filter(|n| n.is_valid() != 0)
                    .and_then(|n| n.host())
                {
                    self.audit.record();
                    host.start_download(Some(&CefString::from(url.as_str())));
                }
            }
            TaskPayload::ConfirmDownload { id, destination } => {
                if !on_ui {
                    return;
                }
                if let Some(policy) = self.policy.get() {
                    self.host_requests.resolve_confirm_download(
                        id,
                        destination,
                        policy,
                        &self.audit,
                    );
                }
            }
            TaskPayload::CancelDownload { id } => {
                if on_ui {
                    self.host_requests.resolve_cancel_download(id, &self.audit);
                }
            }
            TaskPayload::PauseDownload { id } => {
                if on_ui {
                    self.host_requests.resolve_pause_download(id, &self.audit);
                }
            }
            TaskPayload::ResumeDownload { id } => {
                if on_ui {
                    self.host_requests.resolve_resume_download(id, &self.audit);
                }
            }
            TaskPayload::ResolveFileDialog { id, decision } => {
                if on_ui {
                    self.host_requests
                        .resolve_file_dialog(id, decision, &self.audit);
                }
            }
            TaskPayload::ResolveJsDialog { id, decision } => {
                if on_ui {
                    self.host_requests
                        .resolve_js_dialog(id, decision, &self.audit);
                }
            }
            TaskPayload::ResolvePermission { id, decision } => {
                if on_ui {
                    self.host_requests
                        .resolve_permission(id, decision, &self.audit);
                }
            }
            TaskPayload::ResolveAuth { id, decision } => {
                if on_ui {
                    self.host_requests.resolve_auth(id, decision, &self.audit);
                }
            }
            TaskPayload::ResolveCertificate { id, decision } => {
                if on_ui {
                    self.host_requests
                        .resolve_certificate(id, decision, &self.audit);
                }
            }
            TaskPayload::VisitProfileCookies {
                request_id,
                handle,
                url,
                include_http_only,
            } => {
                if let Some(cookies) = self.profile_cookies.get().and_then(Weak::upgrade) {
                    cookies.run_visit_cookies(on_ui, request_id, handle, url, include_http_only);
                }
            }
            TaskPayload::SetProfileCookie {
                request_id,
                handle,
                url,
                cookie,
            } => {
                if let Some(cookies) = self.profile_cookies.get().and_then(Weak::upgrade) {
                    cookies.run_set_cookie(on_ui, request_id, handle, url, cookie);
                }
            }
            TaskPayload::DeleteProfileCookies {
                request_id,
                handle,
                url,
                cookie_name,
            } => {
                if let Some(cookies) = self.profile_cookies.get().and_then(Weak::upgrade) {
                    cookies.run_delete_cookies(on_ui, request_id, handle, url, cookie_name);
                }
            }
            TaskPayload::ClearProfileHttpAuth { request_id, handle } => {
                if let Some(cookies) = self.profile_cookies.get().and_then(Weak::upgrade) {
                    cookies.run_clear_http_auth(on_ui, request_id, handle);
                }
            }
            TaskPayload::ClearProfileCertificateExceptions { request_id, handle } => {
                if let Some(cookies) = self.profile_cookies.get().and_then(Weak::upgrade) {
                    cookies.run_clear_certificate_exceptions(on_ui, request_id, handle);
                }
            }
            TaskPayload::CloseProfileConnections { request_id, handle } => {
                if let Some(cookies) = self.profile_cookies.get().and_then(Weak::upgrade) {
                    cookies.run_close_all_connections(on_ui, request_id, handle);
                }
            }
            TaskPayload::GetNavigationEntries {
                request_id,
                browser,
                current_only,
            } => {
                let native = if on_ui {
                    self.ready_browser_native(browser)
                } else {
                    None
                };
                self.nav_history.run_query(
                    on_ui,
                    request_id,
                    current_only,
                    native,
                    &self.audit,
                    &self.ui,
                );
            }
            TaskPayload::SetProfilePreference {
                request_id,
                handle,
                name,
                value,
            } => {
                if let Some(cookies) = self.profile_cookies.get().and_then(Weak::upgrade) {
                    cookies.run_set_preference(on_ui, request_id, handle, name, value);
                }
            }
            TaskPayload::SetProfileProxy {
                request_id,
                handle,
                proxy,
            } => {
                if let Some(cookies) = self.profile_cookies.get().and_then(Weak::upgrade) {
                    cookies.run_set_proxy(on_ui, request_id, handle, proxy);
                }
            }
            TaskPayload::PrintToPdf {
                id,
                destination,
                options,
            } => {
                let native = if on_ui {
                    self.ready_browser_native(id.browser)
                } else {
                    None
                };
                self.pdf_exports.run_print_to_pdf(
                    on_ui,
                    id,
                    destination,
                    options,
                    native,
                    &self.audit,
                    &self.ui,
                );
            }
            TaskPayload::AttachCdpObserver { browser } => {
                let Some(observer) = self.headless_cdp.take_pending_observer(browser) else {
                    return;
                };
                if let Some(host) = on_ui.then(|| self.ready_cdp_host(browser)).flatten() {
                    let _ = self.headless_cdp.attach_observer(
                        true,
                        browser,
                        &host,
                        observer,
                        &self.audit,
                    );
                }
            }
            TaskPayload::DetachCdpObserver { browser } => {
                self.headless_cdp.detach_browser(on_ui, browser);
            }
            TaskPayload::SendCdpMessage {
                browser,
                json_message,
            } => {
                if let Some(host) = on_ui.then(|| self.ready_cdp_host(browser)).flatten() {
                    let _ = self
                        .headless_cdp
                        .send_message(true, &host, &json_message, &self.audit);
                }
            }
            TaskPayload::ExecuteCdpMethod {
                id,
                method,
                params_json,
            } => {
                if let Some(host) = on_ui.then(|| self.ready_cdp_host(id.browser)).flatten() {
                    let _ = self.headless_cdp.execute_method(
                        true,
                        &host,
                        &method,
                        params_json.as_deref(),
                        id.message_id,
                        &self.audit,
                    );
                }
            }
            TaskPayload::StartUrlRequest { id, spec } => {
                if let Some(urls) = self.url_requests() {
                    urls.run_start(on_ui, id, spec, self);
                }
            }
            TaskPayload::CancelUrlRequest { id } => {
                if let Some(urls) = self.url_requests() {
                    urls.run_cancel(on_ui, id, false);
                }
            }
            TaskPayload::TimeoutUrlRequest { id } => {
                if let Some(urls) = self.url_requests() {
                    urls.run_cancel(on_ui, id, true);
                }
            }
            TaskPayload::DestroyNativeChildHwnd { browser, hwnd } => {
                if on_ui {
                    let expected_parent = self
                        .lock()
                        .browsers
                        .get(&browser)
                        .and_then(|entry| entry.native_hwnd.as_ref())
                        .map(|child| child.parent_hwnd);
                    if let Some(parent) = expected_parent {
                        self.audit.record();
                        let _ = crate::native_hwnd::destroy_native_child_hwnd(hwnd, parent);
                    }
                }
            }
            TaskPayload::ClosePopup { slot } => {
                if on_ui {
                    self.popups.close_slot_on_ui(self, slot);
                }
            }
            TaskPayload::PopupClientReleased { slot } => {
                if on_ui {
                    self.popups.on_client_released(slot);
                }
            }
            TaskPayload::NavigateMainFrame { browser, url } => {
                if on_ui {
                    let target = {
                        let state = self.lock();
                        if state.draining {
                            None
                        } else {
                            state.browsers.get(&browser).and_then(|entry| {
                                (!entry.cleanup_started
                                    && entry.session.snapshot().state == SessionState::Alive)
                                    .then(|| (entry.native.clone(), entry.client_state.clone()))
                            })
                        }
                    };
                    if let Some((Some(native), Some(client_state))) = target
                        && client_state.allows_navigation_for_script(&url, true)
                    {
                        client_state.approve_host_navigation(&url);
                        if native.is_valid() != 0
                            && let Some(frame) = native.main_frame()
                        {
                            self.audit.record();
                            frame.load_url(Some(&CefString::from(url.as_str())));
                        }
                    }
                }
            }
            TaskPayload::ReadFrameText {
                browser,
                kind,
                scope,
                max_bytes,
                reply,
            } => {
                crate::frame_text::run_frame_text_task(
                    self, on_ui, browser, kind, scope, max_bytes, reply,
                );
            }
            TaskPayload::ReadbackSharedTexture {
                browser: _,
                frame,
                reply,
            } => {
                if !on_ui || self.is_draining() {
                    reply.complete(Err(EngineError::Closed));
                    return;
                }
                reply.complete(crate::capture::readback_shared_texture_frame(frame.frame()));
            }
            TaskPayload::CaptureCdpScreenshot {
                browser,
                token,
                method_id,
                params_json,
            } => {
                let Some(observer) = self
                    .headless_cdp
                    .take_pending_transient_observer(browser, token)
                else {
                    return;
                };
                let fail = |obs: &Arc<dyn cef_rs_core::host_capabilities::CdpObserver>,
                            msg: &str| {
                    obs.on_method_result(cef_rs_core::host_capabilities::CdpMethodResult {
                        id: method_id,
                        success: false,
                        result_json: msg.to_string(),
                    });
                };
                let Some(host) = on_ui.then(|| self.ready_cdp_host(browser)).flatten() else {
                    fail(&observer, r#"{"error":"cdp host unavailable or disabled"}"#);
                    return;
                };
                if self
                    .headless_cdp
                    .attach_transient_screenshot_observer(
                        true,
                        browser,
                        token,
                        &host,
                        observer.clone(),
                        &self.audit,
                    )
                    .is_err()
                {
                    fail(
                        &observer,
                        r#"{"error":"failed to attach transient screenshot observer"}"#,
                    );
                    return;
                }
                if self
                    .headless_cdp
                    .execute_method(
                        true,
                        &host,
                        "Page.captureScreenshot",
                        params_json.as_deref(),
                        method_id.message_id,
                        &self.audit,
                    )
                    .is_err()
                {
                    self.headless_cdp
                        .detach_transient_observer(true, browser, token);
                    fail(
                        &observer,
                        r#"{"error":"failed to execute Page.captureScreenshot"}"#,
                    );
                }
            }
            TaskPayload::DetachCdpScreenshot { browser, token } => {
                self.headless_cdp
                    .detach_transient_observer(on_ui, browser, token);
            }
        }
    }
}
