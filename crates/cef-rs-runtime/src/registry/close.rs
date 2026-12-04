use super::*;

impl UiRegistry {
    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn cancel_menu_from_close_task(
        &self,
        work: crate::menu_native::MenuWork,
        id: cef_rs_core::ports::TaskId,
    ) {
        let request = work.request();
        let menu = [
            request.browser.runtime().value(),
            request.browser.local(),
            request.sequence,
        ];
        let task = (id.runtime.value(), id.sequence);
        let mut returned = false;
        // Same cancellation and terminal path as cancel(); the marker callback
        // runs only after native Cancel returns and its wrapper is released.
        work.finish(&self.audit, || returned = true);
        if returned
            && let Some(w) = self
                .lock()
                .browsers
                .get_mut(&request.browser)
                .and_then(|e| e.command_pressure.as_mut())
            && w.close_task == Some(task)
            && (w
                .held_managed_at_close
                .as_ref()
                .is_some_and(|cut| cut.menu == menu)
                || w.held_window_menu_at_close
                    .is_some_and(|cut| cut.menu == menu))
        {
            w.managed_menu_cancelled_by_close =
                Some(crate::test_support::ManagedCloseCancel { task, menu });
        }
    }

    pub(in crate::registry) fn close_now(&self, browser: BrowserId, mode: CloseMode) {
        self.close_now_inner(
            browser,
            mode,
            None,
            #[cfg(feature = "test-support")]
            None,
        );
    }

    pub(in crate::registry) fn close_now_inner(
        &self,
        browser: BrowserId,
        mode: CloseMode,
        ticket: Option<&CloseTicket>,
        #[cfg(feature = "test-support")] task: Option<cef_rs_core::ports::TaskId>,
    ) {
        enum Outcome {
            Native(NativeBrowser),
            RetireNoNative,
            WaitForCreation,
            Nothing,
        }
        let outcome = {
            let mut state = self.lock();
            let Some(entry) = state.browsers.get_mut(&browser) else {
                return;
            };
            // A queued or input-deferred caller close is still the original
            // attempt, not authority to close whichever state is current now.
            if !pending_close_ticket(browser, ticket) {
                return;
            }
            if entry.session.input_retired() || entry.session.input_reset_pending() {
                entry.close_waiting_input = Some(DeferredClose {
                    mode,
                    ticket: ticket.cloned(),
                });
                if entry.session.input_retired() {
                    return;
                }
                // This close task provides one bounded opportunity to recover a
                // rejected cleanup post. No timer and no repeated hidden retry.
                if !entry.input_reset_posted && !entry.input_reset_ready {
                    if let (Some(id), Some(executor)) =
                        (entry.session.input_reset_id(), self.executor())
                    {
                        let _ = Self::retry_reset(entry, &executor, id);
                    }
                }
                return;
            }
            if matches!(
                entry.session.snapshot().state,
                SessionState::CreateFailed | SessionState::Closed
            ) {
                // Keep reference/handler cleanup idempotent: nothing new to do.
                Outcome::Nothing
            } else if entry.close_deferred() {
                // Injected close timeout: keep the intent and tombstone, leave
                // close_sent unconsumed, and leave the Browser genuinely alive.
                entry.session.close_requested();
                entry.fast_mouse.set_ready(false);
                entry.fast_osr_drag.set_ready(false);
                entry.fast_zoom.set_ready(false);
                if mode == CloseMode::Force {
                    entry.close_mode = Some(CloseMode::Force);
                } else if entry.close_mode.is_none() {
                    entry.close_mode = Some(mode);
                }
                Outcome::Nothing
            } else if entry.session.snapshot().state == SessionState::Creating
                && !entry.create_issued
            {
                // No native browser was ever requested for this instance, so
                // there is nothing to close asynchronously. Record the intent and
                // go straight to a terminal state; `create_rejected` alone only
                // accepts Creating, so requesting the close first would leave a
                // permanent Closing instance with no native callback coming.
                entry.close_mode.get_or_insert(mode);
                entry.close_sent = true;
                entry.force_sent = true;
                entry.session.create_rejected();
                entry.fast_mouse.set_ready(false);
                entry.fast_osr_drag.set_ready(false);
                entry.fast_zoom.set_ready(false);
                entry.store.close();
                if let Some(completion) = entry.close_completion.take() {
                    completion.complete(CloseResult::Closed);
                }
                Outcome::RetireNoNative
            } else if entry.close_sent && mode == CloseMode::Force && !entry.force_sent {
                // A Force escalation after an already dispatched Graceful close
                // must reach the native instance exactly once.
                entry.session.close_requested();
                entry.fast_mouse.set_ready(false);
                entry.fast_osr_drag.set_ready(false);
                entry.fast_zoom.set_ready(false);
                entry.close_mode = Some(CloseMode::Force);
                match entry.native.clone() {
                    Some(native) => {
                        entry.force_sent = true;
                        Outcome::Native(native)
                    }
                    None => Outcome::Nothing,
                }
            } else {
                entry.session.close_requested();
                entry.fast_mouse.set_ready(false);
                entry.fast_osr_drag.set_ready(false);
                entry.fast_zoom.set_ready(false);
                entry.close_mode.get_or_insert(mode);
                if entry.close_sent {
                    Outcome::Nothing
                } else {
                    match entry.native.clone() {
                        Some(native) => {
                            entry.close_sent = true;
                            entry.force_sent = mode == CloseMode::Force;
                            Outcome::Native(native)
                        }
                        // Creation was already issued and OnAfterCreated has not
                        // arrived: wait for the callback, which applies the
                        // close intent.
                        None => {
                            if entry.close_posted == Some(mode) {
                                entry.close_posted = None;
                            }
                            Outcome::WaitForCreation
                        }
                    }
                }
            }
        };
        match outcome {
            Outcome::Native(native) => {
                self.request_auxiliary_close(Some(browser), None);
                self.close_child_popups(Some(browser), false);
                self.headless_cdp.detach_browser(true, browser);
                let _ = self.sources.cancel(Some(browser), None, None);
                self.cancel_finds(Some(browser), None);
                self.clear_osr_drag_active(browser);
                if let Some((done, native_drag)) =
                    self.outbound_drags.take_active_for_browser(browser)
                    && let Some(host) = native.host()
                {
                    let target_left = self.take_inbound_drag_active(browser)
                        || native_drag.as_ref().is_some_and(|nd| nd.target_entered);
                    if target_left {
                        self.audit.record();
                        host.drag_target_drag_leave();
                    }
                    self.audit.record();
                    host.drag_source_ended_at(
                        done.x,
                        done.y,
                        crate::outbound_drag::core_mask_to_cef(done.operation),
                    );
                    self.audit.record();
                    host.drag_source_system_drag_ended();
                    drop(native_drag);
                }
                // Still before native CloseBrowser: retain accounting through
                // synchronous Cancel/dismissal and the last wrapper Release.
                if let Some(work) = self.menus.take_browser(browser) {
                    #[cfg(feature = "test-support")]
                    if let Some(task) = task.filter(|_| work.is_managed_native()) {
                        self.cancel_menu_from_close_task(work, task);
                    } else {
                        work.cancel(&self.audit);
                    }
                    #[cfg(not(feature = "test-support"))]
                    work.cancel(&self.audit);
                }
                let pending = if mode == CloseMode::Force {
                    let caps = self.host_capabilities();
                    self.host_requests
                        .cancel_browser_all(browser, false, &self.audit, &caps);
                    self.dialogs.take_browser(browser)
                } else {
                    Vec::new()
                };
                // For an existing pending dialog, Alloy only marks ACCEPTED;
                // it still needs its callback released AFTER this upgrade.
                let closed = self
                    .close_native_ref(&native, mode == CloseMode::Force)
                    .is_some();
                if mode == CloseMode::Force && closed {
                    self.finish_force_close(browser);
                }
                for request in pending {
                    self.audit.record();
                    request.answer(false);
                    self.dialog_answered.fetch_add(1, Ordering::Relaxed);
                }
            }
            Outcome::RetireNoNative => {
                // The instance went straight to a terminal state: a pending
                // composition may never be reported again.
                self.invalidate_ime(browser);
                self.emit(browser, BrowserEvent::CreateFailed(EngineError::Closing));
            }
            Outcome::WaitForCreation | Outcome::Nothing => {}
        }
    }

    pub(in crate::registry) fn finish_force_close(&self, browser: BrowserId) {
        let pending = {
            let mut state = self.lock();
            let Some(entry) = state.browsers.get_mut(&browser) else {
                return;
            };
            entry.force_close_returned = true;
            entry.deferred_force_dialog.take()
        };
        if let Some(pending) = pending {
            self.audit.record();
            pending.answer(false);
            self.dialog_answered.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Owner is being dropped before the barrier completed. Native objects are
    /// leaked deliberately: releasing them here would be an invalid CEF call
    /// sequence and the documented contract requires process exit instead.
    pub(crate) fn abandon_native_refs(&self) {
        self.dialogs.abandon();
        self.menus.abandon();
        if let Some(urls) = self.url_requests() {
            urls.abandon_all();
        }
        #[cfg(feature = "test-support")]
        {
            let probes =
                std::mem::take(&mut *self.probe_dialogs.lock().unwrap_or_else(|e| e.into_inner()));
            drop(probes); // Probe Drop abandons Registration, never native Release here.
            let renderers = std::mem::take(
                &mut *self
                    .probe_renderers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()),
            );
            drop(renderers);
        }
        for drag in self.outbound_drags.drain_all_native() {
            std::mem::forget(drag);
        }
        let (natives, clients, deferred_dialogs) = {
            let mut state = self.lock();
            let mut natives = Vec::new();
            let mut clients = Vec::new();
            let mut deferred_dialogs = Vec::new();
            for entry in state.browsers.values_mut() {
                entry.store.close();
                if let Some(native) = entry.native.take() {
                    natives.push(native);
                }
                if let Some(client) = entry.client_state.take() {
                    clients.push(client);
                }
                if let Some(dialog) = entry.deferred_force_dialog.take() {
                    deferred_dialogs.push(dialog);
                }
            }
            (natives, clients, deferred_dialogs)
        };
        for dialog in deferred_dialogs {
            dialog.abandon();
        }
        for native in natives {
            std::mem::forget(native);
        }
        for client in &clients {
            client.recovery.cancel(true);
            client.capture.abandon();
        }
        drop(clients);
        self.view_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Called after the barrier: clears remaining native/handler references.
    /// Any continuation still present is cancelled outside the lock.
    pub(crate) fn release_all_refs(&self, on_ui: bool) {
        let drag_refs = self.outbound_drags.drain_all_native();
        let popup_refs = self.popups.take_all_natives_for_shutdown();
        let (natives, clients) = {
            let mut state = self.lock();
            let mut natives = Vec::new();
            let mut clients = Vec::new();
            for entry in state.browsers.values_mut() {
                if let Some(native) = entry.native.take() {
                    natives.push(native);
                }
                if let Some(client) = entry.client_state.take() {
                    clients.push(client);
                }
                entry.store.close();
            }
            (natives, clients)
        };
        // The last native references are dropped after the state lock, so a
        // release callback can never re-enter the registry from under it.
        if on_ui {
            drop(drag_refs);
            drop(popup_refs);
        } else {
            for drag in drag_refs {
                std::mem::forget(drag);
            }
            for popup in popup_refs {
                std::mem::forget(popup);
            }
        }
        drop(natives);
        drop(clients);
        self.view_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.cancel_all_requests(on_ui);
    }

    pub(crate) fn close_browser(self: &Arc<Self>, browser: BrowserId, mode: CloseMode) {
        let _ = self.schedule_browser_close(browser, mode, None);
    }

    /// The original close-slot admission and post. Return only the result of
    /// this actual post, not a close/retirement acknowledgment.
    pub(in crate::registry) fn schedule_browser_close(
        self: &Arc<Self>,
        browser: BrowserId,
        mode: CloseMode,
        ticket: Option<&CloseTicket>,
    ) -> Option<Result<cef_rs_core::ports::TaskId, EngineError>> {
        if !self.note_close_intent_for_ticket(browser, mode, ticket) {
            return None;
        }
        {
            let mut state = self.lock();
            // The lock-free notification above may cancel the exact ticket or
            // post a Force upgrade through the same handle. Do not turn a
            // cancelled request into a fresh close of the original Browser.
            if !pending_close_ticket(browser, ticket) {
                return None;
            }
            let entry = state.browsers.get_mut(&browser)?;
            let terminal = matches!(
                entry.session.snapshot().state,
                SessionState::Closed | SessionState::CreateFailed
            );
            if terminal {
                return None;
            }
            let already = match entry.close_posted {
                Some(CloseMode::Force) => true,
                Some(CloseMode::Graceful) => mode == CloseMode::Graceful,
                None => false,
            };
            if already {
                return None;
            }
            entry.close_posted = Some(mode);
        }
        let executor = self.executor()?;
        let posted = executor.post_close(TaskPayload::Close {
            browser,
            mode,
            ticket: ticket.cloned(),
        });
        if posted.is_err() {
            // A failed post must not pretend the close was scheduled: clear the
            // marker so a later host request can retry.
            let mut state = self.lock();
            if pending_close_ticket(browser, ticket)
                && let Some(entry) = state.browsers.get_mut(&browser)
                && entry.close_posted == Some(mode)
            {
                entry.close_posted = None;
            }
        }
        Some(posted)
    }

    pub(in crate::registry) fn emit(
        &self,
        browser: BrowserId,
        event: BrowserEvent,
    ) -> PublishResult {
        if should_buffer_view_event(&event) {
            let mut view_events = self
                .view_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(buf) = view_events.get_mut(&browser) {
                let is_created = matches!(event, BrowserEvent::Created);
                if is_created {
                    if !buf.created_emitted {
                        buf.created_emitted = true;
                        if buf.events.len() >= MAX_VIEW_EVENTS {
                            if let Some(idx) = buf.events.iter().position(|e| {
                                !matches!(
                                    e,
                                    BrowserEvent::Created
                                        | BrowserEvent::Closed
                                        | BrowserEvent::CreateFailed(_)
                                )
                            }) {
                                buf.events.remove(idx);
                            } else {
                                buf.events.pop_front();
                            }
                        }
                        buf.events.push_back(event.clone());
                    }
                } else {
                    if matches!(event, BrowserEvent::Closed | BrowserEvent::CreateFailed(_)) {
                        buf.terminal_emitted = true;
                    }
                    if buf.events.len() >= MAX_VIEW_EVENTS {
                        if let Some(idx) = buf.events.iter().position(|e| {
                            !matches!(
                                e,
                                BrowserEvent::Created
                                    | BrowserEvent::Closed
                                    | BrowserEvent::CreateFailed(_)
                            )
                        }) {
                            buf.events.remove(idx);
                        } else {
                            buf.events.pop_front();
                        }
                    }
                    buf.events.push_back(event.clone());
                }
            }
        }
        let sequence = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let published = self.events.publish(BrowserEventEnvelope {
            browser,
            sequence,
            event,
        });
        // Wake only with owned data; this never borrows host UI state from an FFI frame.
        let _ = self.ui.wake();
        published
    }

    /// The only close path. It records the native entry after confirming we are
    /// on the CEF UI sequence; the guard above is not a native call.
    pub(in crate::registry) fn close_native_ref(
        &self,
        native: &Browser,
        force: bool,
    ) -> Option<()> {
        if currently_on(ThreadId::UI) == 0 {
            return None;
        }
        self.audit.record();
        native.host().map(|host| host.close_browser(force as i32))
    }
}
