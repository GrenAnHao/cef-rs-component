use super::*;

impl UiRegistry {
    #[cfg(feature = "test-support")]
    pub(crate) fn post_menu_cancel(
        &self,
        id: cef_rs_core::menu::ContextMenuRequestId,
        binding: cef_rs_core::ports::WindowBinding,
        revision: u64,
    ) -> Result<(), EngineError> {
        let executor = self.executor().ok_or(EngineError::Closed)?;
        let ticket = self.menus.reserve_cancel(id, binding, revision)?;
        if let Err(error) = executor.post(TaskPayload::MenuCancel(ticket)) {
            // Exact request + attempt only. Failure is not a native answer;
            // pending ownership remains for an explicit retry/close drainage.
            self.menus.rollback(ticket);
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn lock_source_admission(
        &self,
        browser: BrowserId,
    ) -> Result<impl Drop + '_, EngineError> {
        let s = self.lock();
        if s.draining {
            return Err(EngineError::Closing);
        }
        if !s.browsers.get(&browser).is_some_and(|e| {
            !e.cleanup_started && e.session.snapshot().state == SessionState::Alive
        }) {
            return Err(EngineError::Closed);
        }
        Ok(s)
    }
    /// Host-facing managed DevTools open for one original Browser. Only the
    /// admission half exists: the preflight is real, but no Show/WindowInfo
    /// path is installed yet, so this never claims an auxiliary was opened.
    pub(crate) fn close_devtools(self: &Arc<Self>, browser: BrowserId) -> Result<(), EngineError> {
        {
            let s = self.lock();
            if s.draining {
                return Err(EngineError::Closing);
            }
        }
        let executor = self.executor().ok_or(EngineError::Closed)?;
        executor
            .post_close(TaskPayload::CloseDevTools { browser })
            .map(|_| ())
    }
    pub(crate) fn open_devtools(self: &Arc<Self>, browser: BrowserId) -> Result<(), EngineError> {
        self.open_devtools_at(browser, None)
    }
    pub(crate) fn open_devtools_at(
        self: &Arc<Self>,
        browser: BrowserId,
        inspect_at: Option<(i32, i32)>,
    ) -> Result<(), EngineError> {
        {
            let s = self.lock();
            if s.draining {
                return Err(EngineError::Closing);
            }
        }
        let retarget_open = inspect_at.is_some() && self.devtools.associated(browser) == Some(true);
        if !retarget_open {
            self.devtools.preflight_open(browser)?;
        }
        let executor = self.executor().ok_or(EngineError::Closed)?;
        executor
            .post_close(TaskPayload::OpenDevTools {
                browser,
                inspect_at,
            })
            .map(|_| ())
    }
    pub(crate) fn devtools_tails(&self, browser: BrowserId) -> Option<String> {
        self.devtools.tails(browser)
    }
    /// Pure diagnostic: current auxiliary phase for this owner, if any.
    pub(crate) fn devtools_associated_after_close(&self, browser: BrowserId) -> Option<bool> {
        self.devtools.after_close(browser)
    }
    pub(crate) fn devtools_associated(&self, browser: BrowserId) -> Option<bool> {
        self.devtools.associated(browser)
    }
    pub(crate) fn devtools_phase(&self, browser: BrowserId) -> Option<&'static str> {
        self.devtools.phase_name(browser)
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn probe_print(&self, browser: BrowserId) -> Result<(), EngineError> {
        self.executor()
            .ok_or(EngineError::Closed)?
            .post_close(TaskPayload::ProbePrint { browser })?;
        Ok(())
    }
    /// Pure diagnostic: a stored print dialog still awaiting the host.
    pub(crate) fn print_dialog_pending(&self, browser: BrowserId) -> bool {
        crate::print_provider::has_dialog(browser)
    }
    /// Main-frame document epoch, or None when the Browser is unknown.
    pub(crate) fn document_epoch(&self, browser: BrowserId) -> Option<u64> {
        self.lock()
            .browsers
            .get(&browser)
            .map(|entry| entry.document_epoch)
    }
    /// Pure diagnostic: print operations still awaiting a terminal result.
    /// Post one host decision for a pending print dialog onto the CEF UI lane.
    pub(crate) fn resolve_print_dialog(
        &self,
        browser: BrowserId,
        accept: bool,
    ) -> Result<(), EngineError> {
        self.executor()
            .ok_or(EngineError::Closed)?
            .post_close(TaskPayload::ResolvePrintDialog { browser, accept })?;
        Ok(())
    }
    pub(crate) fn print_pending(&self) -> u64 {
        self.prints.pending()
    }
    /// Pure diagnostic: how many auxiliary slots this owner still holds.
    pub(crate) fn devtools_pending(&self, browser: BrowserId) -> u64 {
        self.devtools.pending_for(browser)
    }
    /// Explicit opt-in for the managed DevTools auxiliary service. An
    /// unconfigured Runtime keeps the capability closed; the ledger admits a
    /// single configuration and refuses one after shutdown admission stops.
    pub(crate) fn configure_devtools(
        &self,
        capacity: std::num::NonZeroUsize,
    ) -> Result<(), EngineError> {
        {
            let s = self.lock();
            if s.draining {
                return Err(EngineError::Closing);
            }
        }
        self.devtools.configure(capacity)
    }
    pub(crate) fn note_menu_handler_request(&self, bound: bool) {
        self.menu_handler_requests.fetch_add(1, Ordering::AcqRel);
        if bound {
            self.menu_handler_bound.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub(crate) fn menu_handler_counts(&self) -> (u64, u64) {
        (
            self.menu_handler_requests.load(Ordering::Acquire),
            self.menu_handler_bound.load(Ordering::Acquire),
        )
    }

    pub(crate) fn configure_menu_structure(&self, enabled: bool) -> Result<(), EngineError> {
        let s = self.lock();
        if s.draining {
            return Err(EngineError::Closing);
        }
        drop(s);
        self.menu_structure.store(enabled, Ordering::Release);
        Ok(())
    }

    pub(crate) fn menu_structure_enabled(&self) -> bool {
        self.menu_structure.load(Ordering::Acquire)
    }

    pub(crate) fn configure_menu_navigation(&self, enabled: bool) -> Result<(), EngineError> {
        let s = self.lock();
        if s.draining {
            return Err(EngineError::Closing);
        }
        drop(s);
        self.menu_navigation.store(enabled, Ordering::Release);
        Ok(())
    }

    pub(crate) fn menu_navigation_enabled(&self) -> bool {
        self.menu_navigation.load(Ordering::Acquire)
    }

    /// Real selection of a host-managed structural item, recorded so the
    /// receipt can distinguish it from a CEF edit command.
    pub(crate) fn note_host_menu_item(&self, command_id: i32) {
        self.host_menu_items
            .store(command_id as u64 | (1 << 32), Ordering::Release);
    }

    pub(crate) fn host_menu_item(&self) -> Option<i32> {
        let v = self.host_menu_items.load(Ordering::Acquire);
        (v >> 32 == 1).then_some((v & 0xffff_ffff) as i32)
    }

    pub(crate) fn configure_finds(
        &self,
        limits: cef_rs_core::find::FindLimits,
    ) -> Result<(), EngineError> {
        let s = self.lock();
        if s.draining {
            return Err(EngineError::Closing);
        }
        self.finds.configure(limits)
    }
    pub(crate) fn bind_spelling(
        &self,
        binding: &Arc<crate::menu_bridge::Binding>,
        config: crate::SpellingConfig,
    ) -> Result<(), EngineError> {
        let s = self.lock();
        if s.draining || binding.retired.load(Ordering::Acquire) {
            return Err(EngineError::Closing);
        }
        if !s.browsers.get(&binding.browser).is_some_and(|e| {
            !e.cleanup_started
                && matches!(
                    e.session.snapshot().state,
                    SessionState::Creating | SessionState::Alive
                )
        }) || !self
            .menu_bridge
            .get(binding.browser)
            .is_some_and(|b| Arc::ptr_eq(&b, binding))
        {
            return Err(EngineError::Closed);
        }
        binding.spelling.configure(config)?;
        drop(s);
        let _ = self.executor().map(|ex| {
            ex.post(TaskPayload::SpellingPreferences {
                browser: binding.browser,
            })
        });
        Ok(())
    }
    pub(crate) fn bind_find_results(
        &self,
        binding: &Arc<crate::menu_bridge::Binding>,
        sink: Arc<dyn cef_rs_core::find::FindResultSink>,
    ) -> Result<(), EngineError> {
        let s = self.lock();
        if s.draining || binding.retired.load(Ordering::Acquire) || !self.finds.configured() {
            return Err(EngineError::NotReady);
        }
        if !s.browsers.get(&binding.browser).is_some_and(|e| {
            !e.cleanup_started
                && matches!(
                    e.session.snapshot().state,
                    SessionState::Creating | SessionState::Alive
                )
        }) || !self
            .menu_bridge
            .get(binding.browser)
            .is_some_and(|b| Arc::ptr_eq(&b, binding))
        {
            return Err(EngineError::Closed);
        }
        let result = binding.find.set(sink);
        drop(s);
        result.map_err(|_| EngineError::InvalidRequest)
    }
    pub(crate) fn find_pristine(&self, browser: BrowserId) -> bool {
        self.lock()
            .browsers
            .get(&browser)
            .and_then(|e| e.client_state.as_ref())
            .is_some_and(|c| !c.find_unmanaged.load(Ordering::Acquire))
    }
    pub(crate) fn host_find_unmanaged(&self, browser: BrowserId) -> bool {
        self.lock()
            .browsers
            .get(&browser)
            .and_then(|e| e.client_state.as_ref())
            .is_some_and(|c| c.find_unmanaged.load(Ordering::Acquire))
    }
    #[cfg(test)]
    pub(crate) fn mark_alive_for_test(&self, browser: BrowserId) {
        let mut s = self.lock();
        if let Some(entry) = s.browsers.get_mut(&browser) {
            entry.session.after_created();
            entry.created_reported = true;
        }
    }
    pub(crate) fn find_browser(&self, browser: BrowserId) -> Option<Browser> {
        let owner = {
            let state = self.lock();
            state
                .browsers
                .get(&browser)
                .filter(|e| !e.cleanup_started)
                .and_then(|e| e.native.clone())
        };
        // This API returns a CEF wrapper; its AddRef occurs AFTER the guard.
        owner.map(|native| native.as_ref().clone())
    }
    pub(crate) fn find_native_matches(&self, browser: BrowserId, native: &Browser) -> bool {
        self.find_browser(browser).is_some_and(|mut current| {
            self.audit.record();
            native.is_valid() != 0 && native.is_same(Some(&mut current)) != 0
        })
    }
    pub(crate) fn post_find_cleanup(
        &self,
        id: cef_rs_core::find::FindOperationId,
    ) -> Result<(), EngineError> {
        self.executor()
            .ok_or(EngineError::Closed)?
            .post_close(TaskPayload::FindCancel(id))
            .map(|_| ())
    }
    pub(crate) fn configure_source_views(
        &self,
        limits: cef_rs_core::source_view::SourceViewLimits,
    ) -> Result<(), EngineError> {
        let s = self.lock();
        if s.draining {
            return Err(EngineError::Closing);
        }
        self.sources.configure(limits)
    }
    pub(crate) fn bind_source_viewer(
        &self,
        binding: &Arc<crate::menu_bridge::Binding>,
        viewer: Arc<dyn cef_rs_core::source_view::SourceViewSink>,
    ) -> Result<(), EngineError> {
        let s = self.lock();
        if s.draining || binding.retired.load(Ordering::Acquire) {
            return Err(EngineError::Closed);
        }
        if !self.sources.configured() {
            return Err(EngineError::NotReady);
        }
        if !s.browsers.get(&binding.browser).is_some_and(|e| {
            !e.cleanup_started
                && matches!(
                    e.session.snapshot().state,
                    SessionState::Creating | SessionState::Alive
                )
        }) || !self
            .menu_bridge
            .get(binding.browser)
            .is_some_and(|b| Arc::ptr_eq(&b, binding))
        {
            return Err(EngineError::Closed);
        }
        let result = binding.source.set(viewer);
        drop(s);
        result.map_err(|_| EngineError::InvalidRequest)
    }
    pub(crate) fn post_source_result(
        &self,
        id: cef_rs_core::source_view::SourceOperationId,
        result: Result<
            cef_rs_core::source_view::SourceText,
            cef_rs_core::source_view::SourceFailure,
        >,
    ) -> Result<(), EngineError> {
        self.executor()
            .ok_or(EngineError::Closed)?
            .post(TaskPayload::SourceResult { id, result })?;
        Ok(())
    }
    pub(crate) fn post_source_release(
        &self,
        id: cef_rs_core::source_view::SourceOperationId,
    ) -> Result<(), EngineError> {
        self.executor()
            .ok_or(EngineError::Closed)?
            .post_close(TaskPayload::SourceReleased(id))?;
        Ok(())
    }
    /// Original normalized metadata only; no fallback or native context clone.
    pub(crate) fn recorded_auxiliary_profile(
        &self,
        browser: BrowserId,
    ) -> Result<cef_rs_core::contracts::ProfileHandle, EngineError> {
        if browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        self.lock()
            .browsers
            .get(&browser)
            .and_then(|e| e.session.configuration().profile)
            .filter(|p| p.runtime() == self.runtime)
            .ok_or(EngineError::NotReady)
    }
    pub(crate) fn note_auxiliary_native_call(&self) {
        self.audit.record();
    }
    pub(crate) fn post_auxiliary_client_released(
        &self,
        id: crate::devtools::AuxiliaryId,
        native_id: i32,
    ) -> Result<(), EngineError> {
        self.executor()
            .ok_or(EngineError::Closed)?
            .post_close(TaskPayload::AuxiliaryClientReleased { id, native_id })?;
        Ok(())
    }
    pub(crate) fn post_auxiliary_references_released(
        &self,
        id: crate::devtools::AuxiliaryId,
        native_id: i32,
    ) -> Result<(), EngineError> {
        self.executor()
            .ok_or(EngineError::Closed)?
            .post_close(TaskPayload::AuxiliaryReferencesReleased { id, native_id })?;
        Ok(())
    }
    pub(crate) fn post_auxiliary_native_released(
        &self,
        id: crate::devtools::AuxiliaryId,
        native_id: i32,
    ) -> Result<(), EngineError> {
        self.executor()
            .ok_or(EngineError::Closed)?
            .post_close(TaskPayload::AuxiliaryNativeReleased { id, native_id })?;
        Ok(())
    }
    /// Data-only pre-native reservation under the ORIGINAL lifecycle gate.
    /// Caller owns the menu work and its original lease permit; actual native
    /// Browser/Frame/Host/context/window-policy checks still precede any Show.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn reserve_auxiliary_menu(
        &self,
        scope: &crate::menu_bridge::Scope,
        menu: cef_rs_core::menu::ContextMenuRequestId,
    ) -> Result<crate::devtools::AuxiliaryId, EngineError> {
        if menu.browser != scope.browser || menu.sequence == 0 {
            return Err(EngineError::InvalidRequest);
        }
        self.with_auxiliary_menu_owner(scope, |_| {
            self.devtools
                .reserve(scope.browser, scope.serial, scope.native_id)
        })
    }

    // This private helper is only used with the pure ledger operations below.
    // No CEF/user callbacks or native wrapper drops under the Registry guard.
    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::registry) fn with_auxiliary_menu_owner<T>(
        &self,
        scope: &crate::menu_bridge::Scope,
        record: impl FnOnce(cef_rs_core::contracts::ProfileHandle) -> Result<T, EngineError>,
    ) -> Result<T, EngineError> {
        if scope.context.binding != scope.stamp.binding()
            || scope.context.binding_revision != scope.stamp.revision()
            || scope.stamp.binding().browser != scope.browser
            || scope.context.frame_id != scope.frame_id
            || scope.frame_id.is_empty()
            || scope.native_id <= 0
        {
            return Err(EngineError::InvalidRequest);
        }
        let registry = scope.registry.upgrade().ok_or(EngineError::Closed)?;
        if !std::ptr::eq(Arc::as_ptr(&registry), self) {
            return Err(EngineError::WrongRuntime);
        }
        // Hold these Rust owners BEFORE the lifecycle guard so even rejection
        // releases opaque target allocations only after the guard has gone.
        let original = scope.registration.upgrade().ok_or(EngineError::Closed)?;
        let current = self
            .menu_bridge
            .get(scope.browser)
            .ok_or(EngineError::Closed)?;
        if !Arc::ptr_eq(&original, &current) {
            return Err(EngineError::InvalidRequest);
        }
        if !scope.current() {
            return Err(EngineError::InvalidRequest);
        }
        let state = self.lock();
        if state.draining || original.retired.load(Ordering::Acquire) {
            return Err(EngineError::Closing);
        }
        if original.browser != scope.browser
            || original.serial != scope.serial
            || original.epoch.load(Ordering::Acquire) != scope.epoch
        {
            return Err(EngineError::InvalidRequest);
        }
        let entry = state
            .browsers
            .get(&scope.browser)
            .ok_or(EngineError::Closed)?;
        if entry.cleanup_started || entry.session.snapshot().state != SessionState::Alive {
            return Err(EngineError::Closing);
        }
        let profile = entry
            .session
            .configuration()
            .profile
            .ok_or(EngineError::NotReady)?;
        if profile.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        record(profile)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn preflight_auxiliary_menu_preparation(
        &self,
        scope: &crate::menu_bridge::Scope,
        id: crate::devtools::AuxiliaryId,
    ) -> Result<(), EngineError> {
        self.with_auxiliary_preparation(scope, id, |_| Ok(()))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn attach_auxiliary_menu_context(
        &self,
        scope: &crate::menu_bridge::Scope,
        id: crate::devtools::AuxiliaryId,
    ) -> Result<(), EngineError> {
        self.with_auxiliary_preparation(scope, id, |_| self.devtools.attach_context(id))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn attach_auxiliary_menu_client(
        &self,
        scope: &crate::menu_bridge::Scope,
        id: crate::devtools::AuxiliaryId,
    ) -> Result<cef_rs_core::contracts::ProfileHandle, EngineError> {
        self.with_auxiliary_preparation(scope, id, |profile| {
            self.devtools.attach_prepared_client(id, profile)?;
            Ok(profile)
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::registry) fn with_auxiliary_preparation<T>(
        &self,
        scope: &crate::menu_bridge::Scope,
        id: crate::devtools::AuxiliaryId,
        record: impl FnOnce(cef_rs_core::contracts::ProfileHandle) -> Result<T, EngineError>,
    ) -> Result<T, EngineError> {
        if id.owner != scope.browser || id.serial != scope.serial {
            return Err(EngineError::InvalidRequest);
        }
        self.with_auxiliary_menu_owner(scope, |profile| {
            self.devtools
                .preflight_reserved_origin(id, scope.native_id)?;
            record(profile)
        })
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn post_auxiliary_preparation_probe(
        &self,
        request: cef_rs_core::menu::ContextMenuRequestId,
        binding: cef_rs_core::ports::WindowBinding,
        revision: u64,
    ) -> Result<crate::test_support::AuxiliaryPreparationTicket, EngineError> {
        if request.browser != binding.browser
            || request.browser.runtime() != self.runtime
            || self.is_draining()
        {
            return Err(EngineError::InvalidRequest);
        }
        let parent = self.snapshot(request.browser);
        if !parent.is_ready()
            || parent.navigation.address != crate::menu_bridge_fixture::fixture_url()
        {
            return Err(EngineError::InvalidRequest);
        }
        let executor = self.executor().ok_or(EngineError::Closed)?;
        let reservation = self.menus.reserve_cancel(request, binding, revision)?;
        let witness = crate::test_support::AuxiliaryPreparationTicket::default();
        if let Err(e) = executor.post(TaskPayload::ProbeAuxiliaryPreparation {
            request,
            reservation,
            witness: witness.clone(),
        }) {
            self.menus.rollback(reservation);
            return Err(e);
        }
        Ok(witness)
    }

    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn probe_prepare_unissued_auxiliary(
        self: &Arc<Self>,
        request: cef_rs_core::menu::ContextMenuRequestId,
        work: &crate::menu_native::MenuWork,
    ) -> Result<crate::test_support::AuxiliaryPreparationReport, EngineError> {
        use crate::test_support::AuxiliaryPreparationReport;
        if work.request() != request
            || !work.is_managed_native()
            || self.snapshot(request.browser).navigation.address
                != crate::menu_bridge_fixture::fixture_url()
        {
            return Err(EngineError::InvalidRequest);
        }
        let pending_before = self.devtools.pending();
        if pending_before != 0 {
            return Err(EngineError::InvalidRequest);
        }
        // Only the private accounting fixture is reserved. No menu capability
        // is enabled and there is no native auxiliary creation/Show path here.
        self.devtools.configure(std::num::NonZeroUsize::MIN)?;
        let mut prepared = crate::devtools::prepare::PreparedAuxiliary::from_menu(self, work)?;
        prepared.prepare_client()?;
        let pending_prepared = self.devtools.pending();
        let owner = prepared.id().owner;
        // Actual RequestContext and CEF-owned Rust client are retired on the
        // original CEF UI sequence, before the original menu is answered.
        drop(prepared);
        let pending_released = self.devtools.pending();
        if pending_prepared != 1 || owner != request.browser || pending_released != 0 {
            return Err(EngineError::InvalidRequest);
        }
        Ok(AuxiliaryPreparationReport {
            browser: (owner.runtime().value(), owner.local()),
            menu_sequence: request.sequence,
            cef_ui_thread: crate::executor::current_thread_id(),
            pending_before,
            pending_prepared,
            pending_released,
        })
    }

    /// Explicit later observation if the two tail samples still found a window.
    /// No timer, requeue or implicit retry is installed by this operation.
    pub(crate) fn observe_auxiliary_window(
        &self,
        id: crate::devtools::AuxiliaryId,
        native_id: i32,
    ) -> Result<bool, EngineError> {
        self.auxiliary_windows.observe(self, id, native_id)
    }
    pub(crate) fn schedule_auxiliary_close(&self, id: crate::devtools::AuxiliaryId) {
        self.post_auxiliary_closes(vec![id]);
    }
    pub(in crate::registry) fn request_auxiliary_close(
        &self,
        browser: Option<BrowserId>,
        serial: Option<u64>,
    ) {
        self.post_auxiliary_closes(self.devtools.request_close(browser, serial));
    }
    pub(in crate::registry) fn post_auxiliary_closes(
        &self,
        ids: Vec<crate::devtools::AuxiliaryId>,
    ) {
        for id in ids {
            let ticket = match self.devtools.reserve_close(id) {
                Ok(Some(ticket)) => ticket,
                Ok(None) => continue,
                Err(_) => {
                    self.devtools.fault();
                    continue;
                }
            };
            let result = self
                .executor()
                .ok_or(EngineError::Closed)
                .and_then(|e| e.post_close(TaskPayload::AuxiliaryClose(ticket)));
            if result.is_err() {
                self.devtools.close_post_failed(ticket);
            }
        }
    }
}
