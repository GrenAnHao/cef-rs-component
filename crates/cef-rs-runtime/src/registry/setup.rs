use super::*;

impl UiRegistry {
    pub(crate) fn new(
        runtime: RuntimeGeneration,
        events: Arc<dyn BrowserEventSink>,
        frames: Arc<dyn FrameSink>,
        ui: Arc<dyn UiDispatcher>,
        audit: Arc<NativeAudit>,
    ) -> Arc<Self> {
        let devtools = Arc::new(crate::devtools::DevToolsLedger::new(runtime));
        Arc::new(Self {
            runtime,
            events,
            frames,
            ui,
            state: Mutex::new(RegistryState {
                browsers: BTreeMap::new(),
                draining: false,
            }),
            requests: Mutex::new(BTreeMap::new()),
            executor: OnceLock::new(),
            profiles: OnceLock::new(),
            flushes: OnceLock::new(),
            profile_cookies: OnceLock::new(),
            policy: OnceLock::new(),
            dialogs: BeforeUnloadRequests::new(),
            menus: crate::menu_native::NativeMenus::new(),
            menu_bridge: crate::menu_bridge::MenuBridge::new(),
            sources: crate::source_view::SourceViews::new(),
            finds: crate::find::Finds::new(),
            host_find_source: crate::host_find_source::HostFindSourceBook::new(),
            prints: crate::print_operations::PrintOperations::default(),
            auxiliary_native: crate::devtools::resources::NativeAuxiliaries::new(devtools.clone()),
            auxiliary_windows: crate::devtools::windows::NativeWindows::new(devtools.clone()),
            popups: crate::popup_window::PopupLedger::new(),
            host_requests: crate::host_requests::HostRequestManager::new(),
            pdf_exports: crate::pdf_export::PdfExportRegistry::new(),
            nav_history: crate::navigation_history::NavigationHistoryRegistry::new(),
            headless_cdp: crate::headless_cdp::HeadlessCdpManager::new(),
            outbound_drags: crate::outbound_drag::OutboundDragManager::new(),
            frame_texts: crate::frame_text::FrameTextLedger::new(),
            url_requests: OnceLock::new(),
            devtools,
            #[cfg(feature = "test-support")]
            probe_dialogs: Mutex::new(BTreeMap::new()),
            #[cfg(feature = "test-support")]
            probe_renderers: Mutex::new(BTreeMap::new()),
            #[cfg(feature = "test-support")]
            probe_reset_notifications: Mutex::new(BTreeMap::new()),
            dialog_requested: AtomicU64::new(0),
            dialog_answered: AtomicU64::new(0),
            dialog_invalidated: AtomicU64::new(0),
            dialog_timeouts: AtomicU64::new(0),
            seq: AtomicU64::new(0),
            closed: AtomicU64::new(0),
            frame_count: AtomicU64::new(0),
            observed: AtomicU8::new(0),
            #[cfg(any(test, feature = "test-support"))]
            request_seq: AtomicU64::new(0),
            cancelled_requests: AtomicU64::new(0),
            menu_structure: AtomicBool::new(false),
            menu_navigation: AtomicBool::new(false),
            host_menu_items: AtomicU64::new(0),
            menu_handler_requests: AtomicU64::new(0),
            menu_handler_bound: AtomicU64::new(0),
            evals: Mutex::new(EvalLedger::new()),
            view_events: Mutex::new(BTreeMap::new()),
            js_messages_dropped: AtomicU64::new(0),
            audit,
            diagnostics: Mutex::new(None),
            windowless_rendering_enabled: AtomicBool::new(true),
            target_adapter_luid: Mutex::new(None),
        })
    }

    pub(crate) fn set_diagnostics_sink(
        &self,
        sink: Option<Arc<dyn cef_rs_core::ports::DiagnosticsSink>>,
    ) {
        *self
            .diagnostics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = sink;
    }

    pub(crate) fn record_diagnostic(&self, event: cef_rs_core::ports::DiagnosticEvent) {
        let sink = self
            .diagnostics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(sink) = sink {
            sink.record(event);
        }
    }

    pub(crate) fn set_windowless_rendering_enabled(&self, enabled: bool) {
        self.windowless_rendering_enabled
            .store(enabled, Ordering::Release);
    }

    pub(crate) fn windowless_rendering_enabled(&self) -> bool {
        self.windowless_rendering_enabled.load(Ordering::Acquire)
    }

    pub(crate) fn set_target_adapter_luid(&self, luid: Option<(i32, u32)>) {
        *self
            .target_adapter_luid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = luid;
    }

    pub(crate) fn target_adapter_luid(&self) -> Option<(i32, u32)> {
        *self
            .target_adapter_luid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn note_probe_dialog_reset(&self, browser: BrowserId) {
        *self
            .probe_reset_notifications
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(browser)
            .or_default() += 1;
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn probe_dialog_reset_count(&self, browser: BrowserId) -> u64 {
        self.probe_reset_notifications
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&browser)
            .copied()
            .unwrap_or(0)
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn probe_dialog_status(
        &self,
        browser: BrowserId,
        action: crate::dialog_probe::DialogProbeAction,
    ) -> Option<bool> {
        self.probe_dialogs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&browser)
            .and_then(|v| v.status(action))
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn probe_dialog_references(&self) -> usize {
        self.probe_dialogs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|v| v.has_reference())
            .count()
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn probe_renderer_enabled(&self, browser: BrowserId) -> Option<bool> {
        self.probe_renderers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&browser)
            .and_then(|v| v.enabled())
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn probe_renderer_crash_submitted(&self, browser: BrowserId) -> bool {
        self.probe_renderers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&browser)
            .is_some_and(|v| v.crash_submitted())
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn probe_renderer_references(&self) -> usize {
        self.probe_renderers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|v| v.has_reference())
            .count()
    }
    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn retire_probe_renderer(&self, browser: BrowserId) {
        let probe = self
            .probe_renderers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&browser);
        if let Some(probe) = probe {
            probe.retire();
        }
    }
    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn retire_probe_dialog(&self, browser: BrowserId) {
        let probe = self
            .probe_dialogs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&browser);
        if let Some(probe) = probe {
            probe.retire();
        }
    }
    pub(crate) fn snapshot_count(&self) -> usize {
        self.lock().browsers.len()
    }

    pub(crate) fn attach_executor(&self, executor: &Arc<Executor>) {
        let _ = self.executor.set(Arc::downgrade(executor));
    }

    pub(crate) fn attach_profiles(&self, profiles: &Arc<ProfileManager>) {
        let _ = self.profiles.set(Arc::downgrade(profiles));
    }

    pub(crate) fn attach_flushes(&self, flushes: &Arc<CookieFlushRegistry>) {
        let _ = self.flushes.set(Arc::downgrade(flushes));
    }

    pub(crate) fn attach_profile_cookies(
        &self,
        profile_cookies: &Arc<crate::profile_cookies::ProfileCookieRegistry>,
    ) {
        let _ = self.profile_cookies.set(Arc::downgrade(profile_cookies));
    }

    pub(crate) fn attach_policy(&self, policy: Arc<NativePolicy>) {
        let _ = self.policy.set(policy);
    }

    pub(crate) fn attach_url_requests(
        &self,
        url_requests: &Arc<crate::url_request::UrlRequestManager>,
    ) {
        let _ = self.url_requests.set(Arc::downgrade(url_requests));
    }

    pub(crate) fn url_requests(&self) -> Option<Arc<crate::url_request::UrlRequestManager>> {
        self.url_requests.get().and_then(Weak::upgrade)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_outbound_drag_osr(
        &self,
        browser: BrowserId,
        _host: &cef::BrowserHost,
        payload: cef_rs_core::outbound_drag::DraggedPayload,
        allowed_ops: cef_rs_core::outbound_drag::DragOperationMask,
        cef_allowed_ops: cef::DragOperationsMask,
        cloned_drag_data: cef::DragData,
        x: i32,
        y: i32,
    ) -> Result<(), EngineError> {
        let (drag_flag, fast_mouse, drag_target_op) = {
            let state = self.lock();
            if state.draining {
                return Err(EngineError::Closing);
            }
            let Some(entry) = state.browsers.get(&browser) else {
                return Err(EngineError::Closed);
            };
            if entry.cleanup_started || entry.session.snapshot().state != SessionState::Alive {
                return Err(EngineError::Closing);
            }
            (
                entry.osr_drag_active.clone(),
                entry.fast_mouse.clone(),
                entry.drag_target_op.clone(),
            )
        };
        cloned_drag_data.reset_file_contents();
        let started = self.outbound_drags.begin_osr(
            browser,
            payload,
            allowed_ops,
            cef_allowed_ops,
            cloned_drag_data,
            x,
            y,
        )?;
        drag_flag.store(true, Ordering::Release);
        fast_mouse.clear_moves();
        drag_target_op.store(0, Ordering::Release);
        self.clear_input_buttons(browser);
        self.navigation_event(browser, BrowserEvent::StartOutboundDrag(started));
        Ok(())
    }

    pub(crate) fn update_drag_cursor(
        &self,
        browser: BrowserId,
        op: cef_rs_core::outbound_drag::DragOperationMask,
        notify_outbound: bool,
    ) {
        let target_op = self
            .lock()
            .browsers
            .get(&browser)
            .map(|e| e.drag_target_op.clone());
        if let Some(atomic) = target_op {
            atomic.store(op.0, Ordering::Release);
        }
        if notify_outbound && self.outbound_drags.update_cursor(browser, op) {
            self.navigation_event(browser, BrowserEvent::OutboundDragCursorChanged(op));
        }
    }

    pub(crate) fn reset_drag_target_op(&self, browser: BrowserId) {
        let target_op = self
            .lock()
            .browsers
            .get(&browser)
            .map(|e| e.drag_target_op.clone());
        if let Some(atomic) = target_op {
            atomic.store(0, Ordering::Release);
        }
    }

    pub(crate) fn clear_osr_drag_active(&self, browser: BrowserId) {
        let state = self.lock();
        if let Some(entry) = state.browsers.get(&browser) {
            entry.osr_drag_active.store(false, Ordering::Release);
            entry.fast_osr_drag.clear_pending();
        }
    }

    pub(crate) fn drag_target_operation(
        &self,
        browser: BrowserId,
    ) -> cef_rs_core::outbound_drag::DragOperationMask {
        let target_op = self
            .lock()
            .browsers
            .get(&browser)
            .map(|e| e.drag_target_op.clone());
        match target_op {
            Some(atomic) => {
                cef_rs_core::outbound_drag::DragOperationMask(atomic.load(Ordering::Acquire))
            }
            None => cef_rs_core::outbound_drag::DragOperationMask::NONE,
        }
    }

    pub(crate) fn submit_outbound_drag_finish(
        &self,
        browser: BrowserId,
        executor: &Executor,
        finish: cef_rs_core::outbound_drag::OutboundDragFinish,
    ) -> Result<CommandId, EngineError> {
        if finish.drag_id.browser != browser || browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        let mut state = self.lock();
        let entry = state
            .browsers
            .get_mut(&browser)
            .ok_or(EngineError::Closed)?;
        let envelope = entry.session.admit_outbound_drag_finish(finish)?;
        let id = envelope.id;
        if let Err(error) = executor.post_while_draining(TaskPayload::Command(envelope)) {
            entry.session.cancel_command(id);
            return Err(error);
        }
        Ok(id)
    }

    pub(crate) fn submit_osr_drag_finish(
        &self,
        browser: BrowserId,
        executor: &Executor,
        finish: cef_rs_core::outbound_drag::OsrDragFinish,
    ) -> Result<CommandId, EngineError> {
        if finish.drag_id.browser != browser || browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        let mut state = self.lock();
        let entry = state
            .browsers
            .get_mut(&browser)
            .ok_or(EngineError::Closed)?;
        let envelope = entry.session.admit_osr_drag_finish(finish)?;
        let id = envelope.id;
        if let Err(error) = executor.post_while_draining(TaskPayload::Command(envelope)) {
            entry.session.cancel_command(id);
            return Err(error);
        }
        Ok(id)
    }

    pub(crate) fn ax_tree_slot(
        &self,
        browser: BrowserId,
    ) -> Result<cef_rs_core::accessibility::AxTreeSlot, EngineError> {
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
        Ok(entry.ax_tree.slot())
    }

    pub(crate) fn cursor_slot(
        &self,
        browser: BrowserId,
    ) -> Result<cef_rs_core::cursor::CursorSlot, EngineError> {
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
        Ok(entry.cursor_slot.clone())
    }

    pub(crate) fn native_context_menu_slot(
        &self,
        browser: BrowserId,
    ) -> Result<cef_rs_core::menu::NativeContextMenuSlot, EngineError> {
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
        Ok(entry.native_context_menu.clone())
    }

    pub(crate) fn policy(&self) -> Option<Arc<NativePolicy>> {
        self.policy.get().cloned()
    }

    pub(crate) fn audit_native_entry(&self) {
        self.audit.record();
    }

    pub(in crate::registry) fn profiles(&self) -> Option<Arc<ProfileManager>> {
        self.profiles.get().and_then(Weak::upgrade)
    }

    pub(crate) fn executor(&self) -> Option<Arc<Executor>> {
        self.executor.get().and_then(Weak::upgrade)
    }

    /// The executor needs the same host dispatcher to publish completion
    /// notifications; it is plain owned data, not a host UI borrow.
    pub(crate) fn dispatcher(&self) -> Arc<dyn UiDispatcher> {
        self.ui.clone()
    }

    pub(crate) fn runtime_generation(&self) -> RuntimeGeneration {
        self.runtime
    }
}
