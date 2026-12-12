use super::*;

/// How one accepted input command affects the retained IME anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ImeDispatchEffect {
    /// Keys, mouse and other commands leave geometry untouched.
    None,
    /// A new composition retires the previous anchor before dispatch.
    ClearBefore,
    /// A commit/finish/cancel retires the anchor only after a successful call.
    ClearAfter,
}

pub(super) fn ime_dispatch_effect(event: Option<&InputEvent>) -> ImeDispatchEffect {
    match event.map(|event| &event.kind) {
        Some(InputKind::ImeSet { .. }) => ImeDispatchEffect::ClearBefore,
        Some(
            InputKind::Text(_)
            | InputKind::ReplaceText { .. }
            | InputKind::ImeFinish { .. }
            | InputKind::ImeCancel,
        ) => ImeDispatchEffect::ClearAfter,
        _ => ImeDispatchEffect::None,
    }
}

/// Primitive, owned target for the single supported pointer gesture. Production
/// forwards each call to CEF; the unit test records. The gesture order exists
/// only in `dispatch_mouse_click`, so tests never re-implement it.
pub(super) trait MouseClickTarget {
    fn focus(&mut self, focused: bool);
    fn move_to(&mut self, x: i32, y: i32, modifiers: u32);
    fn button(&mut self, x: i32, y: i32, modifiers: u32, up: bool, click_count: i32);
}

/// One complete left click: focus, move, down, up. Coordinates stay in DIPs;
/// no viewport scale is applied here. Every native entry is audited immediately
/// before the call, exactly like the other commands.
pub(super) fn dispatch_mouse_click(
    click: MouseClick,
    audit: &NativeAudit,
    target: &mut dyn MouseClickTarget,
) {
    let modifiers = cef_rs_core::keymap::modifier_flags(
        click.modifiers.shift,
        click.modifiers.control,
        click.modifiers.alt,
        click.modifiers.platform,
    );
    let click_count = i32::from(click.click_count.get());
    audit.record();
    target.focus(true);
    audit.record();
    target.move_to(click.x, click.y, modifiers);
    audit.record();
    target.button(click.x, click.y, modifiers, false, click_count);
    audit.record();
    target.button(click.x, click.y, modifiers, true, click_count);
}

pub(super) struct NativeMouseClickTarget<'a> {
    pub(in crate::registry) host: &'a BrowserHost,
}

impl MouseClickTarget for NativeMouseClickTarget<'_> {
    fn focus(&mut self, focused: bool) {
        self.host.set_focus(focused as i32);
    }

    fn move_to(&mut self, x: i32, y: i32, modifiers: u32) {
        let event = MouseEvent { x, y, modifiers };
        self.host.send_mouse_move_event(Some(&event), 0);
    }

    fn button(&mut self, x: i32, y: i32, modifiers: u32, up: bool, click_count: i32) {
        let event = MouseEvent { x, y, modifiers };
        self.host.send_mouse_click_event(
            Some(&event),
            MouseButtonType::LEFT,
            up as i32,
            click_count,
        );
    }
}

/// Task-local native adapter. No registry lock is held during engine execution.
pub(super) struct NativeBrowserEngine<'a> {
    pub(in crate::registry) browser: BrowserId,
    pub(in crate::registry) native: &'a Browser,
    pub(in crate::registry) viewport: &'a ViewportState,
    pub(in crate::registry) audit: &'a NativeAudit,
    pub(in crate::registry) registry: &'a UiRegistry,
    pub(in crate::registry) client_state: Option<&'a BrowserClientState>,
}

impl BrowserEngine for NativeBrowserEngine<'_> {
    fn execute(&mut self, envelope: CommandEnvelope) -> Result<(), EngineError> {
        let host = self.native.host().ok_or(EngineError::Closed)?;
        match envelope.command {
            BrowserCommand::Navigate(url) => {
                if let Some(state) = self.client_state {
                    state.clear_pending_post();
                    state.approve_host_navigation(&url);
                }
                let frame = self.native.main_frame().ok_or(EngineError::NotReady)?;
                self.audit.record();
                frame.load_url(Some(&CefString::from(url.as_str())));
            }
            BrowserCommand::LoadUrlWithPostData {
                url,
                post_data,
                content_type,
            } => {
                let state = self.client_state.ok_or(EngineError::NotReady)?;
                let target_origin = state
                    .policy
                    .rules
                    .canonical_origin_for(&url)
                    .ok_or(EngineError::InvalidRequest)?;
                state.clear_pending_post();
                state.approve_host_navigation(&url);
                let frame = self.native.main_frame().ok_or(EngineError::NotReady)?;
                let current_url = CefString::from(&frame.url()).to_string();
                let same_origin = frame.is_valid() != 0
                    && state
                        .policy
                        .rules
                        .canonical_origin_for(&current_url)
                        .as_deref()
                        == Some(target_origin.as_str());
                if same_origin {
                    let mut req = crate::client::BrowserClientState::build_post_cef_request(
                        &url,
                        &post_data,
                        content_type.as_deref(),
                    )?;
                    self.audit.record();
                    frame.load_request(Some(&mut req));
                } else {
                    let bootstrap_url =
                        state.arm_pending_post(target_origin, url, post_data, content_type);
                    self.audit.record();
                    frame.load_url(Some(&CefString::from(bootstrap_url.as_str())));
                }
            }
            BrowserCommand::Back => {
                if let Some(state) = self.client_state {
                    state.clear_pending_post();
                }
                self.audit.record();
                self.native.go_back();
            }
            BrowserCommand::Forward => {
                if let Some(state) = self.client_state {
                    state.clear_pending_post();
                }
                self.audit.record();
                self.native.go_forward();
            }
            BrowserCommand::Reload => {
                if let Some(state) = self.client_state {
                    state.clear_pending_post();
                }
                self.audit.record();
                self.native.reload();
            }
            BrowserCommand::StopLoading => {
                if let Some(state) = self.client_state {
                    state.clear_pending_post();
                }
                self.audit.record();
                self.native.stop_load();
            }
            BrowserCommand::SetFocus(focused) => {
                self.audit.record();
                host.set_focus(focused as i32);
            }
            BrowserCommand::SetVisible(visible) => {
                if let Some((browser_hwnd, rect)) = self
                    .registry
                    .native_set_visible_state(self.browser, visible)
                {
                    if let Some(hwnd) = browser_hwnd {
                        self.audit.record();
                        if visible {
                            let _ = crate::native_hwnd::show_native_hwnd(hwnd, rect);
                        } else {
                            let _ = crate::native_hwnd::hide_native_hwnd(hwnd);
                        }
                    }
                } else {
                    if let Some(state) = self.client_state {
                        state
                            .set_visible(visible)
                            .map_err(|_| EngineError::Closed)?;
                    }
                    self.audit.record();
                    host.was_hidden(!visible as i32);
                }
            }
            BrowserCommand::SetViewport(next) => {
                let scale_changed = self.viewport.get().scale != next.scale;
                if let Some(state) = self.client_state {
                    state
                        .set_viewport(next)
                        .map_err(|_| EngineError::InvalidRequest)?;
                } else {
                    self.viewport.set(next);
                }
                if scale_changed {
                    self.audit.record();
                    host.notify_screen_info_changed();
                }
                self.audit.record();
                host.was_resized();
            }
            BrowserCommand::SetNativeBounds(rect) => {
                rect.validate().map_err(|_| EngineError::InvalidRequest)?;
                let (browser_hwnd, visible) = self
                    .registry
                    .update_native_bounds_state(self.browser, rect)?;
                if let Some(hwnd) = browser_hwnd {
                    self.audit.record();
                    if !visible || rect.is_empty() {
                        let _ = crate::native_hwnd::hide_native_hwnd(hwnd);
                    } else {
                        let _ = crate::native_hwnd::apply_native_bounds(hwnd, rect);
                    }
                }
            }
            BrowserCommand::NotifyParentMoved => {
                self.audit.record();
                host.notify_move_or_resize_started();
            }
            BrowserCommand::SetScreenOrigin { x_px, y_px } => {
                let (origin_changed, monitor_changed) = self.viewport.set_screen_origin(x_px, y_px);
                if origin_changed {
                    self.audit.record();
                    host.notify_move_or_resize_started();
                }
                if monitor_changed {
                    self.audit.record();
                    host.notify_screen_info_changed();
                }
            }
            BrowserCommand::SetClientOffset { x_dip, y_dip } => {
                let _ = self.viewport.set_client_offset(x_dip, y_dip);
            }
            BrowserCommand::MouseClick(click) => {
                let mut target = NativeMouseClickTarget { host: &host };
                dispatch_mouse_click(click, self.audit, &mut target);
            }
            BrowserCommand::Input(_) | BrowserCommand::ResetInput(_) => {
                return Err(EngineError::InvalidRequest);
            }
            BrowserCommand::SetZoomLevel(level) => {
                let requested_milli =
                    zoom_level_to_milli(level).map_err(|_| EngineError::InvalidRequest)?;
                self.audit.record();
                host.set_zoom_level(level);
                let applied_milli =
                    zoom_level_to_milli(host.zoom_level()).unwrap_or(requested_milli);
                self.registry
                    .navigation_event(self.browser, BrowserEvent::ZoomLevelChanged(applied_milli));
            }
            BrowserCommand::SetAudioMuted(muted) => {
                self.audit.record();
                host.set_audio_muted(i32::from(muted));
                let applied = host.is_audio_muted() != 0;
                self.registry
                    .navigation_event(self.browser, BrowserEvent::AudioMutedChanged(applied));
            }
            BrowserCommand::ResolveBeforeUnload { request, allow } => {
                self.registry.answer_before_unload(request, allow)?;
            }
            BrowserCommand::ExecuteJavaScript {
                script,
                frame_scope,
            } => {
                crate::js_bridge_native::execute_javascript(
                    self.native,
                    self.audit,
                    self.client_state,
                    &script,
                    &frame_scope,
                )?;
            }
            BrowserCommand::EvaluateScript {
                id,
                script,
                frame_scope,
                timeout_ms,
            } => {
                if self.registry.eval_is_pending(id) {
                    if let Some(executor) = self.registry.executor() {
                        let delay_ms = i64::try_from(timeout_ms).unwrap_or(i64::MAX);
                        let _ = executor.post_delayed(TaskPayload::EvalTimeout { id }, delay_ms);
                    }
                    if let Err(err) = crate::js_bridge_native::send_eval_request(
                        self.browser,
                        self.native,
                        self.audit,
                        self.client_state,
                        id,
                        &script,
                        &frame_scope,
                    ) {
                        self.registry.complete_eval(id, None, EvalOutcome::Err(err));
                    }
                }
            }
            BrowserCommand::PostJsMessage { payload_json } => {
                crate::js_bridge_native::send_post_js_message(
                    self.browser,
                    self.native,
                    self.audit,
                    self.client_state,
                    &payload_json,
                )?;
            }
            BrowserCommand::PostBinaryMessage { channel, payload } => {
                crate::js_bridge_native::send_post_binary_message(
                    self.browser,
                    self.native,
                    self.audit,
                    self.client_state,
                    &channel,
                    &payload,
                )?;
            }
            BrowserCommand::FinishOutboundDrag(finish) => {
                let (done, native_drag) = self.registry.outbound_drags.complete(finish)?;
                self.registry.clear_osr_drag_active(self.browser);
                let target_left = self.registry.take_inbound_drag_active(self.browser)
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
                self.registry.reset_drag_target_op(self.browser);
                self.registry.clear_input_buttons(self.browser);
                drop(native_drag);
            }
            BrowserCommand::FinishOsrDrag(finish) => {
                let (done, mut native_drag) = self.registry.outbound_drags.complete(
                    cef_rs_core::outbound_drag::OutboundDragFinish {
                        drag_id: finish.drag_id,
                        x: finish.x,
                        y: finish.y,
                        operation: cef_rs_core::outbound_drag::DragOperationMask::NONE,
                    },
                )?;
                self.registry.clear_osr_drag_active(self.browser);
                let target_op = self.registry.drag_target_operation(self.browser);
                let allowed_mask = native_drag
                    .as_ref()
                    .map_or(cef_rs_core::outbound_drag::DragOperationMask::EVERY, |nd| {
                        crate::outbound_drag::cef_mask_to_core(nd.allowed_ops)
                    });
                let effective_op =
                    cef_rs_core::outbound_drag::DragOperationMask(target_op.0 & allowed_mask.0);
                let key_mods = cef_rs_core::keymap::modifier_flags(
                    finish.modifiers.shift,
                    finish.modifiers.control,
                    finish.modifiers.alt,
                    finish.modifiers.platform,
                );
                let vp = self.viewport.get();
                let clamped_x = done.x.clamp(0, (vp.width - 1).max(0));
                let clamped_y = done.y.clamp(0, (vp.height - 1).max(0));
                let final_op = if finish.allow_drop
                    && effective_op != cef_rs_core::outbound_drag::DragOperationMask::NONE
                {
                    let cef_allowed = native_drag.as_ref().map_or_else(
                        || {
                            crate::outbound_drag::core_mask_to_cef(
                                cef_rs_core::outbound_drag::DragOperationMask::EVERY,
                            )
                        },
                        |nd| nd.allowed_ops,
                    );
                    let over_evt = MouseEvent {
                        x: clamped_x,
                        y: clamped_y,
                        modifiers: key_mods | cef_rs_core::keymap::EVENTFLAG_LEFT_MOUSE_BUTTON,
                    };
                    if let Some(nd) = native_drag.as_mut()
                        && !nd.target_entered
                        && let Some(mut data) = nd.drag_data.clone()
                    {
                        data.reset_file_contents();
                        self.audit.record();
                        host.drag_target_drag_enter(Some(&mut data), Some(&over_evt), cef_allowed);
                        nd.target_entered = true;
                    }
                    self.audit.record();
                    host.drag_target_drag_over(Some(&over_evt), cef_allowed);
                    let drop_evt = MouseEvent {
                        x: clamped_x,
                        y: clamped_y,
                        modifiers: key_mods,
                    };
                    self.audit.record();
                    host.drag_target_drop(Some(&drop_evt));
                    effective_op.preferred_single_op()
                } else {
                    if native_drag.as_ref().is_some_and(|nd| nd.target_entered) {
                        self.audit.record();
                        host.drag_target_drag_leave();
                    }
                    cef_rs_core::outbound_drag::DragOperationMask::NONE
                };
                self.audit.record();
                host.drag_source_ended_at(
                    clamped_x,
                    clamped_y,
                    crate::outbound_drag::core_mask_to_cef(final_op),
                );
                self.audit.record();
                host.drag_source_system_drag_ended();
                self.registry.reset_drag_target_op(self.browser);
                self.registry.clear_input_buttons(self.browser);
                drop(native_drag);
            }
            BrowserCommand::SetAccessibilityState(feature_state) => {
                if let Some(state) = self.client_state {
                    state
                        .accessibility
                        .set_enabled(feature_state == CefFeatureState::Enabled);
                }
                self.audit.record();
                host.set_accessibility_state(crate::accessibility::cef_feature_to_state(
                    feature_state,
                ));
            }
            BrowserCommand::RecoverGpuCapture => {
                let (capture, store) = {
                    let state = self.registry.lock();
                    let Some(entry) = state.browsers.get(&self.browser) else {
                        return Err(EngineError::Closed);
                    };
                    (entry.capture.clone(), entry.store.clone())
                };
                let Some(capture) = capture else {
                    return Err(EngineError::NotReady);
                };
                match capture.recover_gpu_device() {
                    Ok(()) => {
                        if let Ok(wake) = store.invalidate(SurfaceKind::View) {
                            wake_frames(&store, &self.registry.ui, wake);
                        }
                        self.audit.record();
                        host.invalidate(PaintElementType::VIEW);
                        self.registry
                            .record_diagnostic(cef_rs_core::ports::DiagnosticEvent::new(
                                Some(self.browser),
                                cef_rs_core::ports::DiagnosticLevel::Info,
                                cef_rs_core::ports::DiagnosticKind::GpuRecovery,
                                None,
                                "OSR D3D11 capture device recovered and invalidated",
                            ));
                        self.registry
                            .navigation_event(self.browser, BrowserEvent::GpuCaptureRecovered);
                    }
                    Err(err) => {
                        let code = match err {
                            EngineError::Capture { code, .. } | EngineError::Backend { code } => {
                                code
                            }
                            _ => None,
                        };
                        self.registry
                            .record_diagnostic(cef_rs_core::ports::DiagnosticEvent::new(
                                Some(self.browser),
                                cef_rs_core::ports::DiagnosticLevel::Error,
                                cef_rs_core::ports::DiagnosticKind::GpuRecovery,
                                code,
                                format!("OSR D3D11 capture recovery failed: {err:?}"),
                            ));
                        self.registry.navigation_event(
                            self.browser,
                            BrowserEvent::GpuCaptureRecoveryFailed { code },
                        );
                        return Err(err);
                    }
                }
            }
            BrowserCommand::TouchEvent(_) | BrowserCommand::DragTarget(_) => {
                return Err(EngineError::InvalidRequest);
            }
        }
        Ok(())
    }
}
