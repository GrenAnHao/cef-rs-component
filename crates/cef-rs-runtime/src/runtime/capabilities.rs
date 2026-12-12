use super::*;

impl Runtime {
    /// The one default profile handle for this runtime generation. Passing it
    /// explicitly and omitting `BrowserConfig::profile` select the same stored
    /// default context (Memory incognito or Persistent global), not a second profile.
    pub fn default_profile_handle(&self) -> ProfileHandle {
        self.profiles.default_handle()
    }

    pub fn profile_state(&self, handle: ProfileHandle) -> Result<ProfileState, ProfileCreateError> {
        self.profiles.state_of(handle)
    }

    pub fn profile_config(
        &self,
        handle: ProfileHandle,
    ) -> Result<ProfileConfig, ProfileCreateError> {
        self.profiles.config_of(handle)
    }

    /// Reserves (or reuses) a named profile and schedules its one native context
    /// creation on CEF UI. Persistent paths must be validated direct children
    /// of root. Pending becomes Ready only after factory return and its handler.
    pub fn create_profile(
        &mut self,
        config: ProfileConfig,
    ) -> Result<ProfileRegistration, ProfileCreateError> {
        if self.finished {
            return Err(ProfileCreateError::Closed);
        }
        if self.state() != RuntimeState::Ready || self.registry.is_draining() {
            return Err(ProfileCreateError::NotReady);
        }
        if self.profiles.is_sealed() {
            return Err(ProfileCreateError::Closed);
        }
        if self.executor.is_stopped() {
            return Err(ProfileCreateError::Closed);
        }
        let registration = self.profiles.reserve_explicit(config)?;
        if !registration.is_new {
            // A repeated reservation never retries a profile id. A Failed
            // handle is reported instead of being presented as an in-progress
            // creation; Ready and Pending handles are returned for sharing.
            return match self.profiles.state_of(registration.handle) {
                Ok(ProfileState::Failed) => {
                    Err(ProfileCreateError::Profile(ProfileError::NotReady))
                }
                Ok(ProfileState::Ready | ProfileState::Pending) => Ok(registration),
                Err(error) => Err(error),
            };
        }
        if let Err(error) = self.executor.post(TaskPayload::CreateProfile {
            handle: registration.handle,
        }) {
            // A rejected post leaves the profile Pending forever otherwise;
            // the core transition merges it into Failed without CEF work.
            let _ = self
                .profiles
                .create_returned_failed_for_post(registration.handle);
            return Err(ProfileCreateError::PostFailed(error));
        }
        Ok(registration)
    }

    /// Flushes the selected cookie backing store only; this is not an all-storage flush.
    pub fn flush_profile_cookies(
        &self,
        handle: ProfileHandle,
    ) -> Result<CookieFlushTicket, ProfileCreateError> {
        if self.finished {
            return Err(ProfileCreateError::Closed);
        }
        if self.state() != RuntimeState::Ready || self.registry.is_draining() {
            return Err(ProfileCreateError::NotReady);
        }
        self.flushes.request(handle)
    }

    /// Test only: correlate a single named request with its genuine callback,
    /// retaining only the normal UI completion marker, never a CEF wrapper.
    #[cfg(feature = "test-support")]
    pub fn probe_hold_cookie_flush_marker(
        &self,
        profile: ProfileHandle,
    ) -> Result<(), EngineError> {
        if profile.runtime() != self.generation() {
            return Err(EngineError::WrongRuntime);
        }
        if self.finished || self.registry.is_draining() {
            return Err(EngineError::Closing);
        }
        self.profiles
            .select(Some(profile))
            .map_err(|_| EngineError::NotReady)?;
        self.flushes.probe_arm_marker(profile)
    }

    #[cfg(feature = "test-support")]
    pub fn probe_cookie_flush_marker(&self) -> Option<crate::test_support::CookieFlushMarkerProbe> {
        self.flushes.probe_marker()
    }

    #[cfg(feature = "test-support")]
    pub fn probe_release_cookie_flush_marker(
        &self,
        profile: ProfileHandle,
        sequence: u64,
    ) -> Result<TaskId, EngineError> {
        if self.finished || !self.registry.is_draining() {
            return Err(EngineError::InvalidRequest);
        }
        self.flushes.probe_release_marker(profile, sequence)
    }

    /// Starts an asynchronous identity comparison on the CEF UI sequence. The
    /// ticket only ever holds owned booleans; no CEF object leaves the UI
    /// thread. `poll` is nonblocking and never calls CEF.
    pub fn compare_profiles(
        &self,
        left: ProfileHandle,
        right: ProfileHandle,
    ) -> Result<ProfileComparisonTicket, ProfileCreateError> {
        if self.finished {
            return Err(ProfileCreateError::Closed);
        }
        if self.executor.is_stopped() {
            return Err(ProfileCreateError::Closed);
        }
        let ticket = self.profiles.begin_comparison(left, right)?;
        if let Err(error) = self.executor.post(TaskPayload::CompareContexts {
            sequence: ticket.sequence(),
            left,
            right,
        }) {
            self.profiles.discard_comparison(ticket.sequence());
            return Err(ProfileCreateError::PostFailed(error));
        }
        Ok(ticket)
    }

    pub(in crate::runtime) fn generation(&self) -> RuntimeGeneration {
        self.registry.runtime_generation()
    }

    /// Same owned mailbox used by native callbacks; no native/host UI object escapes.
    /// Retained sources become permanently closed at OnBeforeClose. `latest` is
    /// a query; hosts consume `take_update` after a wake to re-arm notifications.
    pub fn frame_source(&self, browser: BrowserId) -> Result<Arc<dyn FrameSource>, EngineError> {
        self.registry.frame_source(browser)
    }

    /// Submit a caller-held frame to the two actual mailbox gates for the
    /// explicit windowless replay test. No CEF call or callback is performed.
    #[cfg(feature = "test-support")]
    pub fn probe_replay_retired_view(
        &self,
        live: BrowserId,
        frame: &cef_rs_core::ports::OwnedFrame,
    ) -> Result<[Option<String>; 2], EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry.probe_replay_retired_view(live, frame)
    }

    /// Claim the one-shot view attachment for the Browser behind `handle`.
    ///
    /// The returned token keeps the caller's own `BrowserHandle`, so a later
    /// drop requests the ordinary Graceful close through the original control
    /// and close-ticket sequence; no second runtime control is constructed.
    /// The claim itself is sticky in the registry: this Browser can be attached
    /// once, even if the returned token is dropped unused. `Creating` is valid
    /// because creation was already requested; this call never creates or
    /// initializes anything.
    ///
    /// Only the full `BrowserId` carried by the handle is authoritative for the
    /// claim, and that check runs against this Runtime's own registry entry. A
    /// host is trusted to pass the handle returned by this Runtime's
    /// `create_browser`; `BrowserHandle::new` is a public core constructor, so a
    /// forged `BrowserControl` reporting the same `BrowserId` still consumes the
    /// real one-shot claim and would be the control closed on token drop. The
    /// adapter therefore never treats its own return value as proof of the
    /// caller's control identity.
    pub fn attach_browser(
        &self,
        handle: &BrowserHandle,
    ) -> Result<BrowserAttachment, AttachmentError> {
        // The full identity and lifecycle gate lives in one place: the claim is
        // decided under the registry state lock. This only reads the owned
        // BrowserId from the caller's own control.
        let browser = handle.snapshot().browser;
        let (source, surface_mode) = self.registry.claim_view_attachment(browser)?;
        let ax_tree = self.registry.ax_tree_slot(browser).unwrap_or_default();
        let cursor_slot = self.registry.cursor_slot(browser).unwrap_or_default();
        let native_context_menu = self
            .registry
            .native_context_menu_slot(browser)
            .unwrap_or_default();
        Ok(BrowserAttachment::new(browser, handle.clone(), source)
            .with_ax_tree(ax_tree)
            .with_cursor_slot(cursor_slot)
            .with_native_context_menu(native_context_menu)
            .with_surface_mode(surface_mode)
            .with_runtime_bridge(crate::attachment::RuntimeBrowserBridge::new(
                browser,
                Arc::downgrade(&self.registry),
            )))
    }

    pub fn native_browser_hwnd(&self, browser: BrowserId) -> Option<std::num::NonZeroUsize> {
        self.registry.native_browser_hwnd(browser)
    }

    pub fn browser_surface_mode(&self, browser: BrowserId) -> Option<BrowserSurfaceMode> {
        self.registry.surface_mode(browser)
    }

    pub fn windowless_rendering_enabled(&self) -> bool {
        self.config.settings.windowless_rendering_enabled
    }

    /// CPU pixel allocations for both surfaces, all retained snapshots and
    /// capture/presentation scratch. Not process RSS or GPU/atlas allocation.
    pub fn frame_budget_stats(&self, browser: BrowserId) -> Result<FrameBudgetStats, EngineError> {
        self.registry.frame_budget_stats(browser)
    }

    /// Explicit UI-neutral menu opt-in. Does not install a presenter/provider
    /// or assert native window authentication. Missing managed capabilities
    /// reject the entire opening with the registration's first diagnostic.
    /// Request managed DevTools for one Browser. Default closed: unconfigured
    /// capacity and any existing auxiliary are refused by pure bookkeeping
    /// before CEF is touched; no Show service is installed yet.
    pub fn open_devtools(&self, browser: BrowserId) -> Result<(), EngineError> {
        self.registry.open_devtools(browser)
    }
    pub fn open_devtools_at(
        &self,
        browser: BrowserId,
        inspect_x: i32,
        inspect_y: i32,
    ) -> Result<(), EngineError> {
        self.registry
            .open_devtools_at(browser, Some((inspect_x, inspect_y)))
    }
    /// Maps an OSR view-relative DIP coordinate to physical screen coordinates
    /// if the host view has supplied a window screen origin.
    pub fn browser_screen_point(
        &self,
        browser: BrowserId,
        view_x: i32,
        view_y: i32,
    ) -> Option<(i32, i32)> {
        self.registry.browser_screen_point(browser, view_x, view_y)
    }

    pub fn devtools_tails(&self, browser: BrowserId) -> Option<String> {
        self.registry.devtools_tails(browser)
    }
    /// Explicit host opt-in for confirmed printing. Until this is called the
    /// print handler cancels every dialog and never queues a callback.
    pub fn enable_print_confirmation(&self) -> Result<(), EngineError> {
        crate::print_provider::enable();
        Ok(())
    }
    /// Pre-approve exactly one print job for this Browser and document name.
    pub fn approve_print_job(
        &self,
        browser: BrowserId,
        document: &str,
        registration: std::num::NonZeroU64,
    ) -> Result<bool, EngineError> {
        // Snapshot the real main-frame epoch at approval: a later navigation
        // must invalidate this token instead of inheriting it.
        let epoch = self
            .registry
            .document_epoch(browser)
            .ok_or(EngineError::Closed)?;
        Ok(crate::print_provider::approve_job(
            browser,
            document,
            registration,
            epoch,
        ))
    }
    /// Continue or cancel a pending print dialog. The callback itself stays on
    /// the CEF UI thread; this only posts the decision.
    pub fn resolve_print_dialog(
        &self,
        browser: BrowserId,
        accept: bool,
    ) -> Result<(), EngineError> {
        self.registry.resolve_print_dialog(browser, accept)
    }
    #[cfg(feature = "test-support")]
    /// Test-only print trigger through the real BrowserHost.
    pub fn probe_print(&self, browser: BrowserId) -> Result<(), EngineError> {
        self.registry.probe_print(browser)
    }
    /// True while a print dialog callback is stored and awaiting resolution.
    pub fn print_dialog_pending(&self, browser: BrowserId) -> bool {
        self.registry.print_dialog_pending(browser)
    }
    /// Monotonic main-frame document epoch for this Browser. Real LoadStarted
    /// events increment it; unknown Browsers return None.
    pub fn document_epoch(&self, browser: BrowserId) -> Option<u64> {
        self.registry.document_epoch(browser)
    }
    /// Number of print operations still awaiting a terminal result. A shutdown
    /// gate must see zero; the ledger is empty until a real provider exists.
    pub fn print_pending(&self) -> u64 {
        self.registry.print_pending()
    }
    /// Current auxiliary phase for diagnostics: reserved / issued / created /
    /// before-close, or None when no slot exists. Read-only.
    pub fn devtools_phase(&self, browser: BrowserId) -> Option<&'static str> {
        self.registry.devtools_phase(browser)
    }
    /// Explicitly close the associated DevTools browser (CefSharp CloseDevTools).
    pub fn close_dev_tools(&self, browser: BrowserId) -> Result<(), EngineError> {
        self.registry.close_devtools(browser)
    }
    /// Association sampled right after an explicit close_dev_tools.
    pub fn devtools_associated_after_close(&self, browser: BrowserId) -> Option<bool> {
        self.registry.devtools_associated_after_close(browser)
    }
    /// Association reported by the browser host's own HasDevTools() after
    /// ShowDevTools: Some(true) means a real DevTools browser exists for it.
    pub fn devtools_associated(&self, browser: BrowserId) -> Option<bool> {
        self.registry.devtools_associated(browser)
    }
    /// Number of auxiliary DevTools slots still held for this Browser. Zero is
    /// the only value a shutdown may treat as fully retired.
    pub fn devtools_pending(&self, browser: BrowserId) -> u64 {
        self.registry.devtools_pending(browser)
    }
    /// Explicit host opt-in for managed DevTools capacity. Default stays
    /// closed; this records the bound but does not itself Show a DevTools
    /// browser or accept any auxiliary window as retired.
    pub fn configure_devtools(&self, capacity: std::num::NonZeroUsize) -> Result<(), EngineError> {
        self.registry.configure_devtools(capacity)
    }
    /// Host opt-in for the structural menu forms CEF's windowless model lacks:
    /// a checkable item and a one-level submenu, appended as host-managed items.
    pub fn configure_menu_structure(&self, enabled: bool) -> Result<(), EngineError> {
        self.registry.configure_menu_structure(enabled)
    }
    /// Host opt-in for standard browser page items (`Back`, `Forward`, `Reload`,
    /// `Copy` on non-empty selection, `Select All`) when CEF's windowless OSR
    /// menu has no edit commands (blank areas, links, non-editable text).
    pub fn configure_menu_navigation(&self, enabled: bool) -> Result<(), EngineError> {
        self.registry.configure_menu_navigation(enabled)
    }
    /// The host-managed structural command the last real selection landed on.
    pub fn host_menu_item(&self) -> Option<i32> {
        self.registry.host_menu_item()
    }
    /// `(CEF asked for a context-menu handler, one was bound)` counts. Host-facing
    /// diagnostic for "the right click never reached the component".
    pub fn context_menu_handler_counts(&self) -> (u64, u64) {
        self.registry.menu_handler_counts()
    }
    /// Whether a menu bridge binding currently answers this Browser.
    pub fn context_menu_bound(&self, browser: BrowserId) -> bool {
        self.registry.menu_bridge.get(browser).is_some()
    }
    pub fn configure_finds(
        &self,
        limits: cef_rs_core::find::FindLimits,
    ) -> Result<(), EngineError> {
        self.registry.configure_finds(limits)
    }
    pub fn find_diagnostics(&self) -> crate::FindDiagnostics {
        self.registry.finds.snapshot()
    }
    pub fn set_find_sink(
        &self,
        browser: BrowserId,
        sink: Option<Arc<dyn cef_rs_core::find::FindResultSink>>,
    ) -> Result<(), EngineError> {
        if browser.runtime() != self.generation() {
            return Err(EngineError::WrongRuntime);
        }
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry.set_host_find_sink(browser, sink)
    }
    pub fn find(
        &self,
        browser: BrowserId,
        search_text: &str,
        forward: bool,
        match_case: bool,
        find_next: bool,
    ) -> Result<cef_rs_core::find::FindOperationId, EngineError> {
        if browser.runtime() != self.generation() {
            return Err(EngineError::WrongRuntime);
        }
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry
            .host_find(browser, search_text, forward, match_case, find_next)
    }
    pub fn stop_finding(
        &self,
        browser: BrowserId,
        clear_selection: bool,
    ) -> Result<(), EngineError> {
        if browser.runtime() != self.generation() {
            return Err(EngineError::WrongRuntime);
        }
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry.host_stop_finding(browser, clear_selection)
    }
    pub fn js_bridge_diagnostics(&self) -> (u64, u64, u64, u64, u64) {
        self.registry.js_bridge_stats()
    }
    pub fn set_resource_interceptor(
        &self,
        interceptor: Option<Arc<dyn cef_rs_core::custom_schemes::ResourceInterceptor>>,
    ) -> Result<(), EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        if self.registry.is_draining() {
            return Err(EngineError::Closing);
        }
        self.policy.set_interceptor(interceptor);
        Ok(())
    }

    pub fn set_allow_chrome_internal_urls(&self, enabled: bool) {
        self.policy.set_allow_chrome_internal_urls(enabled);
    }

    pub fn set_js_bridge_allow_subframes(&self, enabled: bool) {
        self.policy.set_js_bridge_allow_subframes(enabled);
    }

    pub fn set_next_browser_legacy_binding(&self, enabled: bool) {
        self.policy.set_next_browser_legacy_binding(enabled);
    }

    pub fn set_js_repository_settings(
        &self,
        settings: Option<JsRepositorySettings>,
    ) -> Result<(), EngineError> {
        self.policy.set_js_repository_settings(settings)
    }
    pub fn register_profile_scheme_handler(
        &self,
        profile: ProfileHandle,
        binding: cef_rs_core::custom_schemes::ProfileSchemeBinding,
    ) -> Result<crate::profiles::ProfileSchemeTicket, ProfileCreateError> {
        if self.finished {
            return Err(ProfileCreateError::Closed);
        }
        if self.state() != RuntimeState::Ready || self.registry.is_draining() {
            return Err(ProfileCreateError::NotReady);
        }
        let ticket = self.profiles.begin_scheme_registration(profile, &binding)?;
        let sequence = ticket.sequence();
        if let Err(error) = self.executor.post(TaskPayload::RegisterProfileScheme {
            sequence,
            handle: profile,
            binding,
        }) {
            self.profiles
                .fail_scheme_registration(sequence, ProfileCreateError::PostFailed(error.clone()));
            return Err(ProfileCreateError::PostFailed(error));
        }
        Ok(ticket)
    }

    pub fn set_host_capabilities(
        &self,
        capabilities: cef_rs_core::host_capabilities::HostCapabilities,
    ) -> Result<(), EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        if self.registry.is_draining() {
            return Err(EngineError::Closing);
        }
        self.policy.set_host_capabilities(capabilities);
        Ok(())
    }

    pub fn host_capability_pending_count(&self) -> u64 {
        self.registry.host_requests.pending_count()
    }

    pub(in crate::runtime) fn ensure_capability_active(
        &self,
        browser: BrowserId,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        use cef_rs_core::host_capabilities::HostCapabilityError;
        if self.finished || self.registry.is_draining() {
            return Err(HostCapabilityError::BrowserClosed);
        }
        if browser.runtime() != self.generation() {
            return Err(HostCapabilityError::WrongRuntime);
        }
        if self.state() != RuntimeState::Ready {
            return Err(HostCapabilityError::NotReady);
        }
        Ok(())
    }

    pub(in crate::runtime) fn post_host_resolution(
        &self,
        browser: BrowserId,
        claim: impl FnOnce() -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError>,
        payload: impl FnOnce() -> TaskPayload,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        use cef_rs_core::host_capabilities::HostCapabilityError;
        self.ensure_capability_active(browser)?;
        claim()?;
        self.executor
            .post(payload())
            .map(|_| ())
            .map_err(|_| HostCapabilityError::PostFailed)
    }

    pub fn start_download(
        &self,
        browser: BrowserId,
        url: impl Into<String>,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        use cef_rs_core::host_capabilities::HostCapabilityError;
        self.ensure_capability_active(browser)?;
        if self.policy.host_capabilities().download.is_none() {
            return Err(HostCapabilityError::CapabilityDisabled);
        }
        let url = url.into();
        if !self.policy.rules.allows_network(&url) {
            self.policy
                .deny(Some(browser), cef_rs_core::ports::PolicyAction::Download);
            return Err(HostCapabilityError::CapabilityDisabled);
        }
        if !self.registry.snapshot(browser).is_ready() {
            return Err(HostCapabilityError::NotReady);
        }
        self.executor
            .post(TaskPayload::StartDownload { browser, url })
            .map(|_| ())
            .map_err(|_| HostCapabilityError::PostFailed)
    }

    pub fn confirm_download(
        &self,
        id: cef_rs_core::host_capabilities::DownloadId,
        destination: PathBuf,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        let roots = self.policy.forbidden_roots();
        let validated =
            cef_rs_core::host_capabilities::validate_download_destination(&destination, &roots)?;
        self.post_host_resolution(
            id.browser,
            || self.registry.host_requests.claim_confirm_download(id),
            move || TaskPayload::ConfirmDownload {
                id,
                destination: validated,
            },
        )
    }

    pub fn cancel_download(
        &self,
        id: cef_rs_core::host_capabilities::DownloadId,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        self.post_host_resolution(
            id.browser,
            || self.registry.host_requests.claim_cancel_download(id),
            move || TaskPayload::CancelDownload { id },
        )
    }

    pub fn pause_download(
        &self,
        id: cef_rs_core::host_capabilities::DownloadId,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        self.post_host_resolution(
            id.browser,
            || {
                self.registry
                    .host_requests
                    .claim_pause_or_resume_download(id)
            },
            move || TaskPayload::PauseDownload { id },
        )
    }

    pub fn resume_download(
        &self,
        id: cef_rs_core::host_capabilities::DownloadId,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        self.post_host_resolution(
            id.browser,
            || {
                self.registry
                    .host_requests
                    .claim_pause_or_resume_download(id)
            },
            move || TaskPayload::ResumeDownload { id },
        )
    }

    pub fn set_diagnostics_sink(&self, sink: Option<Arc<dyn cef_rs_core::ports::DiagnosticsSink>>) {
        self.registry.set_diagnostics_sink(sink);
    }

    pub fn resolve_file_dialog(
        &self,
        id: cef_rs_core::host_capabilities::HostRequestId,
        decision: cef_rs_core::host_capabilities::FileDialogDecision,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        self.ensure_capability_active(id.browser)?;
        self.registry
            .host_requests
            .claim_file_dialog(id, &decision)?;
        self.executor
            .post(TaskPayload::ResolveFileDialog { id, decision })
            .map(|_| ())
            .map_err(|_| cef_rs_core::host_capabilities::HostCapabilityError::PostFailed)
    }

    pub fn resolve_js_dialog(
        &self,
        id: cef_rs_core::host_capabilities::HostRequestId,
        decision: cef_rs_core::host_capabilities::JsDialogDecision,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        self.post_host_resolution(
            id.browser,
            || self.registry.host_requests.claim_js_dialog(id),
            move || TaskPayload::ResolveJsDialog { id, decision },
        )
    }

    pub fn resolve_permission(
        &self,
        id: cef_rs_core::host_capabilities::HostRequestId,
        decision: cef_rs_core::host_capabilities::PermissionDecision,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        self.post_host_resolution(
            id.browser,
            || self.registry.host_requests.claim_permission(id),
            move || TaskPayload::ResolvePermission { id, decision },
        )
    }

    pub fn resolve_auth(
        &self,
        id: cef_rs_core::host_capabilities::HostRequestId,
        decision: cef_rs_core::host_capabilities::AuthDecision,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        self.post_host_resolution(
            id.browser,
            || self.registry.host_requests.claim_auth(id),
            move || TaskPayload::ResolveAuth { id, decision },
        )
    }

    pub fn resolve_certificate(
        &self,
        id: cef_rs_core::host_capabilities::HostRequestId,
        decision: cef_rs_core::host_capabilities::CertificateDecision,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        self.post_host_resolution(
            id.browser,
            || self.registry.host_requests.claim_certificate(id, decision),
            move || TaskPayload::ResolveCertificate { id, decision },
        )
    }

    pub(in crate::runtime) fn ensure_cookies_ready(
        &self,
    ) -> Result<(), cef_rs_core::host_capabilities::HostCapabilityError> {
        if self.finished || self.registry.is_draining() {
            return Err(cef_rs_core::host_capabilities::HostCapabilityError::BrowserClosed);
        }
        if self.state() != RuntimeState::Ready {
            return Err(cef_rs_core::host_capabilities::HostCapabilityError::NotReady);
        }
        Ok(())
    }

    pub fn visit_profile_cookies(
        &self,
        profile: ProfileHandle,
        url: Option<String>,
        include_http_only: bool,
    ) -> Result<crate::CookieVisitTicket, cef_rs_core::host_capabilities::HostCapabilityError> {
        self.ensure_cookies_ready()?;
        self.profile_cookies
            .visit_cookies(profile, url, include_http_only)
    }

    pub fn set_profile_cookie(
        &self,
        profile: ProfileHandle,
        url: impl Into<String>,
        cookie: cef_rs_core::host_capabilities::CookieRecord,
    ) -> Result<crate::CookieMutationTicket, cef_rs_core::host_capabilities::HostCapabilityError>
    {
        self.ensure_cookies_ready()?;
        self.profile_cookies.set_cookie(profile, url.into(), cookie)
    }

    pub fn delete_profile_cookies(
        &self,
        profile: ProfileHandle,
        url: Option<String>,
        cookie_name: Option<String>,
    ) -> Result<crate::CookieMutationTicket, cef_rs_core::host_capabilities::HostCapabilityError>
    {
        self.ensure_cookies_ready()?;
        self.profile_cookies
            .delete_cookies(profile, url, cookie_name)
    }

    pub fn clear_profile_http_auth_credentials(
        &self,
        profile: ProfileHandle,
    ) -> Result<crate::ProfileActionTicket, cef_rs_core::host_capabilities::HostCapabilityError>
    {
        self.ensure_cookies_ready()?;
        self.profile_cookies.clear_http_auth_credentials(profile)
    }

    pub fn clear_profile_certificate_exceptions(
        &self,
        profile: ProfileHandle,
    ) -> Result<crate::ProfileActionTicket, cef_rs_core::host_capabilities::HostCapabilityError>
    {
        self.ensure_cookies_ready()?;
        self.profile_cookies.clear_certificate_exceptions(profile)
    }

    pub fn close_profile_connections(
        &self,
        profile: ProfileHandle,
    ) -> Result<crate::ProfileActionTicket, cef_rs_core::host_capabilities::HostCapabilityError>
    {
        self.ensure_cookies_ready()?;
        self.profile_cookies.close_all_connections(profile)
    }

    pub fn set_profile_preference(
        &self,
        profile: ProfileHandle,
        name: impl Into<String>,
        value: cef_rs_core::host_capabilities::PreferenceValue,
    ) -> Result<crate::ProfileActionTicket, cef_rs_core::host_capabilities::HostCapabilityError>
    {
        self.ensure_cookies_ready()?;
        self.profile_cookies
            .set_preference(profile, name.into(), value)
    }

    pub fn set_profile_proxy(
        &self,
        profile: ProfileHandle,
        proxy: cef_rs_core::host_capabilities::ProxyConfig,
    ) -> Result<crate::ProfileActionTicket, cef_rs_core::host_capabilities::HostCapabilityError>
    {
        self.ensure_cookies_ready()?;
        self.profile_cookies.set_proxy(profile, proxy)
    }

    pub fn ax_tree_slot(
        &self,
        browser: BrowserId,
    ) -> Result<cef_rs_core::accessibility::AxTreeSlot, EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        self.registry.ax_tree_slot(browser)
    }

    pub fn finish_outbound_drag(
        &self,
        browser: BrowserId,
        finish: cef_rs_core::outbound_drag::OutboundDragFinish,
    ) -> Result<cef_rs_core::ports::CommandId, EngineError> {
        if self.finished || self.executor.is_stopped() {
            return Err(EngineError::Closed);
        }
        self.registry
            .submit_outbound_drag_finish(browser, &self.executor, finish)
    }

    pub fn start_url_request(
        &self,
        spec: cef_rs_core::url_request::UrlRequestSpec,
    ) -> Result<crate::UrlRequestTicket, cef_rs_core::url_request::UrlRequestError> {
        use cef_rs_core::url_request::UrlRequestError;
        if self.finished {
            return Err(UrlRequestError::Closing);
        }
        if self.state() != RuntimeState::Ready {
            return Err(UrlRequestError::NotReady);
        }
        let draining = self.registry.is_draining() || self.executor.is_stopped();
        self.url_requests.submit(spec, &self.executor, draining)
    }

    pub fn set_url_request_auth_resolver(&self, resolver: Option<crate::UrlRequestAuthResolver>) {
        if self.finished && resolver.is_some() {
            return;
        }
        self.url_requests.set_auth_resolver(resolver);
    }

    pub fn url_request_pending_count(&self) -> u64 {
        self.url_requests.pending_count()
    }
}
