use super::*;

impl UiRegistry {
    /// Callback-scoped strings and flags are already owned. Update the latest
    /// snapshot under the identity gate, then publish outside every state lock.
    pub(crate) fn navigation_event(&self, browser: BrowserId, event: BrowserEvent) {
        self.navigation_observation(browser, event, None);
    }

    pub(crate) fn navigation_observation(
        &self,
        browser: BrowserId,
        event: BrowserEvent,
        source_url: Option<String>,
    ) {
        let cancel_evals = matches!(
            &event,
            BrowserEvent::NavigationRequested {
                is_main_frame: true,
                ..
            } | BrowserEvent::LoadStarted {
                is_main_frame: true
            }
        );
        if cancel_evals {
            // A new main-frame document displaces any pending print identity.
            let mut state = self.lock();
            if let Some(entry) = state.browsers.get_mut(&browser) {
                entry.document_epoch = entry.document_epoch.saturating_add(1);
            }
        }
        let displaces_document = matches!(
            event,
            BrowserEvent::NavigationRequested { .. } | BrowserEvent::LoadStarted { .. }
        );
        if displaces_document {
            self.invalidate_native_menu(browser);
        }
        let accepted = {
            let mut state = self.lock();
            let accepted = state.browsers.get_mut(&browser).is_some_and(|entry| {
                let applied = entry
                    .session
                    .apply_navigation_observation(&event, source_url.as_deref());
                if applied && is_ux_event(&event) {
                    if entry.ux_events.len() >= MAX_UX_EVENTS {
                        entry.ux_events.pop_front();
                    }
                    entry.ux_events.push_back(event.clone());
                }
                applied
            });
            if accepted && displaces_document {
                // A confirmation outlives the originating menu. Invalidate it
                // even if no menu is attached; any frame may be its origin.
                self.prints.invalidate(browser, None);
            }
            accepted
        };
        if accepted {
            self.emit(browser, event);
        }
        if cancel_evals {
            self.cancel_browser_evals(browser, EvalError::Navigated);
            let caps = self.host_capabilities();
            self.host_requests
                .cancel_navigation_prompts_for_browser(browser, &self.audit, &caps);
        }
    }

    pub(crate) fn take_ux_events(&self, browser: BrowserId) -> Vec<BrowserEvent> {
        if browser.runtime() != self.runtime {
            return Vec::new();
        }
        let mut state = self.lock();
        let Some(entry) = state.browsers.get_mut(&browser) else {
            return Vec::new();
        };
        entry.ux_events.drain(..).collect()
    }

    pub(crate) fn take_view_events(&self, browser: BrowserId) -> Vec<BrowserEvent> {
        if browser.runtime() != self.runtime {
            return Vec::new();
        }
        let mut view_events = self
            .view_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(buf) = view_events.get_mut(&browser) else {
            return Vec::new();
        };
        let drained: Vec<BrowserEvent> = buf.events.drain(..).collect();
        if buf.terminal_emitted {
            view_events.remove(&browser);
        }
        drained
    }

    pub(crate) fn take_js_events(&self, browser: BrowserId) -> Vec<BrowserEvent> {
        if browser.runtime() != self.runtime {
            return Vec::new();
        }
        let mut state = self.lock();
        let Some(entry) = state.browsers.get_mut(&browser) else {
            return Vec::new();
        };
        let mut out: Vec<BrowserEvent> = entry.eval_events.drain(..).collect();
        out.extend(entry.js_messages.drain(..));
        out
    }

    pub(crate) fn submit_eval(
        &self,
        browser: BrowserId,
        executor: &Executor,
        script: String,
        frame_scope: JsFrameScope,
        timeout_ms: u64,
    ) -> Result<EvalRequestId, EngineError> {
        if browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        validate_script(&script).map_err(|_| EngineError::InvalidRequest)?;
        let timeout_ms = normalize_eval_timeout_ms(timeout_ms);
        let mut state = self.lock();
        if state.draining {
            return Err(EngineError::Closing);
        }
        let entry = state
            .browsers
            .get_mut(&browser)
            .ok_or(EngineError::Closed)?;
        if entry.cleanup_started {
            return Err(EngineError::Closing);
        }
        match entry.session.snapshot().state {
            SessionState::Alive => {}
            SessionState::Creating => return Err(EngineError::NotReady),
            SessionState::Closing => return Err(EngineError::Closing),
            SessionState::Closed | SessionState::CreateFailed => return Err(EngineError::Closed),
        }
        let id = self
            .lock_evals()
            .register(
                browser,
                entry.document_epoch,
                entry.js_bridge.max_pending_evals,
            )
            .map_err(|err| match err {
                EvalError::QueueFull => EngineError::Backpressure,
                _ => EngineError::InvalidRequest,
            })?;
        let command = BrowserCommand::EvaluateScript {
            id,
            script,
            frame_scope,
            timeout_ms,
        };
        let envelope = match entry.session.admit_command(command) {
            Ok(env) => env,
            Err(err) => {
                self.lock_evals().rollback(id);
                return Err(err);
            }
        };
        let cmd_id = envelope.id;
        if let Err(err) = executor.post(TaskPayload::Command(envelope)) {
            entry.session.cancel_command(cmd_id);
            self.lock_evals().rollback(id);
            return Err(err);
        }
        Ok(id)
    }

    pub(crate) fn handle_process_message(
        &self,
        browser: BrowserId,
        client_state: &BrowserClientState,
        frame: Option<&mut Frame>,
        message: &ProcessMessage,
    ) -> i32 {
        let Some(action) = crate::js_bridge_native::parse_renderer_process_message(
            browser,
            client_state,
            frame,
            message,
        ) else {
            return 0;
        };
        match action {
            crate::js_bridge_native::RendererIpcAction::PostMessage {
                origin,
                payload_json,
            } => {
                let event = BrowserEvent::JsMessageReceived {
                    origin,
                    payload_json,
                };
                let accepted = {
                    let mut state = self.lock();
                    if state.draining {
                        false
                    } else if let Some(entry) = state.browsers.get_mut(&browser)
                        && !entry.cleanup_started
                        && entry.session.snapshot().state == SessionState::Alive
                    {
                        if entry.js_messages.len() >= MAX_JS_MESSAGE_QUEUE_PER_BROWSER {
                            self.js_messages_dropped.fetch_add(1, Ordering::Relaxed);
                            false
                        } else {
                            entry.js_messages.push_back(event.clone());
                            true
                        }
                    } else {
                        false
                    }
                };
                if accepted {
                    self.emit(browser, event);
                }
                1
            }
            crate::js_bridge_native::RendererIpcAction::BinaryMessage {
                origin,
                channel,
                payload,
            } => {
                let event = BrowserEvent::BinaryMessageReceived {
                    origin,
                    channel,
                    payload,
                };
                let accepted = {
                    let mut state = self.lock();
                    if state.draining {
                        false
                    } else if let Some(entry) = state.browsers.get_mut(&browser)
                        && !entry.cleanup_started
                        && entry.session.snapshot().state == SessionState::Alive
                    {
                        if entry.js_messages.len() >= MAX_JS_MESSAGE_QUEUE_PER_BROWSER {
                            self.js_messages_dropped.fetch_add(1, Ordering::Relaxed);
                            false
                        } else {
                            entry.js_messages.push_back(event.clone());
                            true
                        }
                    } else {
                        false
                    }
                };
                if accepted {
                    self.emit(browser, event);
                }
                1
            }
            crate::js_bridge_native::RendererIpcAction::EvalResponse { id, outcome } => {
                let expected_epoch = {
                    let state = self.lock();
                    if state.draining {
                        None
                    } else {
                        state
                            .browsers
                            .get(&browser)
                            .filter(|e| {
                                !e.cleanup_started
                                    && matches!(
                                        e.session.snapshot().state,
                                        SessionState::Alive | SessionState::Closing
                                    )
                            })
                            .map(|e| e.document_epoch)
                    }
                };
                if let Some(epoch) = expected_epoch {
                    self.complete_eval(id, Some(epoch), outcome);
                } else {
                    self.complete_eval(id, Some(0), outcome);
                }
                1
            }
            crate::js_bridge_native::RendererIpcAction::RenderEvent {
                event,
                required_ext_bit,
            } => {
                if !self.is_draining() && client_state.wants_extended_event(required_ext_bit) {
                    self.navigation_event(browser, event);
                }
                1
            }
        }
    }

    pub(crate) fn renderer_event(&self, browser: BrowserId, event: BrowserEvent) {
        let terminated = matches!(event, BrowserEvent::RendererTerminated { .. });
        if terminated {
            self.invalidate_native_menu(browser);
            self.request_auxiliary_close(Some(browser), None);
            self.close_child_popups(Some(browser), false);
        }
        let accepted = {
            let mut state = self.lock();
            let draining = state.draining;
            state.browsers.get_mut(&browser).and_then(|entry| {
                if entry.cleanup_started || !entry.session.apply_renderer_event(&event) {
                    return None;
                }
                entry.sync_fast_mouse_ready(draining);
                let wake = if matches!(event, BrowserEvent::RendererTerminated { .. }) {
                    self.prints.invalidate(browser, None);
                    // Keep the last VIEW visibly stale, retire POPUP and revoke
                    // every capture token issued before the actual fault.
                    entry.store.invalidate(SurfaceKind::View).ok().flatten()
                } else {
                    None
                };
                Some((entry.store.clone(), wake))
            })
        };
        if let Some((store, wake)) = accepted {
            wake_frames(&store, &self.ui, wake);
            // Lifecycle/navigation event wakes remain independent of frame data.
            self.emit(browser, event);
            if terminated {
                self.cancel_browser_evals(browser, EvalError::RendererTerminated);
                let caps = self.host_capabilities();
                self.host_requests
                    .cancel_non_download_for_browser(browser, &self.audit, &caps);
            }
        }
    }

    /// IO-side denial reporting is bounded to one queued marker per browser.
    /// No host event sink or UI state is called from a synchronous IO decision.
    pub(crate) fn note_policy_denial(&self, browser: BrowserId, action: PolicyAction) {
        let post = {
            let mut state = self.lock();
            let Some(entry) = state.browsers.get_mut(&browser) else {
                return;
            };
            if entry.cleanup_started
                || matches!(
                    entry.session.snapshot().state,
                    SessionState::Closed | SessionState::CreateFailed
                )
            {
                return;
            }
            entry.policy_pending.insert(action);
            if entry.policy_posted {
                false
            } else {
                entry.policy_posted = true;
                true
            }
        };
        if post
            && self.executor().is_none_or(|executor| {
                executor
                    .post_while_draining(TaskPayload::PolicyEvents { browser })
                    .is_err()
            })
            && let Some(entry) = self.lock().browsers.get_mut(&browser)
        {
            entry.policy_posted = false;
        }
    }

    pub(in crate::registry) fn flush_policy_events(&self, browser: BrowserId) {
        let actions = {
            let mut state = self.lock();
            let Some(entry) = state.browsers.get_mut(&browser) else {
                return;
            };
            entry.policy_posted = false;
            if entry.cleanup_started
                || matches!(
                    entry.session.snapshot().state,
                    SessionState::Closed | SessionState::CreateFailed
                )
            {
                entry.policy_pending.clear();
                return;
            }
            std::mem::take(&mut entry.policy_pending)
        };
        for action in actions {
            self.emit(browser, BrowserEvent::PolicyDenied { action });
        }
    }

    /// A paint callback arrived but its bytes could not be retained. Report it
    /// instead of silently keeping the previous frame.
    pub(crate) fn capture_failed(&self, browser: BrowserId, error: EngineError) {
        let live = self.lock().browsers.get(&browser).is_some_and(|entry| {
            !entry.cleanup_started
                && !entry.store.is_closed()
                && !matches!(
                    entry.session.snapshot().state,
                    SessionState::Closed | SessionState::CreateFailed
                )
        });
        if live {
            let code = match &error {
                EngineError::Capture { code, .. } | EngineError::Backend { code } => *code,
                _ => None,
            };
            self.record_diagnostic(cef_rs_core::ports::DiagnosticEvent::new(
                Some(browser),
                cef_rs_core::ports::DiagnosticLevel::Error,
                cef_rs_core::ports::DiagnosticKind::Capture,
                code,
                format!("capture failed: {error:?}"),
            ));
            self.emit(browser, BrowserEvent::CaptureFailed(error));
        }
    }

    pub(crate) fn note_software_frame(&self) {
        self.frame_count.fetch_add(1, Ordering::AcqRel);
        self.observed.store(1, Ordering::Release);
    }

    pub(crate) fn note_d3d11_frame(&self) {
        self.frame_count.fetch_add(1, Ordering::AcqRel);
        self.observed.store(2, Ordering::Release);
    }

    pub(crate) fn recovery_diagnostics(
        &self,
        browser: BrowserId,
    ) -> Result<crate::resize::FrameRecoveryDiagnostics, EngineError> {
        if browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        let recovery = self
            .lock()
            .browsers
            .get(&browser)
            .ok_or(EngineError::Closed)?
            .recovery
            .clone();
        Ok(recovery
            .map(|state| state.diagnostics())
            .unwrap_or_default())
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn frame_probe_state(
        &self,
        browser: BrowserId,
    ) -> Option<crate::test_support::FrameProbeState> {
        let (client, retired) = {
            let state = self.lock();
            let entry = state.browsers.get(&browser)?;
            (entry.client_state.clone(), entry.frame_probe_final.clone())
        };
        client.map(|client| client.frame_probe_state()).or(retired)
    }
    pub(crate) fn schedule_resize(&self, browser: BrowserId, delay_ms: i64) {
        let recovery = {
            let state = self.lock();
            if state.draining {
                return;
            }
            state
                .browsers
                .get(&browser)
                .filter(|entry| {
                    entry.session.snapshot().is_ready()
                        && !entry.cleanup_started
                        && !entry.store.is_closed()
                })
                .and_then(|entry| entry.recovery.clone())
        };
        let Some(recovery) = recovery else {
            return;
        };
        let Some(ticket) = recovery.schedule() else {
            return;
        };
        let posted = {
            // Serialize the final admission/post return with the same shutdown
            // cutpoint as ordinary commands; post never executes inline.
            let state = self.lock();
            if state.draining
                || !state.browsers.get(&browser).is_some_and(|entry| {
                    entry.session.snapshot().is_ready()
                        && !entry.cleanup_started
                        && !entry.store.is_closed()
                })
            {
                Err(EngineError::Closing)
            } else {
                self.executor()
                    .ok_or(EngineError::Closed)
                    .and_then(|executor| {
                        executor
                            .post_delayed(TaskPayload::ResizeRefresh { browser, ticket }, delay_ms)
                    })
            }
        };
        if let Err(error) = posted {
            if matches!(error, EngineError::Closing | EngineError::Closed) {
                recovery.post_cancelled(ticket);
            } else {
                recovery.post_failed(ticket);
                self.capture_failed(browser, error);
            }
        }
    }
    pub(in crate::registry) fn resize_tick(
        &self,
        browser: BrowserId,
        ticket: crate::resize::ResizeTicket,
    ) {
        let (recovery, native) = {
            let state = self.lock();
            let Some(entry) = state.browsers.get(&browser) else {
                return;
            };
            let Some(recovery) = entry.recovery.clone() else {
                return;
            };
            let native = (!state.draining
                && entry.session.snapshot().is_ready()
                && !entry.cleanup_started
                && !entry.store.is_closed())
            .then(|| entry.native.clone())
            .flatten();
            (recovery, native)
        };
        if native.is_none() {
            recovery.cancel(false);
        }
        let tick = recovery.begin_tick(ticket, std::time::Instant::now());
        if tick.request
            && let Some(native) = native
        {
            self.audit.record();
            if let Some(host) = native.host() {
                recovery.note_invalidate(
                    std::time::Instant::now(),
                    crate::executor::current_thread_id(),
                );
                self.audit.record();
                host.invalidate(PaintElementType::VIEW);
            }
        }
        if tick.exhausted {
            #[cfg(feature = "test-support")]
            self.capture_failed(
                browser,
                EngineError::Capture {
                    kind: cef_rs_core::ports::CaptureFailureKind::ResizeExhausted,
                    code: None,
                },
            );
        }
        if tick.needs_another {
            self.schedule_resize(browser, 100);
        }
    }

    pub(crate) fn capture_diagnostics(
        &self,
        browser: BrowserId,
    ) -> Result<crate::capture::CaptureDiagnostics, EngineError> {
        if browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        let capture = self
            .lock()
            .browsers
            .get(&browser)
            .ok_or(EngineError::Closed)?
            .capture
            .clone();
        Ok(capture
            .map(|capture| capture.diagnostics())
            .unwrap_or_default())
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn probe_arm_view_copy_timing(&self, browser: BrowserId) -> Result<(), EngineError> {
        if browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        let capture = {
            let state = self.lock();
            if state.draining {
                return Err(EngineError::Closing);
            }
            state
                .browsers
                .get(&browser)
                .filter(|entry| !entry.cleanup_started && entry.session.snapshot().is_ready())
                .and_then(|entry| entry.capture.clone())
                .ok_or(EngineError::Closed)?
        };
        capture.arm_view_copy_timing()
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn probe_view_copy_samples(
        &self,
        browser: BrowserId,
    ) -> Option<Vec<crate::test_support::ViewCopySample>> {
        if browser.runtime() != self.runtime {
            return None;
        }
        let capture = self.lock().browsers.get(&browser)?.capture.clone()?;
        capture.view_copy_samples()
    }

    pub(crate) fn frame_count(&self) -> u64 {
        self.frame_count.load(Ordering::Acquire)
    }

    pub(crate) fn observed_backend(&self) -> Option<RenderPreference> {
        match self.observed.load(Ordering::Acquire) {
            1 => Some(RenderPreference::SoftwareRequired),
            2 => Some(RenderPreference::D3d11Required),
            _ => None,
        }
    }
}
