use super::*;

impl UiRegistry {
    pub(in crate::registry) fn take_command(
        &self,
        envelope: CommandEnvelope,
    ) -> Option<(
        AcceptedCommand,
        Option<NativeBrowser>,
        Arc<ViewportState>,
        Option<Arc<BrowserClientState>>,
    )> {
        let mut state = self.lock();
        let entry = state.browsers.get_mut(&envelope.id.browser)?;
        let command = entry.session.consume_command(envelope)?;
        Some((
            command,
            entry.native.clone(),
            entry.viewport.clone(),
            entry.client_state.clone(),
        ))
    }

    pub(in crate::registry) fn run_command(&self, envelope: CommandEnvelope) {
        let browser = envelope.id.browser;
        let id = envelope.id;
        let input_event = match &envelope.command {
            BrowserCommand::Input(event) => Some(event.clone()),
            _ => None,
        };
        let touch_event = match &envelope.command {
            BrowserCommand::TouchEvent(touch) => Some(*touch),
            _ => None,
        };
        let drag_target = match &envelope.command {
            BrowserCommand::DragTarget(cmd) => Some(cmd.clone()),
            _ => None,
        };
        // Commit/finish/cancel stop CEF's composition monitoring, which does not
        // guarantee an empty range callback. Their geometry is cleared after the
        // call actually succeeded; an ImeSet instead clears the known old
        // geometry before dispatch so a synchronous callback it triggers is not
        // erased afterwards. Missing/old geometry is never faked as a new one.
        let ime_effect = ime_dispatch_effect(input_event.as_ref());
        let clears_before_dispatch = ime_effect == ImeDispatchEffect::ClearBefore;
        let clears_after_dispatch = ime_effect == ImeDispatchEffect::ClearAfter;
        let mut affects_input = input_event.is_some()
            || touch_event.is_some()
            || drag_target.is_some()
            || matches!(
                &envelope.command,
                BrowserCommand::MouseClick(_) | BrowserCommand::SetFocus(true)
            );
        let (mut ledger, pre_moves, osr_drag_active) = if affects_input {
            let mut state = self.lock();
            let Some(entry) = state.browsers.get_mut(&browser) else {
                return;
            };
            let drag_active = entry.osr_drag_active.load(Ordering::Acquire);
            if entry.native_hwnd.is_some()
                && matches!(&envelope.command, BrowserCommand::SetFocus(true))
            {
                affects_input = false;
                entry.input_mouse_cuts.remove(&id.sequence);
                (None, Vec::new(), drag_active)
            } else {
                if !entry.input_outstanding.contains(&id.sequence)
                    || !entry.session.has_pending_command(id)
                {
                    entry.input_mouse_cuts.remove(&id.sequence);
                    return;
                }
                if entry.input.is_none() || entry.input_outstanding.first() != Some(&id.sequence) {
                    // No CEF FIFO assumption: a later task waits for every smaller
                    // accepted input-affecting sequence and for the native call to retire.
                    if !entry.input_deferred.iter().any(|item| item.id == id)
                        && entry.input_deferred.len() < cef_rs_core::session::COMMAND_CAPACITY
                    {
                        entry.input_deferred.push(envelope);
                    }
                    return;
                }
                let pre_moves = entry
                    .input_mouse_cuts
                    .remove(&id.sequence)
                    .map(|cut| entry.fast_mouse.take_up_to(cut))
                    .unwrap_or_default();
                let ledger = entry.input.take();
                entry.input_shadow = ledger.as_ref().expect("checked input gate").clone();
                (ledger, pre_moves, drag_active)
            }
        } else {
            (None, Vec::new(), false)
        };
        let accepted = self.take_command(envelope);
        if clears_before_dispatch && accepted.is_some() {
            // Owned invalidation only; the wake happens outside every lock.
            self.invalidate_ime(browser);
        }
        // A new ImeSet can synchronously produce a callback during the native
        // call below. Remember the pre-dispatch revision so a successful
        // commit/finish/cancel only clears geometry that no callback replaced.
        let pre_dispatch_revision = if clears_after_dispatch {
            self.ime_revision(browser)
        } else {
            None
        };
        let mut pre_mouse_dispatched = 0u64;
        let result = if let Some((command, native, viewport, client_state)) = accepted {
            if let Some(native) = native {
                if !pre_moves.is_empty()
                    && let Some(ledger_ref) = ledger.as_mut()
                    && let Some(host) = native.host()
                {
                    pre_mouse_dispatched = dispatch_fast_pointer_batch(
                        pre_moves,
                        ledger_ref,
                        &host,
                        &self.audit,
                        osr_drag_active,
                    );
                }
                if let (Some(input), Some(ledger)) = (&input_event, &mut ledger) {
                    native.host().ok_or(EngineError::Closed).and_then(|host| {
                        crate::input::validate_file_drag_viewport(input, viewport.get())?;
                        ledger.dispatch_with_drag_gate(input, &host, &self.audit, osr_drag_active)
                    })
                } else if let (Some(touch), Some(ledger)) = (&touch_event, &mut ledger) {
                    native
                        .host()
                        .ok_or(EngineError::Closed)
                        .and_then(|host| ledger.dispatch_touch(touch, &host, &self.audit))
                } else if let (Some(drag), Some(ledger)) = (&drag_target, &mut ledger) {
                    let osr_drag_data = self.outbound_drags.cloned_drag_data_for_browser(browser);
                    let res = native.host().ok_or(EngineError::Closed).and_then(|host| {
                        ledger.dispatch_drag_target(drag, osr_drag_data, &host, &self.audit)
                    });
                    if res.is_ok()
                        && matches!(
                            drag,
                            cef_rs_core::inbound_drag::InboundDragCommand::Leave
                                | cef_rs_core::inbound_drag::InboundDragCommand::Drop { .. }
                        )
                    {
                        self.reset_drag_target_op(browser);
                    }
                    res
                } else {
                    command.execute(&mut NativeBrowserEngine {
                        browser,
                        native: &native,
                        viewport: &viewport,
                        audit: &self.audit,
                        registry: self,
                        client_state: client_state.as_deref(),
                    })
                }
            } else {
                Err(EngineError::Closed)
            }
        } else {
            Err(EngineError::Closed)
        };
        #[cfg(feature = "test-support")]
        if let Some(w) = self
            .lock()
            .browsers
            .get_mut(&browser)
            .and_then(|e| e.command_pressure.as_mut())
            && w.first_sequence != 0
            && id.sequence >= w.first_sequence
            && id.sequence - w.first_sequence < w.accepted
        {
            if w.first_sequence.checked_add(w.dispatched) != Some(id.sequence) || result.is_err() {
                w.error.get_or_insert_with(|| {
                    format!(
                        "command {} did not dispatch in sequence: {result:?}",
                        id.sequence
                    )
                });
            } else {
                w.dispatched += 1;
            }
        }
        if clears_after_dispatch
            && result.is_ok()
            && let Some(observed) = pre_dispatch_revision
        {
            self.invalidate_stale_ime(browser, observed);
        }
        if affects_input {
            let (next, ime_changed, drain_trailing) = {
                let mut state = self.lock();
                let Some(entry) = state.browsers.get_mut(&browser) else {
                    return;
                };
                let ime_revision = entry.ime.revision();
                let failed = result.err();
                if let Some(mut ledger) = ledger {
                    if let Some(error) = &failed {
                        ledger.last_native_error = Some(error.clone());
                    }
                    entry.input_shadow.admitted = entry
                        .input_shadow
                        .admitted
                        .saturating_add(pre_mouse_dispatched);
                    entry.restore_input(ledger);
                }
                entry.input_outstanding.remove(&id.sequence);
                if failed.is_some() {
                    if let Some(executor) = self.executor() {
                        let _ = Self::queue_reset(
                            browser,
                            entry,
                            &executor,
                            InputResetReason::Rejected,
                        );
                    }
                }
                // Reentrant execution of a later task cannot move its session
                // token until all earlier native input has actually returned.
                let first = entry.input_outstanding.first().copied();
                let next = first
                    .and_then(|sequence| {
                        entry
                            .input_deferred
                            .iter()
                            .position(|item| item.id.sequence == sequence)
                    })
                    .map(|position| entry.input_deferred.remove(position));
                let drain_trailing =
                    next.is_none() && entry.input_outstanding.is_empty() && entry.input.is_some();
                (next, entry.ime.revision() != ime_revision, drain_trailing)
            };
            if ime_changed {
                let _ = self.ui.wake();
            }
            if let Some(next) = next {
                self.run_command(next);
            }
            self.finish_input_reset(browser);
            if drain_trailing {
                self.drain_fast_mouse_moves(browser, false);
            }
        }
    }

    pub(in crate::registry) fn drain_fast_mouse_moves(&self, browser: BrowserId, from_task: bool) {
        let (batch, mut ledger, native, osr_drag_active) = {
            let mut state = self.lock();
            let draining = state.draining;
            let Some(entry) = state.browsers.get_mut(&browser) else {
                return;
            };
            let snap = entry.session.snapshot();
            let eligible = !draining
                && !entry.cleanup_started
                && !entry.session.surface_mode().is_native_child_hwnd()
                && snap.state == SessionState::Alive
                && snap.renderer.state != RendererState::Terminated
                && !entry.session.input_reset_pending()
                && !entry.session.input_retired();
            if !eligible {
                if from_task {
                    let _ = entry.fast_mouse.take_all_for_task();
                }
                return;
            }
            if entry.input.is_none() || !entry.input_outstanding.is_empty() {
                if from_task {
                    entry.fast_mouse.clear_scheduled();
                }
                return;
            }
            let batch = if from_task {
                entry.fast_mouse.take_all_for_task()
            } else {
                entry.fast_mouse.take_remaining_inline()
            };
            if batch.is_empty() {
                return;
            }
            let Some(ledger) = entry.input.take() else {
                return;
            };
            entry.input_shadow = ledger.clone();
            let drag_active = entry.osr_drag_active.load(Ordering::Acquire);
            (batch, ledger, entry.native.clone(), drag_active)
        };
        let mut dispatched = 0u64;
        if let Some(native) = native
            && let Some(host) = native.host()
        {
            dispatched = dispatch_fast_pointer_batch(
                batch,
                &mut ledger,
                &host,
                &self.audit,
                osr_drag_active,
            );
        }
        {
            let mut state = self.lock();
            if let Some(entry) = state.browsers.get_mut(&browser) {
                entry.input_shadow.admitted =
                    entry.input_shadow.admitted.saturating_add(dispatched);
                entry.restore_input(ledger);
            }
        }
        self.finish_input_reset(browser);
    }

    pub(in crate::registry) fn apply_fast_osr_drag(&self, browser: BrowserId) {
        let (sample, native, viewport) = {
            let state = self.lock();
            let draining = state.draining;
            let Some(entry) = state.browsers.get(&browser) else {
                return;
            };
            let snap = entry.session.snapshot();
            let eligible = !draining
                && !entry.cleanup_started
                && !entry.session.surface_mode().is_native_child_hwnd()
                && snap.state == SessionState::Alive
                && snap.renderer.state != RendererState::Terminated
                && !entry.session.input_reset_pending()
                && !entry.session.input_retired();
            let sample = entry.fast_osr_drag.take_for_task();
            if !eligible {
                return;
            }
            let Some(sample) = sample else {
                return;
            };
            (sample, entry.native.clone(), entry.viewport.get())
        };
        let Some(native) = native else {
            return;
        };
        let Some(host) = native.host() else {
            return;
        };
        let Some((was_entered, allowed_ops, enter_data)) = self
            .outbound_drags
            .prepare_osr_drag_move(sample.drag_id, sample.in_view)
        else {
            return;
        };
        if sample.in_view {
            let max_x = (viewport.width - 1).max(0);
            let max_y = (viewport.height - 1).max(0);
            let x = sample.x.clamp(0, max_x);
            let y = sample.y.clamp(0, max_y);
            let modifiers = cef_rs_core::keymap::EVENTFLAG_LEFT_MOUSE_BUTTON
                | cef_rs_core::keymap::modifier_flags(
                    sample.modifiers.shift,
                    sample.modifiers.control,
                    sample.modifiers.alt,
                    sample.modifiers.platform,
                );
            let mouse_evt = MouseEvent { x, y, modifiers };
            if !was_entered && let Some(mut data) = enter_data {
                data.reset_file_contents();
                self.audit.record();
                host.drag_target_drag_enter(Some(&mut data), Some(&mouse_evt), allowed_ops);
            }
            self.audit.record();
            host.drag_target_drag_over(Some(&mouse_evt), allowed_ops);
        } else if was_entered {
            self.audit.record();
            host.drag_target_drag_leave();
            self.update_drag_cursor(
                browser,
                cef_rs_core::outbound_drag::DragOperationMask::NONE,
                true,
            );
        }
    }

    pub(in crate::registry) fn apply_fast_zoom(&self, browser: BrowserId) {
        let (level, native) = {
            let state = self.lock();
            let draining = state.draining;
            let Some(entry) = state.browsers.get(&browser) else {
                return;
            };
            let snap = entry.session.snapshot();
            let eligible = !draining
                && !entry.cleanup_started
                && snap.state == SessionState::Alive
                && snap.renderer.state != RendererState::Terminated;
            let level = entry.fast_zoom.take_for_task();
            if !eligible {
                return;
            }
            let Some(level) = level else {
                return;
            };
            (level, entry.native.clone())
        };
        let Some(native) = native else {
            return;
        };
        let Some(host) = native.host() else {
            return;
        };
        let Ok(requested_milli) = zoom_level_to_milli(level) else {
            return;
        };
        self.audit.record();
        host.set_zoom_level(level);
        let applied_milli = zoom_level_to_milli(host.zoom_level()).unwrap_or(requested_milli);
        self.navigation_event(browser, BrowserEvent::ZoomLevelChanged(applied_milli));
    }

    pub(in crate::registry) fn run_input_reset(&self, id: CommandId) {
        let mut state = self.lock();
        if let Some(entry) = state.browsers.get_mut(&id.browser)
            && entry.session.input_reset_id() == Some(id)
        {
            entry.input_reset_posted = false;
            entry.input_reset_ready = true;
        }
        drop(state);
        self.finish_input_reset(id.browser);
    }

    pub(in crate::registry) fn finish_input_reset(&self, browser: BrowserId) {
        let (mut ledger, native, id) = {
            let mut state = self.lock();
            let Some(entry) = state.browsers.get_mut(&browser) else {
                return;
            };
            if !entry.input_reset_ready
                || entry.input_cleanup_running
                || !entry.input_outstanding.is_empty()
                || !entry.input_deferred.is_empty()
            {
                return;
            }
            let Some(id) = entry.session.input_reset_id() else {
                return;
            };
            let Some(ledger) = entry.input.take() else {
                return;
            };
            entry.input_shadow = ledger.clone();
            entry.input_cleanup_running = true;
            (ledger, entry.native.clone(), id)
        };
        let result = native
            .and_then(|native| native.host())
            .ok_or(EngineError::Closed)
            .map(|host| {
                ledger.cleanup(&host, &self.audit);
            });
        let mut state = self.lock();
        let draining = state.draining;
        let succeeded = result.is_ok();
        let mut deferred_close = None;
        let mut ime_cleared = false;
        if let Some(entry) = state.browsers.get_mut(&browser) {
            let terminal = matches!(
                entry.session.snapshot().state,
                SessionState::Closed | SessionState::CreateFailed
            ) || entry.cleanup_started;
            if let Err(error) = result {
                ledger.cleanup_failed = true;
                ledger.last_native_error = Some(error);
            } else if !terminal {
                entry.session.complete_input_reset(id);
                entry.input_reset_ready = false;
                ledger.cleanup_failed = false;
                entry.input_shadow.cleanup_failed = false;
            } else {
                ledger.cleanup_failed = true;
                ledger.last_native_error = Some(EngineError::Closed);
            }
            // The native composition was actually released: clear any geometry
            // that a callback retained before the reset completed.
            ime_cleared = entry.ime.invalidate();
            entry.restore_input(ledger);
            entry.input_cleanup_running = false;
            entry.sync_fast_mouse_ready(draining);
            if succeeded && !entry.session.input_reset_pending() {
                deferred_close = entry.close_waiting_input.take();
            }
        }
        drop(state);
        if ime_cleared {
            let _ = self.ui.wake();
        }
        if let Some(close) = deferred_close {
            self.close_now_inner(
                browser,
                close.mode,
                close.ticket.as_ref(),
                #[cfg(feature = "test-support")]
                None,
            );
        }
    }
}
