use super::*;

impl UiRegistry {
    pub(crate) fn begin_create(
        &self,
        browser: BrowserId,
        config: BrowserConfig,
    ) -> Result<(), CreateError> {
        if browser.runtime() != self.runtime {
            return Err(CreateError::WrongRuntime);
        }
        let session = Session::begin_create_for_runtime(
            browser,
            config.clone(),
            self.windowless_rendering_enabled(),
        )?;
        let native_hwnd = config
            .options
            .surface_mode
            .native_child_hwnd()
            .map(crate::native_hwnd::ChildHwndState::new);
        let mailbox_viewport = if native_hwnd.is_some() {
            Viewport {
                width: 1,
                height: 1,
                scale: 1.0,
            }
        } else {
            config.viewport
        };
        let store = new_frame_mailbox(browser, mailbox_viewport)
            .map_err(|_| CreateError::InvalidViewport)?;
        let ax_tree = crate::accessibility::RuntimeAccessibilityState::new(
            config.options.accessibility_state == CefFeatureState::Enabled,
        );
        let mut state = self.lock();
        state.browsers.insert(
            browser,
            Entry {
                session,
                document_epoch: 1,
                viewport: Arc::new(ViewportState::new_with_parent(
                    config.viewport,
                    config.options.parent_hwnd,
                )),
                store,
                client_state: None,
                #[cfg(feature = "test-support")]
                frame_probe_final: None,
                #[cfg(feature = "test-support")]
                menu_probe_final: None,
                capture: None,
                recovery: None,
                native: None,
                close_mode: None,
                close_completion: None,
                close_prompt_cut: None,
                policy_pending: BTreeSet::new(),
                policy_posted: false,
                close_sent: false,
                close_posted: None,
                force_sent: false,
                #[cfg(any(test, feature = "test-support"))]
                close_deferred: false,
                cleanup_started: false,
                capture_cleanup_deferred: false,
                created_reported: false,
                create_issued: false,
                #[cfg(feature = "test-support")]
                late_create_probe: None,
                #[cfg(feature = "test-support")]
                command_pressure: None,
                view_attachment_claimed: false,
                input: Some(crate::input::NativeInput::default()),
                input_shadow: crate::input::NativeInput::default(),
                input_outstanding: BTreeSet::new(),
                input_deferred: Vec::new(),
                input_reset_ready: false,
                input_reset_posted: false,
                input_cleanup_running: false,
                deferred_force_dialog: None,
                force_close_returned: false,
                accepts_text: false,
                close_waiting_input: None,
                ime: ImeState::new(browser),
                ux_events: VecDeque::new(),
                js_bridge: config.options.js_bridge,
                headless_cdp_enabled: config.options.headless_cdp_enabled,
                js_messages: VecDeque::new(),
                eval_events: VecDeque::new(),
                ax_tree,
                cursor_slot: cef_rs_core::cursor::CursorSlot::new(),
                native_context_menu: cef_rs_core::menu::NativeContextMenuSlot::new(),
                native_hwnd,
                drag_target_op: Arc::new(AtomicU32::new(0)),
                osr_drag_active: Arc::new(AtomicBool::new(false)),
                fast_mouse: Arc::new(FastMouseMoveQueue::new()),
                fast_osr_drag: Arc::new(FastOsrDragSlot::new()),
                fast_zoom: Arc::new(FastZoomSlot::new()),
                input_mouse_cuts: BTreeMap::new(),
                routing: Arc::new(crate::client::PopupAndNavRoutingState::new(
                    config.options.popup_policy,
                )),
            },
        );
        Ok(())
    }

    pub(crate) fn post_popup_close(&self, slot: crate::popup_window::PopupSlotId) {
        if let Some(executor) = self.executor() {
            let _ = executor.post_close(TaskPayload::ClosePopup { slot });
        }
    }

    pub(crate) fn post_popup_client_released(&self, slot: crate::popup_window::PopupSlotId) {
        if let Some(executor) = self.executor()
            && executor
                .post_while_draining(TaskPayload::PopupClientReleased { slot })
                .is_ok()
        {
            return;
        }
        self.popups.on_client_released(slot);
    }

    pub(crate) fn close_child_popups(&self, owner: Option<BrowserId>, stop_admission: bool) {
        let slots = self.popups.collect_closes(owner, stop_admission);
        if slots.is_empty() {
            return;
        }
        if let Some(executor) = self.executor() {
            for slot in slots {
                let _ = executor.post_close(TaskPayload::ClosePopup { slot });
            }
        }
    }

    pub(crate) fn post_navigate_main_frame(&self, browser: BrowserId, url: String) {
        if let Some(executor) = self.executor() {
            let _ = executor.post(TaskPayload::NavigateMainFrame { browser, url });
        }
    }

    pub(crate) fn open_managed_popup_client(
        self: &Arc<Self>,
        owner: BrowserId,
        popup_id: i32,
        policy: Arc<NativePolicy>,
    ) -> Result<Client, EngineError> {
        {
            let state = self.lock();
            if state.draining {
                return Err(EngineError::Closing);
            }
            let Some(entry) = state.browsers.get(&owner) else {
                return Err(EngineError::Closed);
            };
            if entry.cleanup_started || entry.session.snapshot().state != SessionState::Alive {
                return Err(EngineError::Closing);
            }
        }
        crate::popup_window::build_popup_client(self, owner, popup_id, policy)
    }

    pub(crate) fn set_draining(&self) {
        let auxiliary_closes = self.devtools.stop_admission();
        self.menu_bridge.retire_all();
        let mut state = self.lock();
        state.draining = true;
        // Admission is serialized by the same lifecycle lock. This sets
        // cancellation intent only; no host/provider code runs under it.
        self.prints.drain();
        let executor = self.executor();
        let mut ime_invalidated = false;
        for (browser, entry) in &mut state.browsers {
            entry.fast_mouse.set_ready(false);
            entry.fast_osr_drag.set_ready(false);
            entry.fast_zoom.set_ready(false);
            // Drainage invalidates composition geometry for every instance,
            // including one that never admitted text input.
            ime_invalidated |= entry.ime.invalidate();
            let Some(executor) = executor.as_ref() else {
                continue;
            };
            if !matches!(
                entry.session.snapshot().state,
                SessionState::Alive | SessionState::Closing
            ) {
                continue;
            }
            if entry.input.as_ref().is_some_and(|input| input.admitted > 0)
                || !entry.input_outstanding.is_empty()
            {
                let _ = Self::queue_reset(*browser, entry, executor, InputResetReason::Draining);
            }
        }
        drop(state);
        self.post_auxiliary_closes(auxiliary_closes);
        self.close_child_popups(None, true);
        if ime_invalidated {
            let _ = self.ui.wake();
        }
    }

    pub(crate) fn input_cleanup_pending(&self) -> bool {
        match self.state.try_lock() {
            Ok(state) => state.browsers.values().any(|entry| {
                !matches!(
                    entry.session.snapshot().state,
                    SessionState::Closed | SessionState::CreateFailed
                ) && (entry.session.input_reset_pending()
                    || !entry.input_outstanding.is_empty()
                    || entry.input_cleanup_running
                    || entry.session.input_retired())
            }),
            Err(_) => true,
        }
    }

    pub(in crate::registry) fn queue_reset(
        _browser: BrowserId,
        entry: &mut Entry,
        executor: &Executor,
        reason: InputResetReason,
    ) -> Result<CommandId, EngineError> {
        // This is the single admission point for every reset reason, and an
        // admitted reset advances the session epoch. Retained geometry from the
        // previous epoch therefore stops being usable here, including on the
        // failure paths. Callers compare the IME revision while holding this
        // same lock and wake after releasing it, even when posting fails.
        entry.ime.invalidate();
        let envelope = match entry.session.admit_input_reset(reason) {
            Ok(Some(envelope)) => envelope,
            Ok(None) => return entry.session.input_reset_id().ok_or(EngineError::Closed),
            // Before Ready no input could have executed, and after Closed no
            // native input target exists. Refusing reset is not failed cleanup.
            Err(error @ (EngineError::NotReady | EngineError::Closed)) => return Err(error),
            Err(error) => {
                entry.input_shadow.cleanup_failed = true;
                entry.input_shadow.last_native_error = Some(error.clone());
                if let Some(input) = entry.input.as_mut() {
                    input.cleanup_failed = true;
                    input.last_native_error = Some(error.clone());
                }
                return Err(error);
            }
        };
        let id = envelope.id;
        entry.fast_mouse.set_ready(false);
        Self::post_reset(entry, executor, id)
    }

    pub(in crate::registry) fn post_reset(
        entry: &mut Entry,
        executor: &Executor,
        id: CommandId,
    ) -> Result<CommandId, EngineError> {
        if entry.input_reset_posted || entry.input_reset_ready {
            return Ok(id);
        }
        if let Err(error) = executor.post_while_draining(TaskPayload::InputReset(id)) {
            entry.input_shadow.cleanup_failed = true;
            entry.input_shadow.last_native_error = Some(error.clone());
            if let Some(input) = entry.input.as_mut() {
                input.cleanup_failed = true;
                input.last_native_error = Some(error.clone());
            }
            return Err(error);
        }
        entry.input_reset_posted = true;
        Ok(id)
    }

    pub(in crate::registry) fn retry_reset(
        entry: &mut Entry,
        executor: &Executor,
        id: CommandId,
    ) -> Result<CommandId, EngineError> {
        if entry.session.input_reset_id() != Some(id) {
            return Err(EngineError::InvalidRequest);
        }
        Self::post_reset(entry, executor, id)
    }

    pub(crate) fn set_accepts_text(&self, browser: BrowserId, accepts: bool) {
        let changed = {
            let mut state = self.lock();
            state.browsers.get_mut(&browser).is_some_and(|entry| {
                // A closed/failed instance must not be revived by a late keyboard
                // request; cleanup owns the terminal transition.
                if entry.cleanup_started
                    || matches!(
                        entry.session.snapshot().state,
                        SessionState::Closed | SessionState::CreateFailed
                    )
                {
                    return false;
                }
                let changed = entry.accepts_text != accepts;
                entry.accepts_text = accepts;
                let cleared = if accepts {
                    false
                } else {
                    // Losing the text target invalidates the previous anchor; a
                    // later composition callback must not reuse it.
                    entry.ime.invalidate()
                };
                cleared || changed
            })
        };
        if changed {
            let _ = self.ui.wake();
        }
    }

    /// Latest owned IME geometry for a complete Browser identity. A closed or
    /// failed instance reports `Closed`; a live instance that never produced a
    /// real callback reports `NotReady` rather than a synthesized zero
    /// observation (same rule as the default trait method).
    pub(crate) fn ime_snapshot(&self, browser: BrowserId) -> Result<ImeSnapshot, EngineError> {
        if browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        let state = self.lock();
        let entry = state.browsers.get(&browser).ok_or(EngineError::Closed)?;
        if matches!(
            entry.session.snapshot().state,
            SessionState::Closed | SessionState::CreateFailed
        ) {
            return Err(EngineError::Closed);
        }
        if entry.ime.revision() == 0 {
            // No callback or invalidation was ever retained for this instance.
            return Err(EngineError::NotReady);
        }
        Ok(entry.ime.snapshot())
    }

    /// Records one adapter callback. The observed input epoch is read from the
    /// session at callback time; it is not carried by the native callback.
    /// Returns `Ok(None)` when the lifecycle gate refuses late geometry without
    /// mutating the retained state, and the accepted revision otherwise.
    ///
    /// `accepts_text == false` already cleared the slot when it was observed.
    /// It is not a permanent refusal: fixed CEF reports the text target only
    /// through `OnVirtualKeyboardRequested` (which the same reference gates on
    /// `show_ime_if_needed`), so treating the initial false as authoritative
    /// would silently disable geometry on hosts that never emit it. The
    /// component's own alive/epoch/composition gate owns usability.
    pub(crate) fn observe_ime(
        &self,
        browser: BrowserId,
        range: Option<Utf16Range>,
        bounds: ImeReportedBounds,
    ) -> Result<Option<u64>, EngineError> {
        if browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        let (accepted, changed, revision) = {
            let mut state = self.lock();
            let draining = state.draining;
            let Some(entry) = state.browsers.get_mut(&browser) else {
                return Err(EngineError::Closed);
            };
            if draining
                || entry.cleanup_started
                || entry.ime.is_retired()
                || entry.session.input_reset_pending()
                || entry.session.snapshot().state != SessionState::Alive
            {
                // Draining, cleanup, revision exhaustion, a pending reset and
                // any non-Alive state (including Closing) already invalidated
                // the slot; a callback describing the previous composition may
                // not repopulate it or borrow the new epoch for old geometry.
                (false, false, entry.ime.revision())
            } else {
                let epoch = entry.session.input_epoch();
                let changed = entry.ime.observe(epoch, range, bounds);
                (true, changed, entry.ime.revision())
            }
        };
        if changed {
            // Owned data only; a geometry update wakes the host without waiting
            // for a frame, and never while the registry lock is held.
            let _ = self.ui.wake();
        }
        Ok(accepted.then_some(revision))
    }

    /// Latest retained revision without mutating or synthesizing state.
    pub(in crate::registry) fn ime_revision(&self, browser: BrowserId) -> Option<u64> {
        self.lock()
            .browsers
            .get(&browser)
            .map(|entry| entry.ime.revision())
    }

    /// Clears the retained geometry of one instance and wakes the host outside
    /// the registry lock. Returns whether anything was actually cleared.
    pub(in crate::registry) fn invalidate_ime(&self, browser: BrowserId) -> bool {
        let changed = self
            .lock()
            .browsers
            .get_mut(&browser)
            .is_some_and(|entry| entry.ime.invalidate());
        if changed {
            let _ = self.ui.wake();
        }
        changed
    }

    /// Clears geometry only if no callback was applied after `observed`.
    /// A synchronous CEF callback that lands during the native call is newer
    /// than the stale anchor this is retiring and must not be erased.
    pub(in crate::registry) fn invalidate_stale_ime(
        &self,
        browser: BrowserId,
        observed: u64,
    ) -> bool {
        let changed = self
            .lock()
            .browsers
            .get_mut(&browser)
            .is_some_and(|entry| entry.ime.revision() == observed && entry.ime.invalidate());
        if changed {
            let _ = self.ui.wake();
        }
        changed
    }

    /// Test-only fixture: the real handler body runs, but no CEF UI sequence or
    /// native Browser exists in a unit test. Applies the same session transition
    /// CEF would, so the production gate sees a real Alive instance.
    #[cfg(test)]
    pub(crate) fn prepare_ime_test_entry(&self, browser: BrowserId) {
        let mut state = self.lock();
        let draining = state.draining;
        if let Some(entry) = state.browsers.get_mut(&browser) {
            entry.session.after_created();
            entry.sync_fast_mouse_ready(draining);
        }
    }

    pub(crate) fn input_snapshot(&self, browser: BrowserId) -> Result<InputSnapshot, EngineError> {
        if browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        let state = self.lock();
        let entry = state.browsers.get(&browser).ok_or(EngineError::Closed)?;
        let mut snapshot = entry
            .input
            .as_ref()
            .unwrap_or(&entry.input_shadow)
            .snapshot(
                entry.session.input_epoch(),
                entry.session.input_reset_pending(),
            );
        snapshot.inflight = entry.input_outstanding.len();
        snapshot.native_execution_unconfirmed =
            entry.input.is_none() || entry.input_cleanup_running;
        snapshot.admitted = entry.input_shadow.admitted;
        snapshot.rejected = entry.input_shadow.rejected;
        snapshot.accepts_text = entry.accepts_text;
        Ok(snapshot)
    }

    pub(crate) fn clear_input_buttons(&self, browser: BrowserId) {
        if browser.runtime() != self.runtime {
            return;
        }
        let mut state = self.lock();
        if let Some(entry) = state.browsers.get_mut(&browser) {
            entry.input_shadow.clear_buttons();
            if let Some(input) = entry.input.as_mut() {
                input.clear_buttons();
            }
        }
    }

    pub(crate) fn take_inbound_drag_active(&self, browser: BrowserId) -> bool {
        if browser.runtime() != self.runtime {
            return false;
        }
        let mut state = self.lock();
        let Some(entry) = state.browsers.get_mut(&browser) else {
            return false;
        };
        let shadow_was = entry.input_shadow.take_inbound_drag_active();
        let live_was = entry
            .input
            .as_mut()
            .is_some_and(crate::input::NativeInput::take_inbound_drag_active);
        shadow_was || live_was
    }

    pub(crate) fn browser_screen_point(
        &self,
        browser: BrowserId,
        view_x: i32,
        view_y: i32,
    ) -> Option<(i32, i32)> {
        if browser.runtime() != self.runtime {
            return None;
        }
        let state = self.lock();
        let entry = state.browsers.get(&browser)?;
        entry.viewport.screen_point(view_x, view_y)
    }

    pub(crate) fn is_draining(&self) -> bool {
        self.lock().draining
    }

    pub(in crate::registry) fn lock(&self) -> std::sync::MutexGuard<'_, RegistryState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
