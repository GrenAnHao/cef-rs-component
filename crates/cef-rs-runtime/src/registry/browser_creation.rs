use super::*;

impl UiRegistry {
    pub(crate) fn ready_browser_native(&self, browser: BrowserId) -> Option<Browser> {
        let state = self.lock();
        state
            .browsers
            .get(&browser)
            .filter(|entry| !entry.cleanup_started && entry.session.snapshot().is_ready())
            .and_then(|entry| entry.native.as_ref().map(|arc| (**arc).clone()))
    }

    pub(in crate::registry) fn ready_cdp_host(&self, browser: BrowserId) -> Option<BrowserHost> {
        let native = {
            let state = self.lock();
            state
                .browsers
                .get(&browser)
                .filter(|entry| {
                    entry.headless_cdp_enabled
                        && !entry.cleanup_started
                        && entry.session.snapshot().is_ready()
                })
                .and_then(|entry| entry.native.clone())
        }?;
        (native.is_valid() != 0).then(|| native.host()).flatten()
    }

    pub(in crate::registry) fn create_now(
        self: &Arc<Self>,
        browser: BrowserId,
        config: BrowserConfig,
    ) {
        let target_luid = self.target_adapter_luid();
        let export_mode = config.options.shared_texture_export;
        self.create_now_with_capture(
            browser,
            config,
            0xFFFF_FFFF,
            move |capture, backend, accel| {
                capture.prepare_with_export_options(backend, accel, false, target_luid, export_mode)
            },
        );
    }

    pub(in crate::registry) fn create_now_with_capture(
        self: &Arc<Self>,
        browser: BrowserId,
        config: BrowserConfig,
        background_color: u32,
        prepare_capture: impl FnOnce(
            &crate::capture::CaptureEndpoint,
            RenderPreference,
            bool,
        ) -> Result<bool, EngineError>,
    ) {
        let (store, viewport, draining) = {
            let state = self.lock();
            let Some(entry) = state.browsers.get(&browser) else {
                return;
            };
            if entry.session.snapshot().state != SessionState::Creating {
                return;
            }
            (entry.store.clone(), entry.viewport.clone(), state.draining)
        };
        if draining {
            // The host accepted the create before drainage began. Do not issue a
            // new native browser during shutdown; the instance is terminal.
            self.reject_create(browser, EngineError::Closing);
            return;
        }
        // A browser is never bound to an implicit fallback context: the selected
        // profile must be Ready on the UI sequence, and its durable context is
        // the only one passed to CEF. `None` was already normalized to the
        // explicit default handle by the runtime, so a missing handle here is a
        // rejected instance, never a silent fallback. The clone stays
        // task-local and is dropped after the native call.
        let Some(profile) = config.profile else {
            self.reject_create(browser, EngineError::NotReady);
            return;
        };
        let Some(profiles) = self.profiles() else {
            self.reject_create(browser, EngineError::NotReady);
            return;
        };
        if profiles.state_of(profile).ok() != Some(cef_rs_core::profiles::ProfileState::Ready) {
            self.reject_create(browser, EngineError::NotReady);
            return;
        }
        let Some(mut request_context) = profiles.context_for(profile) else {
            self.reject_create(browser, EngineError::NotReady);
            return;
        };
        let (ax_tree, cursor_slot, native_context_menu, routing) = {
            // Mark the in-flight native creation before issuing it so a close
            // racing this task waits for OnAfterCreated instead of retiring the
            // instance as if no native browser existed. Re-check the state: a
            // close task could have retired this instance between the two locks.
            let mut state = self.lock();
            let Some(entry) = state.browsers.get_mut(&browser) else {
                return;
            };
            if entry.session.snapshot().state != SessionState::Creating || entry.create_issued {
                return;
            }
            entry.create_issued = true;
            (
                entry.ax_tree.clone(),
                entry.cursor_slot.clone(),
                entry.native_context_menu.clone(),
                entry.routing.clone(),
            )
        };
        let Some(policy) = self.policy() else {
            self.reject_create(browser, EngineError::PolicyDenied);
            return;
        };
        let client_state = Arc::new(
            BrowserClientState::new(
                browser,
                viewport,
                store,
                self.frames.clone(),
                self.ui.clone(),
                Arc::downgrade(self),
                policy,
                &config.initial_url,
            )
            .with_options(config.options.clone())
            .with_accessibility(ax_tree)
            .with_cursor_slot(cursor_slot)
            .with_native_context_menu(native_context_menu)
            .with_routing(routing),
        );
        let native_cfg = config.options.surface_mode.native_child_hwnd();
        if let Some(ref cfg) = native_cfg
            && !crate::native_hwnd::is_valid_window(cfg.parent_hwnd)
        {
            self.reject_create(browser, EngineError::InvalidRequest);
            return;
        }
        if native_cfg.is_none()
            && let Some(parent_hwnd) = config.options.parent_hwnd
            && !crate::native_hwnd::is_valid_window(parent_hwnd)
        {
            self.reject_create(browser, EngineError::InvalidRequest);
            return;
        }
        if let Some(entry) = self.lock().browsers.get_mut(&browser) {
            entry.capture = native_cfg.is_none().then(|| client_state.capture.clone());
            entry.recovery = Some(client_state.recovery.clone());
            entry.client_state = Some(client_state.clone());
        }
        let shared_texture_enabled = if native_cfg.is_none() {
            match prepare_capture(
                &client_state.capture,
                config.render_preference,
                config.options.accelerated_osr,
            ) {
                Ok(shared) => shared,
                Err(error) => {
                    self.reject_create(browser, error);
                    return;
                }
            }
        } else {
            false
        };
        // Every browser needs its own client/handler set; reusing one would mix
        // paint and lifecycle callbacks.
        let mut client =
            BrowserClientBuilder::build_for_surface(client_state.clone(), native_cfg.is_some());
        let window_info = match native_cfg {
            Some(ref cfg) => crate::native_hwnd::build_child_window_info(cfg),
            None => crate::native_hwnd::build_offscreen_window_info(
                config.options.parent_hwnd,
                shared_texture_enabled,
            ),
        };
        let settings = build_browser_settings(&config.options, background_color);
        let repo_settings = client_state.policy.js_repository_settings();
        let mut extra_info = crate::js_bridge_native::build_browser_extra_info(
            browser,
            &config.options,
            &client_state.policy.rules,
            client_state.policy.js_bridge_allow_subframes(),
            client_state.policy.take_next_browser_legacy_binding(),
            repo_settings.as_ref(),
        );
        let url = CefString::from(config.initial_url.as_str());
        if client_state.capture.is_abandoned() {
            self.reject_create(browser, EngineError::Closed);
            return;
        }
        if self.is_draining() {
            self.reject_create(browser, EngineError::Closing);
            return;
        }
        self.audit.record();
        let accepted = browser_host_create_browser(
            Some(&window_info),
            Some(&mut client),
            Some(&url),
            Some(&settings),
            extra_info.as_mut(),
            Some(&mut request_context),
        );
        // The task-local reference is not needed after the call; the profile
        // table keeps its own until the pre-shutdown release.
        drop(request_context);
        // Our wrapper reference is not needed after the call; CEF holds its own.
        drop(client);
        if accepted == 0 {
            // Terminal: no native browser will ever arrive for this instance.
            self.reject_create(browser, EngineError::Backend { code: None });
            return;
        }
        let mut state = self.lock();
        if let Some(entry) = state.browsers.get_mut(&browser)
            && entry.session.snapshot().state == SessionState::Creating
        {
            // Handler state was registered before issuing native creation, so
            // synchronous callbacks and later host data navigation share it.
            entry.session.accept_create_request();
        }
    }

    /// Serializes reservation and asynchronous post with close intent. Native
    /// command execution happens only in a later UI task, outside this lock.
    pub(in crate::registry) fn submit_command(
        &self,
        browser: BrowserId,
        executor: &Executor,
        command: BrowserCommand,
    ) -> Result<CommandId, EngineError> {
        if browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        if let BrowserCommand::ResolveBeforeUnload { request, allow } = command {
            return self.submit_before_unload_response(browser, executor, request, allow);
        }
        if let BrowserCommand::FinishOutboundDrag(finish) = command {
            return self.submit_outbound_drag_finish(browser, executor, finish);
        }
        if let BrowserCommand::FinishOsrDrag(finish) = command {
            return self.submit_osr_drag_finish(browser, executor, finish);
        }
        if matches!(&command, BrowserCommand::EvaluateScript { id, .. } if !self.eval_is_pending(*id))
        {
            return Err(EngineError::InvalidRequest);
        }
        if let BrowserCommand::ResetInput(reason) = command {
            let mut state = self.lock();
            let entry = state
                .browsers
                .get_mut(&browser)
                .ok_or(EngineError::Closed)?;
            // The slot is cleared here so the outside-lock wake can carry the
            // cleared revision; `queue_reset` clears it again as the shared
            // admission point for every other reset reason (a no-op here).
            let ime_cleared = entry.ime.invalidate();
            let result = Self::queue_reset(browser, entry, executor, reason)
                .and_then(|id| Self::retry_reset(entry, executor, id));
            drop(state);
            if ime_cleared {
                let _ = self.ui.wake();
            }
            return result;
        }
        if let BrowserCommand::SetViewport(viewport) = &command {
            pixel_extent(viewport.width, viewport.height, viewport.scale)
                .map_err(|_| EngineError::InvalidRequest)?;
        }
        if let BrowserCommand::SetNativeBounds(rect) = &command {
            rect.validate().map_err(|_| EngineError::InvalidRequest)?;
        }
        if matches!(
            &command,
            BrowserCommand::SetFocus(false) | BrowserCommand::SetVisible(false)
        ) {
            // Focus/visibility loss ends the usable composition geometry even
            // before the reset completion runs. Own lock, wake after it.
            self.invalidate_ime(browser);
        }
        match &command {
            BrowserCommand::Navigate(url) => {
                if let Some(policy) = self.policy()
                    && !policy.rules.allows_host_navigation(url)
                    && !policy.allows_chrome_internal_url(url)
                {
                    policy.deny(Some(browser), PolicyAction::Navigation);
                    return Err(EngineError::PolicyDenied);
                }
            }
            BrowserCommand::LoadUrlWithPostData { url, .. } => {
                if let Some(policy) = self.policy()
                    && !policy.rules.allows_host_navigation(url)
                {
                    policy.deny(Some(browser), PolicyAction::Navigation);
                    return Err(EngineError::PolicyDenied);
                }
            }
            _ => {}
        }
        let mut state = self.lock();
        if state.draining && !matches!(&command, BrowserCommand::Input(_)) {
            return Err(EngineError::Closing);
        }
        let draining = state.draining;
        let entry = state
            .browsers
            .get_mut(&browser)
            .ok_or(EngineError::Closed)?;
        let is_native_child = entry.session.surface_mode().is_native_child_hwnd();
        let ime_revision = entry.ime.revision();
        if !is_native_child
            && entry.session.snapshot().state == SessionState::Alive
            && matches!(
                &command,
                BrowserCommand::SetFocus(false) | BrowserCommand::SetVisible(false)
            )
        {
            let _ = Self::queue_reset(browser, entry, executor, InputResetReason::FocusLost);
        }
        let is_input = matches!(&command, BrowserCommand::Input(_));
        let is_touch = matches!(&command, BrowserCommand::TouchEvent(_));
        let is_drag_target = matches!(&command, BrowserCommand::DragTarget(_));
        let affects_attempt = is_input
            || is_touch
            || is_drag_target
            || matches!(&command, BrowserCommand::MouseClick(_))
            || (!is_native_child && matches!(&command, BrowserCommand::SetFocus(true)));
        let validation_error = match &command {
            BrowserCommand::Input(event) => crate::input::validate_native_input(event).err(),
            BrowserCommand::TouchEvent(touch) => touch.validate_and_normalize().err(),
            BrowserCommand::DragTarget(cmd) => cmd.validate().err(),
            _ => None,
        };
        let invalid_epoch = matches!(&command, BrowserCommand::Input(event) if event.epoch != entry.session.input_epoch());
        let result = if let Some(error) = validation_error {
            Err(error)
        } else if draining {
            Err(EngineError::Closing)
        } else if is_input && (entry.session.input_reset_pending() || invalid_epoch) {
            Err(EngineError::Closing)
        } else if entry.session.input_reset_pending()
            && (matches!(
                &command,
                BrowserCommand::MouseClick(_)
                    | BrowserCommand::TouchEvent(_)
                    | BrowserCommand::DragTarget(_)
            ) || (!is_native_child && matches!(&command, BrowserCommand::SetFocus(true))))
        {
            Err(EngineError::Closing)
        } else {
            entry.session.admit_command(command)
        };
        let envelope = match result {
            Ok(envelope) => envelope,
            Err(error) => {
                if affects_attempt {
                    entry.input_shadow.rejected = entry.input_shadow.rejected.saturating_add(1);
                    if let Some(input) = entry.input.as_mut() {
                        input.rejected = entry.input_shadow.rejected;
                    }
                }
                if is_input {
                    // A full normal lane is a retry opportunity, not a cleanup cutpoint.
                    // Stale epochs and an existing cutpoint cannot advance it again.
                    if entry.session.snapshot().state == SessionState::Alive
                        && !invalid_epoch
                        && !matches!(&error, EngineError::Backpressure | EngineError::Closing)
                    {
                        let _ =
                            Self::queue_reset(browser, entry, executor, InputResetReason::Rejected);
                    }
                }
                let ime_changed = entry.ime.revision() != ime_revision;
                drop(state);
                if ime_changed {
                    let _ = self.ui.wake();
                }
                return Err(error);
            }
        };
        let affects_input = is_input
            || is_touch
            || is_drag_target
            || matches!(&envelope.command, BrowserCommand::MouseClick(_))
            || (!is_native_child && matches!(&envelope.command, BrowserCommand::SetFocus(true)));
        if affects_input {
            entry.input_outstanding.insert(envelope.id.sequence);
            entry
                .input_mouse_cuts
                .insert(envelope.id.sequence, entry.fast_mouse.current_order());
        }
        if is_input {
            entry.input_shadow.admitted = entry.input_shadow.admitted.saturating_add(1);
            if let Some(input) = entry.input.as_mut() {
                input.admitted = entry.input_shadow.admitted;
            }
        }
        if matches!(&envelope.command, BrowserCommand::SetZoomLevel(_)) {
            entry.fast_zoom.clear_pending();
        }
        let id = envelope.id;
        // Holding the same state lock through post's return orders accepted
        // sequence numbers with the close cutpoint. post_task never executes
        // this command inline or waits for its UI execution.
        if let Err(error) = executor.post(TaskPayload::Command(envelope)) {
            entry.session.cancel_command(id);
            if affects_input {
                entry.input_outstanding.remove(&id.sequence);
                entry.input_mouse_cuts.remove(&id.sequence);
                entry.input_shadow.rejected = entry.input_shadow.rejected.saturating_add(1);
                if let Some(input) = entry.input.as_mut() {
                    input.rejected = entry.input_shadow.rejected;
                }
            }
            if is_input {
                let _ = Self::queue_reset(browser, entry, executor, InputResetReason::Rejected);
            }
            let ime_changed = entry.ime.revision() != ime_revision;
            drop(state);
            if ime_changed {
                let _ = self.ui.wake();
            }
            return Err(error);
        }
        let ime_changed = entry.ime.revision() != ime_revision;
        drop(state);
        if ime_changed {
            let _ = self.ui.wake();
        }
        Ok(id)
    }
}
