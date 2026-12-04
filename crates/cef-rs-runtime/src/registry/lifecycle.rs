use super::*;

impl UiRegistry {
    /// Test-support fault gate for a genuine close timeout: keep the close
    /// intent/tombstone but do not dispatch the native close. Clearing it only
    /// schedules another UI close task; it never calls CEF from the caller's
    /// thread and cannot bypass a sealed executor.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_close_deferred(
        self: &Arc<Self>,
        browser: BrowserId,
        deferred: bool,
    ) -> Result<(), EngineError> {
        enum Action {
            None,
            Repost(CloseMode),
        }
        let action = {
            let mut state = self.lock();
            let Some(entry) = state.browsers.get_mut(&browser) else {
                return Err(EngineError::Closed);
            };
            if deferred {
                if entry.close_sent {
                    return Err(EngineError::Closing);
                }
                entry.close_deferred = true;
                Action::None
            } else if !entry.close_deferred {
                Action::None
            } else {
                entry.close_deferred = false;
                let terminal = matches!(
                    entry.session.snapshot().state,
                    SessionState::Closed | SessionState::CreateFailed
                );
                if terminal {
                    Action::None
                } else {
                    Action::Repost(entry.close_mode.unwrap_or(CloseMode::Graceful))
                }
            }
        };
        match action {
            Action::None => Ok(()),
            Action::Repost(mode) => {
                let Some(executor) = self.executor() else {
                    return Err(EngineError::Closed);
                };
                executor
                    .post_close(TaskPayload::Close {
                        browser,
                        mode,
                        ticket: None,
                    })
                    .map(|_| ())?;
                if let Some(entry) = self.lock().browsers.get_mut(&browser) {
                    entry.close_posted = Some(mode);
                }
                Ok(())
            }
        }
    }

    pub(crate) fn reject_create(&self, browser: BrowserId, error: EngineError) {
        let mut orphan = None;
        let mut capture = None;
        let mut ime_cleared = false;
        let mut ax_tree = None;
        let mut cursor_slot = None;
        let mut native_context_menu = None;
        let emit = {
            let mut state = self.lock();
            match state.browsers.get_mut(&browser) {
                Some(entry)
                    if !matches!(
                        entry.session.snapshot().state,
                        SessionState::CreateFailed | SessionState::Closed
                    ) =>
                {
                    entry.session.create_rejected();
                    entry.fast_mouse.set_ready(false);
                    entry.fast_zoom.set_ready(false);
                    entry.store.close();
                    entry.close_sent = true;
                    entry.force_sent = true;
                    // A refused instance cannot keep a composition anchor that a
                    // late render callback could still be about to fill in.
                    ime_cleared = entry.ime.invalidate();
                    // A browser that somehow appeared despite the rejection must
                    // not outlive the instance.
                    orphan = entry.native.take();
                    capture = entry.capture.clone();
                    ax_tree = Some(entry.ax_tree.clone());
                    cursor_slot = Some(entry.cursor_slot.clone());
                    native_context_menu = Some(entry.native_context_menu.clone());
                    true
                }
                _ => false,
            }
        };
        if let Some(ax_tree) = ax_tree {
            ax_tree.clear();
        }
        if let Some(cursor_slot) = cursor_slot {
            cursor_slot.clear();
        }
        if let Some(native_context_menu) = native_context_menu {
            native_context_menu.clear();
        }
        if ime_cleared {
            let _ = self.ui.wake();
        }
        if let Some(native) = orphan {
            let _ = self.close_native_ref(&native, true);
        }
        if let Some(capture) = capture
            && let Err(retire_error) = capture.retire()
        {
            capture.record_failure(&retire_error);
        }
        if emit {
            // A rejected instance can no longer own a native continuation.
            self.cancel_requests(self.take_browser_requests(browser.local()));
            self.emit(browser, BrowserEvent::CreateFailed(error));
        }
    }

    /// Called from OnAfterCreated, including a creation that raced shutdown.
    pub(crate) fn after_created(&self, browser: BrowserId, native: Browser) {
        let native = Arc::new(native);
        let native_for_hwnd = native.clone();
        enum Outcome {
            ScheduleClose,
            /// No instance can adopt this native browser (unknown or already
            /// retired): close it and never report an interactable instance.
            Discard(NativeBrowser, Option<Arc<BrowserClientState>>),
            Keep,
        }
        let (outcome, native_child_meta) = 'outcome: {
            let mut state = self.lock();
            let draining = state.draining;
            let Some(entry) = state.browsers.get_mut(&browser) else {
                // Unknown instance. Never call CEF while holding the registry
                // lock: CloseBrowser can synchronously deliver OnBeforeClose,
                // which takes this same (non-reentrant) lock.
                break 'outcome (Outcome::Discard(native, None), None);
            };
            let native_child_meta = entry
                .native_hwnd
                .as_ref()
                .map(|child| (child.strip_noactivate, child.last_bounds));
            #[cfg(feature = "test-support")]
            if let Some(observed) = entry.late_create_probe.as_mut() {
                *observed = if *observed == 0
                    && entry.native.is_none()
                    && entry.session.snapshot().creation_accepted
                    && entry.close_mode == Some(CloseMode::Force)
                {
                    1
                } else {
                    2
                };
            }
            if entry.close_mode.is_some() {
                entry.session.close_requested();
            }
            entry.session.after_created();
            entry.sync_fast_mouse_ready(draining);
            let terminal = matches!(
                entry.session.snapshot().state,
                SessionState::CreateFailed | SessionState::Closed
            );
            let deferred = entry.close_deferred();
            let closing = entry.session.snapshot().state == SessionState::Closing
                || entry.close_mode.is_some();
            if entry.native.is_none() {
                entry.native = Some(native);
            }
            let outcome = if terminal {
                match entry.native.take() {
                    Some(native) => Outcome::Discard(native, entry.client_state.take()),
                    None => {
                        // No native browser arrived; the handler state is still
                        // ours to release outside the lock.
                        entry.client_state = None;
                        Outcome::Keep
                    }
                }
            } else if closing && deferred {
                // Injected timeout: the Browser stays genuinely alive with a
                // recorded close intent, so the barrier remains blocked.
                Outcome::Keep
            } else if closing && (entry.session.input_reset_pending() || !entry.close_sent) {
                // Alloy still uses its platform delegate and loads the initial
                // URL after this callback, so native close must wait for UI.
                Outcome::ScheduleClose
            } else {
                Outcome::Keep
            };
            (outcome, native_child_meta)
        };
        if let Some((strip_noactivate, initial_bounds)) = native_child_meta {
            let raw_child_hwnd = native_for_hwnd
                .host()
                .and_then(|host| crate::native_hwnd::hwnd_from_cef(host.window_handle()));
            drop(native_for_hwnd);
            let hide_now = initial_bounds.is_empty() || !matches!(outcome, Outcome::Keep);
            let stripped = if let Some(hwnd) = raw_child_hwnd {
                let stripped = if strip_noactivate {
                    crate::native_hwnd::strip_ex_noactivate(hwnd)
                } else {
                    true
                };
                if hide_now {
                    let _ = crate::native_hwnd::hide_native_hwnd(hwnd);
                }
                stripped
            } else {
                false
            };
            if let Some(entry) = self.lock().browsers.get_mut(&browser)
                && let Some(child) = entry.native_hwnd.as_mut()
            {
                child.browser_hwnd = raw_child_hwnd;
                child.noactivate_stripped |= stripped;
                if hide_now {
                    child.visible = false;
                }
            }
        } else {
            drop(native_for_hwnd);
        }
        match outcome {
            Outcome::ScheduleClose => {
                self.mark_created_reported(browser);
                self.emit(browser, BrowserEvent::Created);
                // Keep the native owner and Closing state if the post fails.
                // No extra retry is scheduled here.
                if let Some(executor) = self.executor() {
                    let _ = executor.post_close(TaskPayload::CloseAfterCreated { browser });
                }
                return;
            }
            Outcome::Discard(native, client) => {
                let _ = self.close_native_ref(&native, true);
                drop(client);
            }
            Outcome::Keep => {
                self.mark_created_reported(browser);
                self.emit(browser, BrowserEvent::Created);
                if self
                    .menu_bridge
                    .get(browser)
                    .is_some_and(|b| b.spelling.is_configured())
                    && let Some(executor) = self.executor()
                {
                    let _ = executor.post(TaskPayload::SpellingPreferences { browser });
                }
                let a11y_init = {
                    let state = self.lock();
                    state
                        .browsers
                        .get(&browser)
                        .filter(|e| {
                            !e.cleanup_started
                                && e.session.configuration().options.accessibility_state
                                    == CefFeatureState::Enabled
                        })
                        .and_then(|e| e.native.clone())
                };
                if let Some(native) = a11y_init
                    && native.is_valid() != 0
                    && let Some(host) = native.host()
                {
                    self.audit.record();
                    host.set_accessibility_state(State::ENABLED);
                }
                let auto_cdp_host = {
                    let state = self.lock();
                    state
                        .browsers
                        .get(&browser)
                        .filter(|e| e.headless_cdp_enabled && !e.cleanup_started)
                        .and_then(|e| e.native.clone())
                };
                if let Some(native) = auto_cdp_host
                    && let Some(observer) = self.host_capabilities().cdp_observer
                    && native.is_valid() != 0
                    && let Some(host) = native.host()
                {
                    let _ = self.headless_cdp.attach_observer(
                        true,
                        browser,
                        &host,
                        observer,
                        &self.audit,
                    );
                }
            }
        }
        self.finish_input_reset(browser);
    }

    pub(in crate::registry) fn mark_created_reported(&self, browser: BrowserId) {
        let mut state = self.lock();
        let draining = state.draining;
        if let Some(entry) = state.browsers.get_mut(&browser) {
            entry.created_reported = true;
            entry.sync_fast_mouse_ready(draining);
        }
    }

    /// Called from OnBeforeClose. CEF documents this as the point where the
    /// application must release its CefBrowser reference; the callback runs on
    /// the CEF UI sequence in both modes, so the reference is dropped here,
    /// after the lock is released and outside any host borrow.
    pub(crate) fn before_close(&self, browser: BrowserId) {
        let (
            report,
            native,
            client,
            store,
            frame_wake,
            ime_cleared,
            ax_tree,
            cursor_slot,
            native_context_menu,
        ) = {
            let mut state = self.lock();
            let Some(entry) = state.browsers.get_mut(&browser) else {
                return;
            };
            if matches!(
                entry.session.snapshot().state,
                SessionState::Closed | SessionState::CreateFailed
            ) {
                // CEF delivers OnBeforeClose once, but a repeated notification
                // must not double-release references or duplicate the terminal
                // event in the host.
                return;
            }
            if entry.cleanup_started {
                // Our own release/cancel pass is still running: it owns the one
                // terminal transition.
                return;
            }
            entry.cleanup_started = true;
            if !entry.input_outstanding.is_empty()
                || entry.session.input_reset_pending()
                || entry.input_shadow.has_native_state()
            {
                entry.input_shadow.cleanup_failed = true;
                entry.input_shadow.last_native_error = Some(EngineError::Closed);
                if let Some(input) = entry.input.as_mut() {
                    input.cleanup_failed = true;
                    input.last_native_error = Some(EngineError::Closed);
                }
            }
            // Deliberately not `session.closed()` yet. The instance moves to
            // Closing (never terminal) until every local reference and
            // continuation is gone, so the main thread cannot observe Ready
            // during cleanup.
            entry.session.close_requested();
            entry.fast_mouse.set_ready(false);
            entry.fast_zoom.set_ready(false);
            entry.close_sent = true;
            entry.force_sent = true;
            // Cleanup owns the native reference from here on, so a callback that
            // arrives during teardown cannot repopulate geometry.
            let ime_cleared = entry.ime.invalidate();
            let frame_wake = entry.store.close();
            if let Some(child) = entry.native_hwnd.as_mut() {
                child.browser_hwnd = None;
                child.visible = false;
            }
            #[cfg(feature = "test-support")]
            {
                entry.frame_probe_final = entry
                    .client_state
                    .as_ref()
                    .map(|client| client.frame_probe_state());
                entry.menu_probe_final = entry.client_state.as_ref().map(|client| {
                    client.menu_probe.retire();
                    client.menu_probe.clone()
                });
            }
            (
                entry.created_reported,
                entry.native.take(),
                entry.client_state.take(),
                entry.store.clone(),
                frame_wake,
                ime_cleared,
                entry.ax_tree.clone(),
                entry.cursor_slot.clone(),
                entry.native_context_menu.clone(),
            )
        };
        ax_tree.clear();
        cursor_slot.clear();
        native_context_menu.clear();
        let _ = self.outbound_drags.take_active_for_browser(browser);
        // Do not guess that OnBeforeClose still owns a live menu manager.
        // Normal close/drain cancels earlier; unexpected survivors fault/leak.
        self.menus.native_closed(browser);
        let _ = self.sources.cancel(Some(browser), None, None);
        self.finds.browser_closed(browser);
        self.host_find_source.browser_closed(browser);
        // Original Browser terminal is not proof of print job/UI retirement.
        self.prints.browser_closed(browser);
        // Parent OnBeforeClose does not prove its DevTools has been destroyed.
        self.request_auxiliary_close(Some(browser), None);
        self.close_child_popups(Some(browser), false);
        self.menu_bridge.remove(browser);
        wake_frames(&store, &self.ui, frame_wake);
        if ime_cleared {
            // Outside the lock: the host may read the cleared slot from here.
            let _ = self.ui.wake();
        }
        // Native references and captured continuations are released outside
        // every registry lock: a cancel callback may re-enter the host.
        #[cfg(feature = "test-support")]
        self.retire_probe_dialog(browser);
        #[cfg(feature = "test-support")]
        self.retire_probe_renderer(browser);
        if let Some(client) = client.as_ref() {
            client.recovery.cancel(true);
        }
        if let Some(client) = client.as_ref()
            && let Err(error) = client.capture.retire()
        {
            // Keep cleanup_started and the client: a failed UI retirement may
            // never be promoted to Closed/Ready with native resources alive.
            if let Some(entry) = self.lock().browsers.get_mut(&browser) {
                entry.client_state = Some(client.clone());
            }
            if matches!(
                error,
                EngineError::Capture {
                    kind: cef_rs_core::ports::CaptureFailureKind::Busy,
                    ..
                }
            ) {
                if let Some(entry) = self.lock().browsers.get_mut(&browser) {
                    entry.capture_cleanup_deferred = true;
                }
                let executor = self.executor();
                client.capture.when_idle(move || {
                    if let Some(executor) = executor {
                        // A failed post leaves the native gate closed and the
                        // diagnostic deadline blocked; never pretend Closed.
                        let _ = executor.post_close(TaskPayload::RetireCapture { browser });
                    }
                });
            } else {
                self.capture_failed(browser, error);
            }
            drop(native);
            return;
        }
        drop(native);
        drop(client);
        self.cancel_requests(self.take_browser_requests(browser.local()));
        let dialogs = self.dialogs.take_browser(browser);
        let deferred = self
            .lock()
            .browsers
            .get_mut(&browser)
            .and_then(|entry| entry.deferred_force_dialog.take());
        self.dialog_invalidated.fetch_add(
            dialogs.len() as u64 + u64::from(deferred.is_some()),
            Ordering::AcqRel,
        );
        drop(dialogs);
        drop(deferred);
        let caps = self.host_capabilities();
        self.host_requests
            .cancel_browser_all(browser, true, &self.audit, &caps);
        self.headless_cdp.detach_browser(true, browser);
        self.frame_texts.cancel_browser(browser);
        self.cancel_browser_evals(browser, EvalError::Closed);
        // Only now is the instance really out of native state; publish the
        // terminal transition.
        {
            let mut state = self.lock();
            let Some(entry) = state.browsers.get_mut(&browser) else {
                return;
            };
            if !entry.cleanup_started {
                return;
            }
            entry.cleanup_started = false;
            if matches!(
                entry.session.snapshot().state,
                SessionState::Closed | SessionState::CreateFailed
            ) {
                // Something else already made this instance terminal; only
                // clear our cleanup marker, without a second terminal event.
                return;
            }
            entry.session.closed();
            entry.close_prompt_cut = None;
            if let Some(completion) = entry.close_completion.take() {
                completion.complete(CloseResult::Closed);
            }
        }
        self.closed.fetch_add(1, Ordering::AcqRel);
        if report {
            self.emit(browser, BrowserEvent::Closed);
        }
    }

    pub(in crate::registry) fn attach_close_completion(
        &self,
        browser: BrowserId,
        completion: CloseCompletion,
    ) {
        let mut state = self.lock();
        match state.browsers.get_mut(&browser) {
            Some(entry)
                if !matches!(
                    entry.session.snapshot().state,
                    SessionState::Closed | SessionState::CreateFailed
                ) =>
            {
                entry.close_completion = Some(completion);
            }
            _ => completion.complete(CloseResult::Closed),
        }
    }

    /// Records intent before the Close task is posted so a late OnAfterCreated
    /// cannot escape the shutdown barrier. A later Force request upgrades the
    /// recorded intent; `close_now` then issues one additional forceful close.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn note_close_intent(&self, browser: BrowserId, mode: CloseMode) {
        self.note_close_intent_for_ticket(browser, mode, None);
    }

    pub(in crate::registry) fn note_close_intent_for_ticket(
        &self,
        browser: BrowserId,
        mode: CloseMode,
        ticket: Option<&CloseTicket>,
    ) -> bool {
        let mut state = self.lock();
        if !pending_close_ticket(browser, ticket) {
            return false;
        }
        let mut ime_cleared = false;
        let mut auxiliary_closes = Vec::new();
        if let Some(entry) = state.browsers.get_mut(&browser) {
            // Linearize aux intent with the parent's lifecycle, before posting
            // Close. An issued aux may be created while that post fails/waits.
            auxiliary_closes = self.devtools.request_close(Some(browser), None);
            // Even a cancelled Graceful close invalidates the current print
            // intent, but only a real terminal Browser retires enrollment.
            self.prints.invalidate(browser, None);
            // A close intent retires the current anchor immediately; a graceful
            // close may still be cancelled, but the geometry is already stale.
            ime_cleared = entry.ime.invalidate();
            // A still-Creating instance is left Creating: its queued Create task
            // will reject itself once drainage is visible. If a native browser
            // was already issued, OnAfterCreated observes close_mode and closes
            // it immediately. Only an Alive instance moves to Closing here.
            let was_alive = entry.session.snapshot().state == SessionState::Alive;
            if was_alive {
                entry.session.close_requested();
                entry.fast_mouse.set_ready(false);
                entry.fast_zoom.set_ready(false);
            }
            if was_alive
                && (entry.input.as_ref().is_some_and(|input| input.admitted > 0)
                    || !entry.input_outstanding.is_empty())
            {
                if let Some(executor) = self.executor() {
                    let _ = Self::queue_reset(browser, entry, &executor, InputResetReason::Closing);
                }
            }
            match entry.close_mode {
                Some(CloseMode::Force) => {}
                Some(CloseMode::Graceful) | None if mode == CloseMode::Force => {
                    entry.close_mode = Some(CloseMode::Force);
                }
                Some(CloseMode::Graceful) => {}
                None => entry.close_mode = Some(mode),
            }
        }
        drop(state);
        self.post_auxiliary_closes(auxiliary_closes);
        self.cancel_browser_evals(browser, EvalError::Closed);
        if ime_cleared {
            let _ = self.ui.wake();
        }
        true
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn probe_late_create_observed(&self, browser: BrowserId) -> Option<bool> {
        self.lock()
            .browsers
            .get(&browser)?
            .late_create_probe
            .map(|count| count == 1)
    }
}
