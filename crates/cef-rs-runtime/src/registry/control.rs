use super::*;

/// Owned by the public `BrowserHandle`; it never exposes a native pointer.
pub(crate) struct RuntimeBrowserControl {
    pub(in crate::registry) browser: BrowserId,
    pub(in crate::registry) executor: Arc<Executor>,
    pub(in crate::registry) registry: Arc<UiRegistry>,
    pub(in crate::registry) fast_mouse: Option<Arc<FastMouseMoveQueue>>,
    pub(in crate::registry) fast_osr_drag: Option<Arc<FastOsrDragSlot>>,
    pub(in crate::registry) fast_zoom: Option<Arc<FastZoomSlot>>,
    pub(in crate::registry) routing: Option<Arc<crate::client::PopupAndNavRoutingState>>,
    pub(in crate::registry) next_close: AtomicU64,
    pub(in crate::registry) active_close: Mutex<Option<CloseTicket>>,
}

impl RuntimeBrowserControl {
    pub(crate) fn new(
        browser: BrowserId,
        executor: Arc<Executor>,
        registry: Arc<UiRegistry>,
    ) -> Arc<Self> {
        let (fast_mouse, fast_osr_drag, fast_zoom, routing) = {
            let state = registry.lock();
            state
                .browsers
                .get(&browser)
                .map_or((None, None, None, None), |entry| {
                    (
                        Some(Arc::clone(&entry.fast_mouse)),
                        Some(Arc::clone(&entry.fast_osr_drag)),
                        Some(Arc::clone(&entry.fast_zoom)),
                        Some(Arc::clone(&entry.routing)),
                    )
                })
        };
        Arc::new(Self {
            browser,
            executor,
            registry,
            fast_mouse,
            fast_osr_drag,
            fast_zoom,
            routing,
            next_close: AtomicU64::new(1),
            active_close: Mutex::new(None),
        })
    }
}

impl BrowserControl for RuntimeBrowserControl {
    fn submit(&self, command: BrowserCommand) -> Result<CommandId, EngineError> {
        if self.executor.is_stopped() {
            return Err(EngineError::Closed);
        }
        self.registry
            .submit_command(self.browser, &self.executor, command)
    }

    fn is_fast_input_ready(&self) -> bool {
        !self.executor.is_stopped()
            && self
                .fast_mouse
                .as_ref()
                .is_some_and(|queue| queue.is_ready())
    }

    fn submit_mouse_move_fast(
        &self,
        x: i32,
        y: i32,
        leaving: bool,
        modifiers: MouseModifiers,
    ) -> Result<(), EngineError> {
        if self.executor.is_stopped() {
            return Err(EngineError::Closed);
        }
        let Some(queue) = self.fast_mouse.as_ref() else {
            return Err(EngineError::Closed);
        };
        let should_post = queue.enqueue(x, y, leaving, modifiers)?;
        if should_post
            && let Err(err) = self.executor.post(TaskPayload::DrainMouseMoves {
                browser: self.browser,
            })
        {
            queue.clear_scheduled();
            return Err(err);
        }
        Ok(())
    }

    fn submit_mouse_wheel_fast(
        &self,
        x: i32,
        y: i32,
        delta_x: i32,
        delta_y: i32,
        modifiers: MouseModifiers,
    ) -> Result<(), EngineError> {
        if self.executor.is_stopped() {
            return Err(EngineError::Closed);
        }
        let Some(queue) = self.fast_mouse.as_ref() else {
            return Err(EngineError::Closed);
        };
        let should_post = queue.enqueue_wheel(x, y, delta_x, delta_y, modifiers)?;
        if should_post
            && let Err(err) = self.executor.post(TaskPayload::DrainMouseMoves {
                browser: self.browser,
            })
        {
            queue.clear_scheduled();
            return Err(err);
        }
        Ok(())
    }

    fn submit_zoom_level_fast(&self, level: f64) -> Result<(), EngineError> {
        if self.executor.is_stopped() {
            return Err(EngineError::Closed);
        }
        let Some(slot) = self.fast_zoom.as_ref() else {
            return Err(EngineError::Closed);
        };
        let should_post = slot.enqueue(level)?;
        if should_post
            && let Err(err) = self.executor.post(TaskPayload::ApplyZoom {
                browser: self.browser,
            })
        {
            slot.clear_scheduled();
            return Err(err);
        }
        Ok(())
    }

    fn submit_osr_drag_move_fast(
        &self,
        drag_id: cef_rs_core::outbound_drag::DragSessionId,
        x: i32,
        y: i32,
        modifiers: MouseModifiers,
        in_view: bool,
    ) -> Result<(), EngineError> {
        if drag_id.browser != self.browser {
            return Err(EngineError::WrongRuntime);
        }
        if self.executor.is_stopped() {
            return Err(EngineError::Closed);
        }
        let Some(slot) = self.fast_osr_drag.as_ref() else {
            return Err(EngineError::Closed);
        };
        let should_post = slot.enqueue(FastOsrDragSample {
            drag_id,
            x,
            y,
            modifiers,
            in_view,
        })?;
        if should_post
            && let Err(err) = self.executor.post(TaskPayload::UpdateOsrDrag {
                browser: self.browser,
            })
        {
            slot.clear_scheduled();
            return Err(err);
        }
        Ok(())
    }

    fn snapshot(&self) -> BrowserSnapshot {
        self.registry.snapshot(self.browser)
    }

    fn input_snapshot(&self) -> Result<InputSnapshot, EngineError> {
        self.registry.input_snapshot(self.browser)
    }

    fn ime_snapshot(&self) -> Result<ImeSnapshot, EngineError> {
        self.registry.ime_snapshot(self.browser)
    }

    fn take_ux_events(&self) -> Vec<BrowserEvent> {
        self.registry.take_ux_events(self.browser)
    }

    fn take_js_events(&self) -> Vec<BrowserEvent> {
        self.registry.take_js_events(self.browser)
    }

    fn take_view_events(&self) -> Vec<BrowserEvent> {
        self.registry.take_view_events(self.browser)
    }

    fn evaluate_script(
        &self,
        script: String,
        frame_scope: JsFrameScope,
        timeout_ms: u64,
    ) -> Result<EvalRequestId, EngineError> {
        if self.executor.is_stopped() {
            return Err(EngineError::Closed);
        }
        self.registry.submit_eval(
            self.browser,
            &self.executor,
            script,
            frame_scope,
            timeout_ms,
        )
    }

    fn request_close(&self, mode: CloseMode) -> CloseTicket {
        let ticket = {
            let mut active = self
                .active_close
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(ticket) = active.as_ref()
                && ticket.result() == CloseResult::Pending
            {
                ticket.clone()
            } else {
                let sequence = self.next_close.fetch_add(1, Ordering::Relaxed);
                let (ticket, completion) = CloseTicket::pending(self.browser, sequence);
                self.registry
                    .attach_close_completion(self.browser, completion);
                *active = Some(ticket.clone());
                ticket
            }
        };
        // Drop the ticket lock before a host wake or native-task admission.
        // Keep the registered completion alive for a nested request to reuse.
        let _ = self
            .registry
            .schedule_browser_close(self.browser, mode, Some(&ticket));
        ticket
    }

    fn drag_target_operation(&self) -> cef_rs_core::outbound_drag::DragOperationMask {
        self.registry.drag_target_operation(self.browser)
    }

    fn set_popup_policy(&self, policy: cef_rs_core::host_capabilities::PopupPolicy) {
        if let Some(routing) = self.routing.as_ref() {
            routing.set_popup_policy(policy);
        }
    }

    fn popup_policy(&self) -> cef_rs_core::host_capabilities::PopupPolicy {
        self.routing.as_ref().map_or(
            cef_rs_core::host_capabilities::PopupPolicy::Auto,
            |routing| routing.popup_policy(),
        )
    }

    fn set_popup_filter(&self, filter: Option<cef_rs_core::host_capabilities::PopupFilter>) {
        if let Some(routing) = self.routing.as_ref() {
            routing.set_popup_filter(filter);
        }
    }

    fn set_popup_ui_listener_active(&self, active: bool) {
        if let Some(routing) = self.routing.as_ref() {
            routing.set_popup_ui_listener_active(active);
        }
    }

    fn set_navigation_filter(
        &self,
        filter: Option<cef_rs_core::host_capabilities::NavigationFilter>,
    ) {
        if let Some(routing) = self.routing.as_ref() {
            routing.set_navigation_filter(filter);
        }
    }

    fn set_extended_event_mask(&self, mask: u32) {
        if let Some(routing) = self.routing.as_ref() {
            routing.set_extended_event_mask(mask);
        }
    }

    fn set_drag_enter_filter(
        &self,
        filter: Option<cef_rs_core::host_capabilities::DragEnterFilter>,
    ) {
        if let Some(routing) = self.routing.as_ref() {
            routing.set_drag_enter_filter(filter);
        }
    }

    fn set_focus_filter(&self, filter: Option<cef_rs_core::host_capabilities::SetFocusFilter>) {
        if let Some(routing) = self.routing.as_ref() {
            routing.set_focus_filter(filter);
        }
    }

    fn set_pre_key_filter(&self, filter: Option<cef_rs_core::host_capabilities::PreKeyFilter>) {
        if let Some(routing) = self.routing.as_ref() {
            routing.set_pre_key_filter(filter);
        }
    }

    fn set_key_event_filter(&self, filter: Option<cef_rs_core::host_capabilities::KeyEventFilter>) {
        if let Some(routing) = self.routing.as_ref() {
            routing.set_key_event_filter(filter);
        }
    }

    fn set_protocol_execution_filter(
        &self,
        filter: Option<cef_rs_core::host_capabilities::ProtocolExecutionFilter>,
    ) {
        if let Some(routing) = self.routing.as_ref() {
            routing.set_protocol_execution_filter(filter);
        }
    }

    fn set_browser_host_capabilities(
        &self,
        capabilities: Option<cef_rs_core::host_capabilities::HostCapabilities>,
    ) {
        if let Some(routing) = self.routing.as_ref() {
            routing.set_browser_host_capabilities(capabilities);
        }
    }

    fn set_browser_resource_interceptor(
        &self,
        interceptor: Option<Arc<dyn cef_rs_core::custom_schemes::ResourceInterceptor>>,
    ) {
        if let Some(routing) = self.routing.as_ref() {
            routing.set_browser_resource_interceptor(interceptor);
        }
    }
}

/// Call under the registry state lock, which also protects ticket completion.
/// An unticketed Runtime drain/probe keeps the existing Browser-wide behavior.
pub(super) fn pending_close_ticket(browser: BrowserId, ticket: Option<&CloseTicket>) -> bool {
    ticket.is_none_or(|ticket| ticket.browser == browser && ticket.result() == CloseResult::Pending)
}

/// One pending frame/state wake belongs to the mailbox, not to the observer's
/// acceptance result. Neither the CEF callback nor this function borrows host UI state.
pub(crate) fn wake_frames(
    mailbox: &FrameMailbox,
    ui: &Arc<dyn UiDispatcher>,
    ticket: Option<WakeTicket>,
) {
    if let Some(ticket) = ticket {
        if ui.wake().is_err() {
            mailbox.wake_failed(ticket);
        }
    }
}
