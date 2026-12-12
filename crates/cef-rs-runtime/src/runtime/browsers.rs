use super::*;

impl Runtime {
    pub fn get_navigation_entries(
        &self,
        browser: BrowserId,
        current_only: bool,
    ) -> Result<crate::NavigationHistoryTicket, cef_rs_core::host_capabilities::HostCapabilityError>
    {
        use cef_rs_core::host_capabilities::HostCapabilityError;
        self.ensure_capability_active(browser)?;
        if !self.registry.snapshot(browser).is_ready() {
            return Err(HostCapabilityError::NotReady);
        }
        let ticket = self.registry.nav_history.reserve()?;
        let request_id = ticket.request_id();
        if self
            .executor
            .post(TaskPayload::GetNavigationEntries {
                request_id,
                browser,
                current_only,
            })
            .is_err()
        {
            self.registry
                .nav_history
                .rollback(request_id, HostCapabilityError::PostFailed);
            return Err(HostCapabilityError::PostFailed);
        }
        Ok(ticket)
    }

    pub fn print_to_pdf(
        &self,
        browser: BrowserId,
        destination: PathBuf,
        options: cef_rs_core::host_capabilities::PdfExportOptions,
    ) -> Result<crate::PdfExportTicket, cef_rs_core::host_capabilities::HostCapabilityError> {
        use cef_rs_core::host_capabilities::HostCapabilityError;
        self.ensure_capability_active(browser)?;
        if !self.registry.snapshot(browser).is_ready() {
            return Err(HostCapabilityError::NotReady);
        }
        let roots = self.policy.forbidden_roots();
        let (clean, ticket) =
            self.registry
                .pdf_exports
                .reserve(browser, &destination, &options, &roots)?;
        let id = ticket.id();
        if self
            .executor
            .post(TaskPayload::PrintToPdf {
                id,
                destination: clean,
                options,
            })
            .is_err()
        {
            self.registry
                .pdf_exports
                .rollback_reserve(id, HostCapabilityError::PostFailed);
            return Err(HostCapabilityError::PostFailed);
        }
        Ok(ticket)
    }

    pub fn attach_cdp_observer(
        &self,
        browser: BrowserId,
        observer: Arc<dyn cef_rs_core::host_capabilities::CdpObserver>,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        use cef_rs_core::host_capabilities::HostCapabilityError;
        self.ensure_capability_active(browser)?;
        if !self.registry.is_headless_cdp_enabled(browser)? {
            return Err(HostCapabilityError::CapabilityDisabled);
        }
        self.registry
            .headless_cdp
            .set_pending_observer(browser, observer);
        if self
            .executor
            .post(TaskPayload::AttachCdpObserver { browser })
            .is_err()
        {
            let _ = self.registry.headless_cdp.take_pending_observer(browser);
            return Err(HostCapabilityError::PostFailed);
        }
        Ok(())
    }

    pub fn detach_cdp_observer(
        &self,
        browser: BrowserId,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        self.ensure_capability_active(browser)?;
        if !self.registry.is_headless_cdp_enabled(browser)? {
            return Err(cef_rs_core::host_capabilities::HostCapabilityError::CapabilityDisabled);
        }
        self.executor
            .post(TaskPayload::DetachCdpObserver { browser })
            .map(|_| ())
            .map_err(|_| cef_rs_core::host_capabilities::HostCapabilityError::PostFailed)
    }

    pub fn send_cdp_message(
        &self,
        browser: BrowserId,
        json_message: impl Into<String>,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        use cef_rs_core::host_capabilities::HostCapabilityError;
        self.ensure_capability_active(browser)?;
        if !self.registry.is_headless_cdp_enabled(browser)? {
            return Err(HostCapabilityError::CapabilityDisabled);
        }
        let json_message = json_message.into();
        cef_rs_core::host_capabilities::validate_cdp_json(&json_message)?;
        self.executor
            .post(TaskPayload::SendCdpMessage {
                browser,
                json_message,
            })
            .map(|_| ())
            .map_err(|_| HostCapabilityError::PostFailed)
    }

    pub fn execute_cdp_method(
        &self,
        browser: BrowserId,
        method: impl Into<String>,
        params_json: Option<String>,
    ) -> Result<
        cef_rs_core::host_capabilities::CdpMethodId,
        cef_rs_core::host_capabilities::HostCapabilityError,
    > {
        use cef_rs_core::host_capabilities::HostCapabilityError;
        self.ensure_capability_active(browser)?;
        if !self.registry.is_headless_cdp_enabled(browser)? {
            return Err(HostCapabilityError::CapabilityDisabled);
        }
        let method = method.into();
        cef_rs_core::host_capabilities::validate_cdp_method_name(&method)?;
        if let Some(raw) = params_json.as_deref() {
            cef_rs_core::host_capabilities::validate_cdp_json(raw)?;
            if !raw.trim().starts_with('{') {
                return Err(HostCapabilityError::InvalidCdpPayload);
            }
        }
        let id = self.registry.headless_cdp.alloc_message_id(browser)?;
        self.executor
            .post(TaskPayload::ExecuteCdpMethod {
                id,
                method,
                params_json,
            })
            .map(|_| id)
            .map_err(|_| HostCapabilityError::PostFailed)
    }

    pub fn cdp_diagnostics(&self) -> crate::CdpDiagnostics {
        self.registry.headless_cdp.diagnostics()
    }

    pub fn configure_source_views(
        &self,
        limits: cef_rs_core::source_view::SourceViewLimits,
    ) -> Result<(), EngineError> {
        self.registry.configure_source_views(limits)
    }
    pub fn source_view_diagnostics(&self) -> crate::SourceViewDiagnostics {
        self.registry.sources.snapshot()
    }
    pub fn set_source_viewer(
        &self,
        browser: BrowserId,
        viewer: Option<Arc<dyn cef_rs_core::source_view::SourceViewSink>>,
    ) -> Result<(), EngineError> {
        if browser.runtime() != self.generation() {
            return Err(EngineError::WrongRuntime);
        }
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry.set_host_source_viewer(browser, viewer)
    }
    pub fn view_source(
        &self,
        browser: BrowserId,
    ) -> Result<cef_rs_core::source_view::SourceOperationId, EngineError> {
        if browser.runtime() != self.generation() {
            return Err(EngineError::WrongRuntime);
        }
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry.host_view_source(browser)
    }

    #[cfg(feature = "test-support")]
    pub fn probe_hold_source_visitor(&self, browser: BrowserId) -> Result<(), EngineError> {
        if browser.runtime() != self.generation() {
            return Err(EngineError::WrongRuntime);
        }
        if self.finished
            || !self.registry.snapshot(browser).is_ready()
            || self.registry.is_draining()
        {
            return Err(EngineError::Closed);
        }
        self.registry.sources.arm_visitor_probe(browser)
    }

    #[cfg(feature = "test-support")]
    pub fn probe_held_source_visitor(&self) -> Option<cef_rs_core::source_view::SourceOperationId> {
        self.registry.sources.held_visitor_probe()
    }

    #[cfg(feature = "test-support")]
    pub fn probe_release_source_visitor(
        &self,
        id: cef_rs_core::source_view::SourceOperationId,
    ) -> Result<(), EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry.sources.reserve_visitor_release_probe(id)?;
        if let Err(error) = self
            .executor
            .post_close(TaskPayload::ProbeReleaseSourceVisitor(id))
        {
            self.registry.sources.rollback_visitor_release_probe(id);
            return Err(error);
        }
        Ok(())
    }

    pub fn configure_context_menus(
        &self,
        config: crate::ContextMenuConfig,
    ) -> Result<(), EngineError> {
        self.registry.configure_context_menus(config)
    }
    pub fn bind_context_menu(
        &self,
        target: cef_rs_core::ports::ContextMenuTarget,
    ) -> Result<crate::ContextMenuRegistration, EngineError> {
        self.registry.bind_context_menu(target)
    }

    pub fn create_browser(
        &mut self,
        config: BrowserConfig,
    ) -> Result<BrowserHandle, BrowserCreateError> {
        self.create_browser_with_post(config, |executor, browser, config| {
            executor.post(TaskPayload::Create { browser, config })
        })
    }

    /// Test-only fixed transparent windowless background. All original create,
    /// policy/profile/admission and closing paths remain shared.
    #[cfg(feature = "test-support")]
    pub fn probe_create_capture_browser(
        &mut self,
        config: BrowserConfig,
    ) -> Result<BrowserHandle, BrowserCreateError> {
        self.create_browser_with_post(config, |executor, browser, config| {
            executor.post(TaskPayload::CreateCaptureProbe { browser, config })
        })
    }

    /// Inject device creation failure for one accepted D3d11Required create
    /// task. Uses the real capture preparation and creation rejection paths.
    #[cfg(feature = "test-support")]
    pub fn probe_create_with_device_failure(
        &mut self,
        config: BrowserConfig,
    ) -> Result<BrowserHandle, BrowserCreateError> {
        if config.render_preference != RenderPreference::D3d11Required {
            return Err(BrowserCreateError::InvalidConfig(
                "device failure requires D3d11Required",
            ));
        }
        self.create_browser_with_post(config, |executor, browser, config| {
            executor.post(TaskPayload::CreateDeviceFailureProbe { browser, config })
        })
    }

    /// Refuse the executor post for this creation only. No native create is issued.
    #[cfg(feature = "test-support")]
    pub fn probe_create_with_refused_post(
        &mut self,
        config: BrowserConfig,
    ) -> Result<BrowserHandle, BrowserCreateError> {
        self.create_browser_with_post(config, Executor::probe_reject_create_post)
    }

    /// On CEF UI, register close intent immediately after a genuine accepted
    /// create request and let the real OnAfterCreated/OnBeforeClose run.
    #[cfg(feature = "test-support")]
    pub fn probe_create_then_close(
        &mut self,
        config: BrowserConfig,
    ) -> Result<BrowserHandle, BrowserCreateError> {
        self.create_browser_with_post(config, |executor, browser, config| {
            executor.post(TaskPayload::CreateThenCloseProbe { browser, config })
        })
    }

    #[cfg(feature = "test-support")]
    pub fn probe_late_create_observed(&self, browser: BrowserId) -> bool {
        self.registry.probe_late_create_observed(browser) == Some(true)
    }

    pub(in crate::runtime) fn create_browser_with_post(
        &mut self,
        config: BrowserConfig,
        post: impl FnOnce(&Executor, BrowserId, BrowserConfig) -> Result<TaskId, EngineError>,
    ) -> Result<BrowserHandle, BrowserCreateError> {
        if config.initial_url.trim().is_empty() {
            return Err(BrowserCreateError::InvalidConfig("initial_url is empty"));
        }
        config
            .options
            .surface_mode
            .validate_for_runtime(self.config.settings.windowless_rendering_enabled)
            .map_err(BrowserCreateError::Core)?;
        match config.options.surface_mode {
            BrowserSurfaceMode::Offscreen => {
                if let Some(parent_hwnd) = config.options.parent_hwnd
                    && !crate::native_hwnd::is_valid_window(parent_hwnd)
                {
                    return Err(BrowserCreateError::Core(CreateError::InvalidOptions));
                }
                if config.viewport.width <= 0 || config.viewport.height <= 0 {
                    return Err(BrowserCreateError::InvalidConfig(
                        "viewport must have positive dimensions",
                    ));
                }
                if crate::client::pixel_extent(
                    config.viewport.width,
                    config.viewport.height,
                    config.viewport.scale,
                )
                .is_err()
                {
                    return Err(BrowserCreateError::InvalidConfig(
                        "invalid or oversized pixel viewport",
                    ));
                }
                match config.render_preference {
                    RenderPreference::SoftwareRequired
                    | RenderPreference::D3d11Required
                    | RenderPreference::Auto => {}
                }
            }
            BrowserSurfaceMode::NativeChildHwnd(native_cfg) => {
                if !crate::native_hwnd::is_valid_window(native_cfg.parent_hwnd) {
                    return Err(BrowserCreateError::Core(CreateError::InvalidOptions));
                }
            }
        }
        if self.state() != RuntimeState::Ready || self.registry.is_draining() {
            return Err(BrowserCreateError::Core(CreateError::NotReady));
        }
        if !self
            .policy
            .rules
            .allows_host_navigation(&config.initial_url)
            && !self.policy.allows_chrome_internal_url(&config.initial_url)
        {
            self.policy
                .deny(None, cef_rs_core::ports::PolicyAction::Navigation);
            return Err(BrowserCreateError::PolicyDenied);
        }
        // `None` and an explicit default handle are the same reference: both
        // resolve to the one selected default context. A bad explicit handle is
        // rejected here and never replaced by the default (no fallback).
        let profile = match self.profiles.select(config.profile) {
            Ok(profile) => profile,
            Err(ProfileCreateError::Profile(error)) => {
                return Err(BrowserCreateError::Profile(error));
            }
            Err(_) => return Err(BrowserCreateError::Profile(ProfileError::NotReady)),
        };
        let mut config = config;
        config.profile = Some(profile);
        let local = self.next_browser_local();
        let browser = BrowserId::new(self.generation(), local);
        self.registry
            .begin_create(browser, config.clone())
            .map_err(BrowserCreateError::Core)?;
        if let Err(error) = post(&self.executor, browser, config) {
            self.registry.reject_create(browser, error.clone());
            return Err(BrowserCreateError::PostFailed(error));
        }
        let control =
            RuntimeBrowserControl::new(browser, self.executor.clone(), self.registry.clone());
        Ok(BrowserHandle::new(control))
    }

    pub(in crate::runtime) fn next_browser_local(&mut self) -> u64 {
        // Session entries are never removed; a monotonic local id avoids reusing
        // identity after a failed or closed generation.
        self.next_local = self.next_local.wrapping_add(1);
        self.next_local
    }
}
