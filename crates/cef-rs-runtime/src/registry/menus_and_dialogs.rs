use super::*;

impl UiRegistry {
    pub(crate) fn configure_context_menus(
        &self,
        config: crate::ContextMenuConfig,
    ) -> Result<(), EngineError> {
        let state = self.lock();
        if state.draining {
            return Err(EngineError::Closed);
        }
        self.menu_bridge.configure(config, || {
            self.menus.configure(config.capacity, config.model_limits)
        })
    }
    pub(crate) fn bind_context_menu(
        self: &Arc<Self>,
        target: cef_rs_core::ports::ContextMenuTarget,
    ) -> Result<crate::ContextMenuRegistration, EngineError> {
        let snapshot = target
            .lease
            .snapshot()
            .map_err(|_| EngineError::InvalidRequest)?;
        let browser = snapshot.binding.browser;
        if snapshot.retired
            || snapshot.faulted
            || snapshot.binding.window == 0
            || browser.runtime() != self.runtime
        {
            return Err(EngineError::InvalidRequest);
        }
        let state = self.lock();
        let entry = state.browsers.get(&browser).ok_or(EngineError::Closed)?;
        if state.draining
            || entry.cleanup_started
            || !matches!(
                entry.session.snapshot().state,
                SessionState::Creating | SessionState::Alive
            )
        {
            return Err(EngineError::Closed);
        }
        let (binding, old) = self.menu_bridge.bind(
            browser,
            &target,
            self.menus.pending_for(browser) == 0
                && self.sources.pending_for(browser) == 0
                && self.finds.pending_for(browser) == 0
                && !self.prints.pending_for(browser)
                && self.devtools.pending_for(browser) == 0,
        )?;
        drop(state);
        drop(old); // Arbitrary host sink destruction must be outside lifecycle gate too.
        Ok(crate::ContextMenuRegistration {
            binding,
            registry: Arc::downgrade(self),
        })
    }
    pub(crate) fn post_menu_retirement(
        &self,
        browser: BrowserId,
        serial: u64,
    ) -> Result<(), EngineError> {
        // Record intent even if posting fails; never discard a live operation.
        if let Some(registration) = std::num::NonZeroU64::new(serial) {
            self.prints.invalidate(browser, Some(registration));
        }
        self.request_auxiliary_close(Some(browser), Some(serial));
        let result = self
            .executor()
            .ok_or(EngineError::Closed)?
            .post(TaskPayload::RetireMenuBinding { browser, serial });
        if let Err(e) = &result {
            if let Some(b) = self.menu_bridge.get(browser).filter(|b| b.serial == serial) {
                b.note(|s| s.post_failures += 1);
                b.fail(format!("menu retirement post refused: {e:?}"));
            }
        }
        result.map(|_| ())
    }
    pub(crate) fn post_menu_response(
        &self,
        id: cef_rs_core::menu::ContextMenuRequestId,
        scope: &Arc<crate::menu_bridge::Scope>,
        response: cef_rs_core::menu::ContextMenuResponse,
    ) -> Result<(), EngineError> {
        if matches!(
            response,
            cef_rs_core::menu::ContextMenuResponse::Select { .. }
        ) {
            if !scope.admission()
                || self.snapshot(id.browser).state != SessionState::Alive
                || self.is_draining()
            {
                return Err(EngineError::InvalidRequest);
            }
        }
        let executor = self.executor().ok_or(EngineError::Closed)?;
        let ticket = self.menus.reserve_response(
            id,
            scope.stamp.binding(),
            scope.stamp.revision(),
            response,
        )?;
        if let Err(e) = executor.post(TaskPayload::MenuReply(ticket)) {
            self.menus.rollback(ticket);
            if let Some(b) = scope.registration.upgrade() {
                b.note(|s| s.post_failures += 1);
                b.fail(format!("menu response post refused: {e:?}"));
            }
            return Err(e);
        }
        Ok(())
    }
    pub(crate) fn menu_audit(&self) -> &NativeAudit {
        &self.audit
    }
    pub(crate) fn menu_wake(&self) -> Result<(), EngineError> {
        self.ui.wake()
    }
    pub(crate) fn menu_native_matches(&self, browser: BrowserId, native: &Browser) -> bool {
        let current = {
            let s = self.lock();
            s.browsers
                .get(&browser)
                .filter(|e| {
                    !s.draining
                        && !e.cleanup_started
                        && e.session.snapshot().state == SessionState::Alive
                })
                .and_then(|e| e.native.clone())
        };
        current.is_some_and(|current| {
            let mut current = current.as_ref().clone();
            self.audit.record();
            native.is_valid() != 0 && native.is_same(Some(&mut current)) != 0
        })
    }
    pub(crate) fn menu_original_frame(
        &self,
        scope: &crate::menu_bridge::Scope,
    ) -> Option<(Browser, cef::Frame)> {
        let native = {
            let s = self.lock();
            s.browsers
                .get(&scope.browser)
                .filter(|e| {
                    !s.draining
                        && !e.cleanup_started
                        && e.session.snapshot().state == SessionState::Alive
                })
                .and_then(|e| e.native.clone())
        }?;
        let native = native.as_ref().clone();
        self.audit.record();
        if native.is_valid() == 0 || native.identifier() != scope.native_id {
            return None;
        }
        let id = cef::CefString::from(scope.frame_id.as_str());
        self.audit.record();
        let frame = native.frame_by_identifier(Some(&id))?;
        if !self.menu_original_frame_valid(scope, &native, &frame) {
            return None;
        }
        Some((native, frame))
    }
    pub(crate) fn menu_original_frame_valid(
        &self,
        scope: &crate::menu_bridge::Scope,
        native: &Browser,
        frame: &cef::Frame,
    ) -> bool {
        use cef::ImplFrame;
        if self.is_draining() || self.snapshot(scope.browser).state != SessionState::Alive {
            return false;
        }
        self.audit.record();
        if native.is_valid() == 0
            || native.identifier() != scope.native_id
            || frame.is_valid() == 0
            || frame.is_focused() == 0
        {
            return false;
        }
        self.audit.record();
        let Some(mut owner) = frame.browser() else {
            return false;
        };
        if native.is_same(Some(&mut owner)) == 0 {
            return false;
        }
        crate::menu_model::read_userfree(&frame.identifier(), scope.frame_id.len())
            .is_ok_and(|id| id == scope.frame_id)
    }
    pub(crate) fn invalidate_native_menu(&self, browser: BrowserId) {
        if let Some(b) = self.menu_bridge.get(browser) {
            b.advance();
            let _ = self.sources.cancel(Some(browser), Some(b.serial), None);
            self.cancel_finds(Some(browser), Some(b.serial));
            if let Some(work) = self.menus.take_browser(browser) {
                work.cancel(&self.audit);
            }
        }
    }

    pub(crate) fn dialog_stats(&self) -> (u64, u64, u64, u64) {
        (
            self.dialog_requested.load(Ordering::Acquire),
            self.dialog_answered.load(Ordering::Acquire),
            self.dialog_invalidated.load(Ordering::Acquire),
            self.dialog_timeouts.load(Ordering::Acquire),
        )
    }

    pub(in crate::registry) fn before_unload_status(
        &self,
        browser: BrowserId,
    ) -> Option<(Option<ClosePromptCut>, bool)> {
        let mut state = self.lock();
        let entry = state.browsers.get_mut(&browser)?;
        let phase = entry.session.snapshot().state;
        if entry.cleanup_started
            || matches!(phase, SessionState::Closed | SessionState::CreateFailed)
        {
            return None;
        }
        let force = entry.close_mode == Some(CloseMode::Force);
        let cut = (phase == SessionState::Closing && !force).then(|| {
            entry
                .close_prompt_cut
                .get_or_insert_with(ClosePromptCut::default)
                .clone()
        });
        Some((cut, force))
    }

    pub(crate) fn before_unload(
        &self,
        browser: BrowserId,
        is_reload: bool,
        callback: JsdialogCallback,
    ) {
        self.dialog_requested.fetch_add(1, Ordering::Relaxed);
        let Some((close_cut, force)) = self.before_unload_status(browser) else {
            self.audit.record();
            callback.cont(0, None);
            return;
        };
        if force {
            // Initial Force can still invoke this handler in the fixed Alloy
            // implementation. Do not publish a blocking host question.
            self.audit.record();
            callback.cont(1, None);
            self.dialog_answered.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let request =
            match self
                .dialogs
                .insert(browser, callback, close_cut, std::time::Instant::now())
            {
                Ok(request) => request,
                Err(callback) => {
                    self.audit.record();
                    callback.cont(0, None);
                    return;
                }
            };
        if !self.schedule_dialog_sweep(request) {
            if let Some(pending) = self.dialogs.take(request) {
                self.finish_dialog(pending, false);
            }
            return;
        }
        if self.emit(
            browser,
            BrowserEvent::BeforeUnloadRequested { request, is_reload },
        ) != PublishResult::Published
        {
            if let Some(pending) = self.dialogs.take(request) {
                self.finish_dialog(pending, false);
            }
        }
    }

    pub(in crate::registry) fn schedule_dialog_sweep(&self, request: RequestId) -> bool {
        self.executor().is_some_and(|executor| {
            executor
                .post_delayed_while_draining(TaskPayload::BeforeUnloadSweep { request }, 100)
                .is_ok()
        })
    }

    pub(in crate::registry) fn sweep_before_unload(&self, request: RequestId) {
        let Some(deadline) = self.dialogs.deadline(request) else {
            return;
        };
        if std::time::Instant::now() >= deadline {
            self.dialog_timeouts.fetch_add(1, Ordering::Relaxed);
            if let Some(pending) = self.dialogs.take(request) {
                self.finish_dialog(pending, false);
            }
        } else if !self.schedule_dialog_sweep(request) {
            // This UI task still owns the gate: a failed continuation post must
            // not strand an unanswered native dialog without a timer.
            if let Some(pending) = self.dialogs.take(request) {
                self.finish_dialog(pending, false);
            }
        }
    }

    pub(in crate::registry) fn submit_before_unload_response(
        &self,
        browser: BrowserId,
        executor: &Executor,
        request: RequestId,
        allow: bool,
    ) -> Result<CommandId, EngineError> {
        if request.browser != browser || browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        let mut state = self.lock();
        let entry = state
            .browsers
            .get_mut(&browser)
            .ok_or(EngineError::Closed)?;
        if !self.dialogs.reserve_reply(request) {
            return Err(EngineError::InvalidRequest);
        }
        let envelope = match entry.session.admit_dialog_response(request, allow) {
            Ok(envelope) => envelope,
            Err(error) => {
                self.dialogs.unreserve_reply(request);
                return Err(error);
            }
        };
        let id = envelope.id;
        if let Err(error) = executor.post_while_draining(TaskPayload::Command(envelope)) {
            entry.session.cancel_command(id);
            self.dialogs.unreserve_reply(request);
            return Err(error);
        }
        Ok(id)
    }

    pub(in crate::registry) fn answer_before_unload(
        &self,
        request: RequestId,
        allow: bool,
    ) -> Result<(), EngineError> {
        let pending = self
            .dialogs
            .take(request)
            .ok_or(EngineError::InvalidRequest)?;
        self.finish_dialog(pending, allow);
        Ok(())
    }

    pub(in crate::registry) fn restore_cancelled_close(
        entry: &mut Entry,
        draining: bool,
        cut: Option<&ClosePromptCut>,
    ) -> bool {
        if entry.close_mode == Some(CloseMode::Force)
            || !cut.is_some_and(|cut| entry.matches_close_prompt(cut))
        {
            return false;
        }
        entry.session.close_cancelled();
        entry.close_mode = None;
        entry.close_prompt_cut = None;
        entry.close_sent = false;
        entry.close_posted = None;
        entry.close_waiting_input = None;
        entry.force_sent = false;
        entry.sync_fast_mouse_ready(draining);
        if let Some(completion) = entry.close_completion.take() {
            completion.complete(CloseResult::Cancelled);
        }
        true
    }

    pub(in crate::registry) fn finish_dialog(&self, pending: PendingBeforeUnload, allow: bool) {
        let browser = pending.id.browser;
        enum Outcome {
            Answer { allow: bool, cancelled: bool },
            HoldForForce { dispatch: bool },
        }
        let mut pending = Some(pending);
        let denied = Outcome::Answer {
            allow: false,
            cancelled: false,
        };
        let outcome = {
            let mut state = self.lock();
            let draining = state.draining;
            let cut = pending
                .as_ref()
                .and_then(|dialog| dialog.close_cut.as_ref());
            match state.browsers.get_mut(&browser) {
                // An old close dialog cannot revoke or join a successor.
                Some(entry) if cut.is_some_and(|cut| !entry.matches_close_prompt(cut)) => denied,
                Some(entry) if entry.close_mode == Some(CloseMode::Force) => {
                    if entry.force_close_returned || entry.deferred_force_dialog.is_some() {
                        denied
                    } else {
                        // Retain the continuation through the actual native
                        // Force call. Never replace a live callback under lock.
                        entry.deferred_force_dialog = pending.take();
                        Outcome::HoldForForce {
                            dispatch: !entry.force_sent && !entry.session.input_reset_pending(),
                        }
                    }
                }
                Some(entry) => Outcome::Answer {
                    allow,
                    cancelled: !allow && Self::restore_cancelled_close(entry, draining, cut),
                },
                None => denied,
            }
        };
        match outcome {
            Outcome::Answer { allow, cancelled } => {
                self.audit.record();
                pending.expect("reply was not deferred").answer(allow);
                self.dialog_answered.fetch_add(1, Ordering::Relaxed);
                if cancelled {
                    self.emit(browser, BrowserEvent::CloseCancelled);
                }
            }
            Outcome::HoldForForce { dispatch: true } => self.close_now(browser, CloseMode::Force),
            Outcome::HoldForForce { dispatch: false } => {}
        }
    }

    pub(crate) fn reset_dialogs(&self, browser: BrowserId) {
        let removed = self.dialogs.take_browser(browser);
        let cancelled = {
            let mut state = self.lock();
            let draining = state.draining;
            state.browsers.get_mut(&browser).is_some_and(|entry| {
                removed.iter().any(|pending| {
                    Self::restore_cancelled_close(entry, draining, pending.close_cut.as_ref())
                })
            })
        };
        self.dialog_invalidated
            .fetch_add(removed.len() as u64, Ordering::Relaxed);
        // Fixed CEF callback destruction can answer(false) and reenter reset.
        // Everything was taken, and every lock was released before this drop.
        drop(removed);
        let caps = self.host_capabilities();
        self.host_requests
            .cancel_js_dialogs_for_browser(browser, &self.audit, &caps);
        if cancelled {
            self.emit(browser, BrowserEvent::CloseCancelled);
        }
    }

    /// The close scheduling path. Failure leaves requests pending and is
    /// reported through `pending_requests`, never as a fake cancellation.
    pub(crate) fn post_drain_requests(self: &Arc<Self>) -> Result<(), EngineError> {
        let Some(executor) = self.executor() else {
            return Err(EngineError::Closed);
        };
        executor.post_close(TaskPayload::DrainRequests).map(|_| ())
    }
}
