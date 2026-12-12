use super::*;

impl BrowserClientState {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        browser: BrowserId,
        viewport: Arc<ViewportState>,
        store: Arc<FrameMailbox>,
        frames: Arc<dyn FrameSink>,
        ui: Arc<dyn UiDispatcher>,
        registry: Weak<UiRegistry>,
        policy: Arc<NativePolicy>,
        initial_url: &str,
    ) -> Self {
        let recovery = Arc::new(crate::resize::ResizeState::new());
        Self {
            browser,
            viewport,
            recovery: recovery.clone(),
            #[cfg(feature = "test-support")]
            frame_probe: Mutex::new(crate::test_support::FrameProbeState::default()),
            capture: Arc::new(CaptureEndpoint::new(store.budget())),
            frame_sink: CaptureFrameSink {
                mailbox: store.clone(),
                observer: frames,
                ui: ui.clone(),
                recovery: Some(recovery),
            },
            store,
            ui,
            registry,
            active: AtomicBool::new(true),
            find_unmanaged: AtomicBool::new(false),
            #[cfg(test)]
            ime_adapter_test: AtomicBool::new(false),
            #[cfg(feature = "test-support")]
            probe_console_kinds: AtomicU64::new(0),
            #[cfg(feature = "test-support")]
            menu_probe: Arc::new(crate::menu_probe::MenuProbe::new()),
            approved_data: Mutex::new({
                let mut approved = ApprovedDataPages::default();
                approved.approve_host(&policy.rules, initial_url);
                approved
            }),
            options: Arc::new(BrowserOptions::default()),
            cursor: Mutex::new(BrowserCursor::Arrow),
            cursor_slot: cef_rs_core::cursor::CursorSlot::new(),
            native_context_menu: cef_rs_core::menu::NativeContextMenuSlot::new(),
            last_tooltip: Mutex::new(String::new()),
            last_status: Mutex::new(String::new()),
            first_frame_logged: AtomicBool::new(false),
            frame_stats_count: std::sync::atomic::AtomicU64::new(0),
            frame_stats_copy_us_sum: std::sync::atomic::AtomicU64::new(0),
            routing: Arc::new(PopupAndNavRoutingState::new(PopupPolicy::Auto)),
            pending_post: Mutex::new(None),
            next_post_bootstrap_seq: AtomicU64::new(0),
            accessibility: crate::accessibility::RuntimeAccessibilityState::new(false),
            policy,
        }
    }

    /// Builds a `POST` `CefRequest` matching `CefSharp.WebBrowserExtensions.LoadUrlWithPostData`
    /// (`CefSharp/WebBrowserExtensions.cs:866-885`). Under Site Isolation, cross-origin
    /// `CefFrame::LoadRequest` fails with `RESULT_CODE_KILLED_BAD_MESSAGE`
    /// (`INVALID_INITIATOR_ORIGIN`, `.cef/156.0.31_windows_x86_64/include/cef_frame.h:141-146`,
    /// `CefSharp.Test/OffScreen/OffScreenBrowserTests.cs:69-73`), so callers must first
    /// ensure the main frame's committed origin matches `url`.
    pub(crate) fn build_post_cef_request(
        url: &str,
        post_data: &[u8],
        content_type: Option<&str>,
    ) -> Result<Request, cef_rs_core::ports::EngineError> {
        let req =
            cef::request_create().ok_or(cef_rs_core::ports::EngineError::Backend { code: None })?;
        req.set_url(Some(&CefString::from(url)));
        req.set_method(Some(&CefString::from("POST")));
        req.set_flags(cef::sys::cef_urlrequest_flags_t::UR_FLAG_ALLOW_STORED_CREDENTIALS.0);
        let ct = content_type.unwrap_or("application/x-www-form-urlencoded");
        req.set_header_by_name(
            Some(&CefString::from("Content-Type")),
            Some(&CefString::from(ct)),
            1,
        );
        if !post_data.is_empty() {
            let mut pd = cef::post_data_create()
                .ok_or(cef_rs_core::ports::EngineError::Backend { code: None })?;
            let mut elem = cef::post_data_element_create()
                .ok_or(cef_rs_core::ports::EngineError::Backend { code: None })?;
            elem.set_to_bytes(post_data.len(), post_data.as_ptr());
            if pd.add_element(Some(&mut elem)) == 0 {
                return Err(cef_rs_core::ports::EngineError::Backend { code: None });
            }
            req.set_post_data(Some(&mut pd));
        }
        Ok(req)
    }

    pub(crate) fn arm_pending_post(
        &self,
        target_origin: String,
        url: String,
        post_data: Vec<u8>,
        content_type: Option<String>,
    ) -> String {
        let seq = self.next_post_bootstrap_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let bootstrap_url = format!("{target_origin}/__cef_rs_post_bootstrap_{seq}__");
        *self
            .pending_post
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(PendingPostLoad {
            bootstrap_url: bootstrap_url.clone(),
            target_origin,
            url,
            post_data,
            content_type,
            bootstrap_served: false,
        });
        bootstrap_url
    }

    pub(crate) fn clear_pending_post(&self) {
        *self
            .pending_post
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    pub(crate) fn is_post_bootstrap_url(&self, url: &str) -> bool {
        self.pending_post
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|p| p.bootstrap_url == url)
    }

    pub(crate) fn claim_post_bootstrap_response(&self, url: &str, method: &str) -> bool {
        if !self.active.load(Ordering::Acquire) || !method.eq_ignore_ascii_case("GET") {
            return false;
        }
        let mut guard = self
            .pending_post
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(p) = guard.as_mut()
            && !p.bootstrap_served
            && p.bootstrap_url == url
        {
            p.bootstrap_served = true;
            return true;
        }
        false
    }

    pub(crate) fn take_ready_pending_post(&self, loaded_url: &str) -> Option<PendingPostLoad> {
        let mut guard = self
            .pending_post
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.active.load(Ordering::Acquire) {
            *guard = None;
            return None;
        }
        let matches_bootstrap = guard
            .as_ref()
            .is_some_and(|p| p.bootstrap_url == loaded_url);
        if !matches_bootstrap {
            return None;
        }
        let pending = guard.take()?;
        let loaded_origin = self.policy.rules.canonical_origin_for(loaded_url);
        (loaded_origin.as_deref() == Some(pending.target_origin.as_str())).then_some(pending)
    }

    pub(crate) fn with_options(mut self, options: BrowserOptions) -> Self {
        self.options = Arc::new(options);
        self
    }

    pub(crate) fn with_accessibility(
        mut self,
        accessibility: Arc<crate::accessibility::RuntimeAccessibilityState>,
    ) -> Self {
        self.accessibility = accessibility;
        self
    }

    pub(crate) fn with_cursor_slot(mut self, cursor_slot: cef_rs_core::cursor::CursorSlot) -> Self {
        self.cursor_slot = cursor_slot;
        self
    }

    pub(crate) fn with_native_context_menu(
        mut self,
        native_context_menu: cef_rs_core::menu::NativeContextMenuSlot,
    ) -> Self {
        self.native_context_menu = native_context_menu;
        self
    }

    pub(crate) fn with_routing(mut self, routing: Arc<PopupAndNavRoutingState>) -> Self {
        self.routing = routing;
        self
    }

    pub(crate) fn set_viewport(&self, viewport: Viewport) -> Result<(), FrameError> {
        let old = self.viewport.get();
        if old == viewport {
            return Ok(());
        }
        let (width, height) = pixel_extent(viewport.width, viewport.height, viewport.scale)?;
        let wake = self.store.configure_view_with_scale(
            SurfaceBounds {
                x: 0,
                y: 0,
                width: viewport.width,
                height: viewport.height,
            },
            width,
            height,
            viewport.scale,
        )?;
        self.viewport.set(viewport);
        wake_frames(&self.store, &self.ui, wake);
        // Popup dimensions are independent DIP geometry; a DPI change must not
        // keep accepting its previous pixel layout under a fresh VIEW target.
        if old.scale != viewport.scale {
            // The mailbox atomically revoked both generations/old POPUP when
            // publishing the exact scale above. Only its DIP-to-pixel layout
            // needs adjusting here; there is no metadata/invalidation gap.
            let popup = self.store.snapshot().popup;
            if popup.bounds.width > 0 && popup.bounds.height > 0 {
                self.set_popup_bounds(popup.bounds)?;
            }
        }
        let view = self.store.snapshot().view;
        self.recovery.target(
            view.generation,
            viewport.width,
            viewport.height,
            viewport.scale,
            view.visible,
            std::time::Instant::now(),
        );
        if let Some(registry) = self.registry.upgrade() {
            registry.schedule_resize(self.browser, 0);
        }
        Ok(())
    }

    pub(in crate::client) fn set_popup_bounds(
        &self,
        bounds: SurfaceBounds,
    ) -> Result<(), FrameError> {
        let scale = self.viewport.get().scale;
        let (width, height) = pixel_extent(bounds.width, bounds.height, scale)?;
        let wake = self.store.configure_popup(bounds, width, height)?;
        wake_frames(&self.store, &self.ui, wake);
        Ok(())
    }

    pub(crate) fn set_visible(&self, visible: bool) -> Result<(), FrameError> {
        let wake = self.store.set_visible(visible)?;
        wake_frames(&self.store, &self.ui, wake);
        if visible {
            let viewport = self.viewport.get();
            let view = self.store.snapshot().view;
            self.recovery.target(
                view.generation,
                viewport.width,
                viewport.height,
                viewport.scale,
                true,
                std::time::Instant::now(),
            );
            if let Some(registry) = self.registry.upgrade() {
                registry.schedule_resize(self.browser, 0);
            }
        } else {
            self.recovery.cancel(false);
        }
        Ok(())
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn frame_probe_control(
        &self,
        control: crate::test_support::FrameProbeControl,
    ) -> bool {
        use crate::test_support::FrameProbeControl;
        let mut state = self
            .frame_probe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match control {
            FrameProbeControl::DropView(drop) => {
                state.drop_view = drop;
                state.clear_incomplete();
            }
            FrameProbeControl::RejectIncompleteAndHold {
                generation,
                width,
                height,
            } => {
                let view = self.store.snapshot().view;
                if !view.visible
                    || !view
                        .frame
                        .is_some_and(|f| f.info.surface_generation == view.generation)
                    || !state.arm_incomplete(view.generation, (generation, width, height))
                {
                    return false;
                }
            }
            FrameProbeControl::RejectIncompleteUntilReleased => {
                let view = self.store.snapshot().view;
                if !view.visible || !state.arm_reject_until_released() {
                    return false;
                }
            }
            FrameProbeControl::ReleaseIncompleteRefusals => {
                if !state.release_refusals() {
                    return false;
                }
            }
            FrameProbeControl::RejectIncompleteFor { frames } => {
                let view = self.store.snapshot().view;
                if !view.visible || !state.arm_reject_for(frames) {
                    return false;
                }
            }
            FrameProbeControl::RejectNextIncomplete => {
                // Identity-free and non-terminal: the refused frame is dropped,
                // but drop_view stays false so later frames can publish.
                let view = self.store.snapshot().view;
                if !view.visible || !state.arm_reject_next_once() {
                    return false;
                }
            }
            FrameProbeControl::CaptureFaultAndInvalidate => {
                if state.capture_fault.is_some()
                    || state.capture_fault_armed
                    || state.drop_view
                    || state.incomplete_pending
                {
                    return false;
                }
                state.capture_fault_armed = true;
            }
            FrameProbeControl::ResumeCaptureAndInvalidate => {
                if state.capture_fault.is_none() || !state.drop_view {
                    return false;
                }
                state.drop_view = false;
            }
            FrameProbeControl::InvalidateView => {}
        }
        state.applied += 1;
        true
    }

    #[cfg(feature = "test-support")]
    pub(in crate::client) fn capture_fault_probe(
        &self,
        surface: SurfaceKind,
        backend: &'static str,
        capture: impl FnOnce(
            bool,
        )
            -> Result<cef_rs_core::ports::OwnedFrame, cef_rs_core::ports::EngineError>,
    ) -> Result<cef_rs_core::ports::OwnedFrame, cef_rs_core::ports::EngineError> {
        use cef_rs_core::ports::{CaptureFailureKind, EngineError};
        let inject = if surface == SurfaceKind::View {
            let mut state = self
                .frame_probe
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let armed = std::mem::take(&mut state.capture_fault_armed);
            if armed {
                state.drop_view = true;
            }
            armed
        } else {
            false
        };
        if !inject {
            return capture(false);
        }
        let before = self.store.snapshot().view.frame;
        let budget = self.store.budget();
        let usage = budget.stats().used;
        let native_before = self.capture.diagnostics();
        let result = capture(true);
        let snapshot = self.store.snapshot();
        let native_after = self.capture.diagnostics();
        let io = |d: &crate::capture::CaptureDiagnostics| (d.opens, d.copies, d.maps, d.unmaps);
        let kind = if backend == "D3d11" {
            CaptureFailureKind::IncompleteFrame
        } else {
            CaptureFailureKind::InvalidDimensions
        };
        let witness = crate::test_support::CallbackCaptureFault {
            browser: (self.browser.runtime().value(), self.browser.local()),
            thread: crate::executor::current_thread_id(),
            backend,
            expected_error_returned: result.as_ref().err()
                == Some(&EngineError::Capture { kind, code: None }),
            same_frame: before
                .as_ref()
                .zip(snapshot.view.frame.as_ref())
                .is_some_and(|(old, after)| Arc::ptr_eq(old, after)),
            good_frame: before
                .as_ref()
                .map(|f| (f.info.surface_generation, f.info.sequence)),
            generation_after: snapshot.view.generation,
            budget_used: (usage, budget.stats().used),
            native_io_before: io(&native_before),
            native_io_after: io(&native_after),
            live_imports_after: native_after.live_imports,
        };
        self.frame_probe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .capture_fault = Some(witness);
        result
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn frame_probe_state(&self) -> crate::test_support::FrameProbeState {
        self.frame_probe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
    #[cfg(feature = "test-support")]
    pub(in crate::client) fn frame_probe_gate(
        &self,
        generation: u64,
        width: u32,
        height: u32,
    ) -> bool {
        use crate::test_support::FrameProbeViewGate;
        let outcome = self
            .frame_probe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .gate_view((generation, width, height));
        match outcome {
            FrameProbeViewGate::Pass => return true,
            FrameProbeViewGate::Dropped => self.recovery.note_probe_drop(),
            FrameProbeViewGate::RejectedIncomplete => self.recovery.note_incomplete(),
        }
        false
    }

    pub(crate) fn deny(&self, action: PolicyAction) {
        self.policy.deny(Some(self.browser), action);
    }

    /// Test-only hook: the real handler body still runs, but without CEF's UI
    /// sequence assertion, which no unit test can satisfy.
    #[cfg(test)]
    pub(crate) fn prepare_ime_adapter_test(&self) {
        self.ime_adapter_test.store(true, Ordering::Release);
    }

    pub(crate) fn audit_native(&self) {
        if let Some(registry) = self.registry.upgrade() {
            registry.audit_native_entry();
        }
    }

    pub(crate) fn approve_host_navigation(&self, url: &str) {
        self.approved_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .approve_host(&self.policy.rules, url);
    }

    pub(in crate::client) fn clear_data_approvals(&self) {
        self.approved_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    pub(crate) fn wants_extended_event(&self, bit: u32) -> bool {
        self.options.enable_extended_events || (self.routing.extended_event_mask() & bit) != 0
    }

    pub(crate) fn effective_host_capabilities(&self) -> HostCapabilities {
        match self.routing.browser_host_capabilities() {
            Some(custom) => custom.merge_fallback(&self.policy.host_capabilities()),
            None => self.policy.host_capabilities(),
        }
    }

    pub(crate) fn effective_resource_interceptor(&self) -> Option<Arc<dyn ResourceInterceptor>> {
        self.routing
            .browser_resource_interceptor()
            .or_else(|| self.policy.interceptor())
    }

    pub(crate) fn allows_navigation_for_script(&self, url: &str, main: bool) -> bool {
        self.allows_navigation(url, main)
    }

    pub(crate) fn deny_disallowed_url(&self, url: &str) {
        let external = url::Url::parse(url).is_ok_and(|parsed| {
            !matches!(
                parsed.scheme(),
                "http" | "https" | "data" | "about" | "file" | "javascript" | "blob"
            ) && !self.policy.rules.is_custom_scheme(parsed.scheme())
        });
        self.deny(if external {
            PolicyAction::ExternalProtocol
        } else {
            PolicyAction::Navigation
        });
    }

    pub(crate) fn resolve_popup_decision(&self, request: PopupRequest) -> (PopupDecision, bool) {
        if let Some(svc) = self.effective_host_capabilities().popup {
            let registry = self.registry.upgrade();
            let _guard = registry.as_ref().map(|r| r.host_requests.enter_callback());
            let decision = svc.decide_popup(request);
            return (decision, false);
        }
        if let Some(filter) = self.routing.popup_filter() {
            return (filter(&request), false);
        }
        if self.routing.is_popup_ui_listener_active() {
            self.navigation_event(BrowserEvent::PopupRequested(request));
            let _ = self.ui.wake();
            return (PopupDecision::Cancel, false);
        }
        match self.routing.effective_popup_policy() {
            PopupPolicy::Auto | PopupPolicy::Deny => (PopupDecision::Cancel, true),
            PopupPolicy::AllowNativePopup => (
                PopupDecision::AllowNativePopup {
                    no_javascript_access: false,
                },
                false,
            ),
            PopupPolicy::NavigateCurrentTab => (PopupDecision::NavigateCurrentTab, false),
        }
    }

    pub(in crate::client) fn allows_navigation(&self, url: &str, main: bool) -> bool {
        if !self.active.load(Ordering::Acquire) {
            return false;
        }
        if self.policy.rules.allows_page_navigation(url)
            || self.policy.allows_chrome_internal_url(url)
            || self.policy.rules.allows_open_web_blob(url)
            || self.policy.rules.allows_open_web_data(url)
            || self.policy.rules.allows_open_web_blank(url, !main, false)
        {
            return true;
        }
        main && self
            .approved_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(url)
    }

    pub(in crate::client) fn allows_popup_target(&self, url: &str) -> bool {
        self.allows_navigation(url, true)
            || (self.active.load(Ordering::Acquire)
                && self.policy.rules.allows_open_web_blank(url, false, true))
    }

    pub(crate) fn allows_resource(&self, url: &str, main_navigation: bool) -> bool {
        self.active.load(Ordering::Acquire)
            && (self.policy.rules.allows_network(url)
                || self.policy.allows_chrome_internal_url(url)
                || self.policy.rules.allows_open_web_blob(url)
                || self.policy.rules.allows_open_web_data(url)
                || self
                    .policy
                    .rules
                    .allows_open_web_blank(url, !main_navigation, false)
                || (main_navigation
                    && self
                        .approved_data
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .contains(url)))
    }

    pub(crate) fn navigation_event(&self, event: BrowserEvent) {
        if let Some(registry) = self.registry.upgrade() {
            registry.navigation_event(self.browser, event);
        }
    }

    pub(in crate::client) fn navigation_observation(
        &self,
        event: BrowserEvent,
        source_url: Option<String>,
    ) {
        if let Some(registry) = self.registry.upgrade() {
            registry.navigation_observation(self.browser, event, source_url);
        }
    }
}
