use super::*;

impl Runtime {
    pub fn frame_recovery_diagnostics(
        &self,
        browser: BrowserId,
    ) -> Result<FrameRecoveryDiagnostics, EngineError> {
        self.registry.recovery_diagnostics(browser)
    }
    #[cfg(feature = "test-support")]
    pub fn probe_frame_control(
        &self,
        browser: BrowserId,
        control: crate::test_support::FrameProbeControl,
    ) -> Result<(), EngineError> {
        if self.finished || !self.registry.snapshot(browser).is_ready() {
            return Err(EngineError::Closed);
        }
        self.executor
            .post(TaskPayload::ProbeFrameControl { browser, control })
            .map(|_| ())
    }
    #[cfg(feature = "test-support")]
    pub fn probe_frame_state(
        &self,
        browser: BrowserId,
    ) -> Option<crate::test_support::FrameProbeState> {
        self.registry.frame_probe_state(browser)
    }

    #[cfg(feature = "test-support")]
    pub(in crate::runtime) fn probe_renderer_action(
        &self,
        browser: BrowserId,
        action: crate::renderer_probe::RendererProbeAction,
    ) -> Result<(), EngineError> {
        if self.finished || !self.registry.snapshot(browser).is_ready() {
            return Err(EngineError::Closed);
        }
        self.executor
            .post(TaskPayload::ProbeRendererControl { browser, action })
            .map(|_| ())
    }
    /// Owned capture diagnostics remain queryable after this Browser closes.
    /// Requested backend/device creation alone never records an observed frame.
    pub fn frame_capture_diagnostics(
        &self,
        browser: BrowserId,
    ) -> Result<CaptureDiagnostics, EngineError> {
        self.registry.capture_diagnostics(browser)
    }

    /// Test-only fixed-capacity sampling of one live Browser's real VIEW input copies.
    #[cfg(feature = "test-support")]
    pub fn probe_arm_view_copy_timing(&self, browser: BrowserId) -> Result<(), EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry.probe_arm_view_copy_timing(browser)
    }

    /// Owned diagnostic copy, also available after retirement. No native call.
    #[cfg(feature = "test-support")]
    pub fn probe_view_copy_samples(
        &self,
        browser: BrowserId,
    ) -> Option<Vec<crate::test_support::ViewCopySample>> {
        self.registry.probe_view_copy_samples(browser)
    }

    /// Test-only preflight; successful post is not a successful method reply.
    #[cfg(feature = "test-support")]
    pub fn probe_renderer_enable(&self, browser: BrowserId) -> Result<(), EngineError> {
        self.probe_renderer_action(browser, crate::renderer_probe::RendererProbeAction::Enable)
    }
    #[cfg(feature = "test-support")]
    pub fn probe_renderer_enabled(&self, browser: BrowserId) -> Option<bool> {
        self.registry.probe_renderer_enabled(browser)
    }
    /// Test-only fixed Page.crash; actual termination callback is mandatory proof.
    #[cfg(feature = "test-support")]
    pub fn probe_renderer_crash(&self, browser: BrowserId) -> Result<(), EngineError> {
        self.probe_renderer_action(browser, crate::renderer_probe::RendererProbeAction::Crash)
    }
    #[cfg(feature = "test-support")]
    pub fn probe_renderer_crash_submitted(&self, browser: BrowserId) -> bool {
        self.registry.probe_renderer_crash_submitted(browser)
    }
    #[cfg(feature = "test-support")]
    pub fn probe_renderer_references(&self) -> usize {
        self.registry.probe_renderer_references()
    }

    /// Test-only raw native navigation WITHOUT granting host data approval.
    /// Exercises the real CEF callback, not renderer navigation restrictions.
    /// This is not a stable component command or a user input/activation API.
    #[cfg(feature = "test-support")]
    pub fn probe_unapproved_data_navigation(
        &self,
        browser: BrowserId,
        target: String,
    ) -> Result<(), EngineError> {
        if self.finished || !self.registry.snapshot(browser).is_ready() {
            return Err(EngineError::Closed);
        }
        if !target.starts_with("data:") || target.len() > 16384 {
            return Err(EngineError::InvalidRequest);
        }
        self.executor
            .post(TaskPayload::ProbeDataNavigation { browser, target })
            .map(|_| ())
    }
    /// Explicit windowless callback fixture only: synthetic CEF right mouse,
    /// not Win32/host UI input and never a request to activate an OS window.
    #[cfg(feature = "test-support")]
    pub fn probe_menu_spelling_open(
        &self,
        browser: BrowserId,
        dictionary: bool,
    ) -> Result<(), EngineError> {
        self.executor
            .post(TaskPayload::ProbeMenuSpellingOpen {
                browser,
                dictionary,
            })
            .map(|_| ())
    }
    #[cfg(feature = "test-support")]
    pub fn probe_menu_find_open(&self, browser: BrowserId) -> Result<(), EngineError> {
        self.executor
            .post(TaskPayload::ProbeMenuFindOpen { browser })
            .map(|_| ())
    }
    #[cfg(feature = "test-support")]
    pub fn probe_menu_source_open(&self, browser: BrowserId) -> Result<(), EngineError> {
        self.executor
            .post(TaskPayload::ProbeMenuSourceOpen { browser })?;
        Ok(())
    }
    #[cfg(feature = "test-support")]
    pub fn probe_menu_bridge_open(
        &self,
        browser: BrowserId,
        print: bool,
    ) -> Result<(), EngineError> {
        self.executor
            .post(TaskPayload::ProbeMenuBridgeOpen { browser, print })?;
        Ok(())
    }
    /// Native OSR fixture: prepare and drop the original menu's Context/client
    /// without issuing a DevTools operation. Normal policy stays disabled.
    #[cfg(feature = "test-support")]
    pub fn probe_prepare_menu_auxiliary(
        &self,
        request: cef_rs_core::menu::ContextMenuRequestId,
        binding: cef_rs_core::ports::WindowBinding,
        revision: u64,
    ) -> Result<crate::test_support::AuxiliaryPreparationTicket, EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry
            .post_auxiliary_preparation_probe(request, binding, revision)
    }

    #[cfg(feature = "test-support")]
    pub fn probe_menu_open(&self, browser: BrowserId) -> Result<(), EngineError> {
        if self.finished || !self.registry.snapshot(browser).is_ready() {
            return Err(EngineError::Closed);
        }
        self.executor
            .post(TaskPayload::ProbeMenuOpen { browser })
            .map(|_| ())
    }
    /// Advance only the fixed pressure fixture's title. This accepts no script
    /// body and is not a production execution or event injection API.
    #[cfg(feature = "test-support")]
    pub fn probe_pressure_title(&self, browser: BrowserId, step: u16) -> Result<(), EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        if step == 0 || usize::from(step) > crate::test_support::PRESSURE_EVENT_CAPACITY + 1 {
            return Err(EngineError::InvalidRequest);
        }
        self.executor
            .post(TaskPayload::ProbePressureTitle { browser, step })
            .map(|_| ())
    }

    /// Windowless test-only exercise of close admission beside a full normal lane.
    #[cfg(feature = "test-support")]
    pub fn probe_command_pressure_close(&self, browser: BrowserId) -> Result<(), EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry.post_command_pressure_close(
            browser,
            &self.executor,
            crate::test_support::PressureExpectation::ProbeMenu(None),
        )
    }
    /// Test only: qualify the original cookie completion at Close admission
    /// while the ordinary command and native menu lanes are still full/pending.
    #[cfg(feature = "test-support")]
    pub fn probe_command_pressure_close_with_flush(
        &self,
        browser: BrowserId,
        profile: ProfileHandle,
        sequence: u64,
    ) -> Result<(), EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry.post_command_pressure_close(
            browser,
            &self.executor,
            crate::test_support::PressureExpectation::ProbeMenu(Some((profile, sequence))),
        )
    }
    /// Test only: submit and close a Browser under command pressure without a menu.
    #[cfg(feature = "test-support")]
    pub fn probe_command_pressure_close_without_menu(
        &self,
        browser: BrowserId,
    ) -> Result<(), EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry.post_command_pressure_close(
            browser,
            &self.executor,
            crate::test_support::PressureExpectation::NoMenu,
        )
    }

    /// Test only: fill the ordinary lane beside one original managed window menu.
    #[cfg(feature = "test-support")]
    pub fn probe_command_pressure_close_with_window_menu(
        &self,
        request: cef_rs_core::menu::ContextMenuRequestId,
        host_window: u64,
        peer_flush: Option<crate::test_support::WindowPeerFlush>,
        source: Option<cef_rs_core::source_view::SourceOperationId>,
        find: Option<cef_rs_core::find::FindOperationId>,
        prints: Option<crate::test_support::WindowPrintCut>,
    ) -> Result<(), EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        if host_window == 0
            || request.sequence == 0
            || find.is_some_and(|id| {
                source.is_none() || peer_flush.is_none_or(|f| f.browser != id.browser)
            })
            || prints.is_some_and(|p| {
                p.ids[0].browser != request.browser
                    || p.windows[0] != host_window
                    || p.windows[1] == 0
                    || p.windows[0] == p.windows[1]
                    || p.ids[0].browser == p.ids[1].browser
                    || peer_flush.is_none_or(|f| f.browser != p.ids[1].browser)
            })
        {
            return Err(EngineError::InvalidRequest);
        }
        self.registry.post_command_pressure_close(
            request.browser,
            &self.executor,
            crate::test_support::PressureExpectation::WindowMenu(
                request,
                host_window,
                peer_flush,
                source,
                find,
                prints,
            ),
        )
    }

    /// Test only: exact original managed menu, Source, Find and flush at the pressured close.
    #[cfg(feature = "test-support")]
    pub fn probe_command_pressure_close_with_operations(
        &self,
        cut: crate::test_support::ManagedPressureCut,
    ) -> Result<(), EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry.post_command_pressure_close(
            cut.menu.browser,
            &self.executor,
            crate::test_support::PressureExpectation::ManagedMenu(cut),
        )
    }
    #[cfg(feature = "test-support")]
    pub fn probe_command_pressure_status(
        &self,
        browser: BrowserId,
    ) -> Option<crate::test_support::CommandPressure> {
        self.registry.command_pressure_status(browser)
    }
    #[cfg(feature = "test-support")]
    pub fn probe_menu_deferred_enable(
        &self,
        browser: BrowserId,
        lease: cef_rs_core::menu_lease::MenuLease,
    ) -> Result<(), EngineError> {
        self.registry.probe_menu_deferred_enable(browser, lease)
    }
    #[cfg(feature = "test-support")]
    pub fn probe_menu_cancel(&self, browser: BrowserId) -> Result<(), EngineError> {
        self.registry.probe_menu_cancel(browser)
    }
    #[cfg(feature = "test-support")]
    pub fn probe_menu_status(
        &self,
        browser: BrowserId,
    ) -> Option<crate::test_support::MenuProbeSnapshot> {
        self.registry.probe_menu_status(browser)
    }
    /// Test-host bridge: forwards only the visible fixture's already observed
    /// Win32 mouse input. Public component input is implemented separately in 11.
    #[cfg(feature = "test-support")]
    pub fn forward_probe_mouse(
        &self,
        browser: BrowserId,
        x: i32,
        y: i32,
        up: bool,
    ) -> Result<(), EngineError> {
        if self.finished || !self.registry.snapshot(browser).is_ready() {
            return Err(EngineError::Closed);
        }
        self.executor
            .post(TaskPayload::ProbeMouse { browser, x, y, up })
            .map(|_| ())
    }

    /// Narrow native reset driver for the fixture only. No generic protocol or
    /// remote-debugging endpoint is exposed by the default Runtime API.
    #[cfg(feature = "test-support")]
    pub fn probe_dialog_control(
        &self,
        browser: BrowserId,
        action: crate::dialog_probe::DialogProbeAction,
    ) -> Result<(), EngineError> {
        if self.finished || !self.registry.snapshot(browser).is_ready() {
            return Err(EngineError::Closed);
        }
        self.executor
            .post(TaskPayload::ProbeDialogControl { browser, action })
            .map(|_| ())
    }
    #[cfg(feature = "test-support")]
    pub fn probe_dialog_status(
        &self,
        browser: BrowserId,
        action: crate::dialog_probe::DialogProbeAction,
    ) -> Option<bool> {
        self.registry.probe_dialog_status(browser, action)
    }
    #[cfg(feature = "test-support")]
    pub fn probe_dialog_references(&self) -> usize {
        self.registry.probe_dialog_references()
    }
    #[cfg(feature = "test-support")]
    pub fn probe_dialog_reset_count(&self, browser: BrowserId) -> u64 {
        self.registry.probe_dialog_reset_count(browser)
    }

    /// Metadata-only print confirmations for the real shutdown barrier probe.
    /// Does not register a menu command, native printer, or confirmation UI.
    #[cfg(feature = "test-support")]
    pub fn probe_arm_prints(
        &self,
        owners: [BrowserId; 2],
    ) -> Result<[cef_rs_core::print::PrintId; 2], EngineError> {
        self.registry
            .probe_arm_prints(owners.map(|browser| cef_rs_core::ports::WindowBinding {
                browser,
                window: browser.local(),
            }))
    }

    /// Metadata confirmation rows for the two originally owned timing windows.
    #[cfg(feature = "test-support")]
    pub fn probe_arm_window_print_pair(
        &self,
        owners: [cef_rs_core::ports::WindowBinding; 2],
    ) -> Result<crate::test_support::WindowPrintCut, EngineError> {
        let ids = self.registry.probe_arm_prints(owners)?;
        Ok(crate::test_support::WindowPrintCut {
            ids,
            windows: owners.map(|p| p.window),
        })
    }

    /// One metadata-only confirmation presented by the validation host in its
    /// original host UI window. The binding is not a managed provider registration.
    #[cfg(feature = "test-support")]
    pub fn probe_arm_print_panel(
        &self,
        binding: cef_rs_core::ports::WindowBinding,
    ) -> Result<cef_rs_core::print::PrintId, EngineError> {
        self.registry.probe_arm_prints([binding]).map(|[id]| id)
    }

    #[cfg(feature = "test-support")]
    pub fn probe_print_status(
        &self,
        id: cef_rs_core::print::PrintId,
    ) -> Option<cef_rs_core::print::PrintStatus> {
        self.registry.prints.probe_status(id)
    }

    #[cfg(feature = "test-support")]
    pub fn probe_print_cancelled(
        &self,
        id: cef_rs_core::print::PrintId,
    ) -> Result<(), EngineError> {
        self.registry.prints.probe_cancelled(id)
    }

    #[cfg(feature = "test-support")]
    pub fn probe_print_retired(
        &self,
        id: cef_rs_core::print::PrintId,
    ) -> Result<cef_rs_core::print::PrintStatus, EngineError> {
        self.registry.prints.probe_retired(id)
    }

    /// Test-support seam for 5.3: register a real pending native continuation.
    /// Rejected once drainage begins; it is never reported as cancelled.
    #[cfg(feature = "test-support")]
    pub fn inject_pending_request<F>(
        &self,
        browser: BrowserId,
        cancel: F,
    ) -> Result<RequestId, EngineError>
    where
        F: FnOnce() + Send + 'static,
    {
        self.registry.inject_request(browser, cancel)
    }

    /// Test-support fault gate: keep the close intent/tombstone without issuing
    /// the native close, for a reproducible timeout scenario. Clearing it posts
    /// a UI close task; it never calls CEF from the caller thread.
    #[cfg(feature = "test-support")]
    pub fn set_close_deferred(
        &self,
        browser: BrowserId,
        deferred: bool,
    ) -> Result<(), EngineError> {
        self.registry.set_close_deferred(browser, deferred)
    }
}
