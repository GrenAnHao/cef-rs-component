use super::*;

impl UiRegistry {
    pub(in crate::registry) fn lock_requests(
        &self,
    ) -> std::sync::MutexGuard<'_, BTreeMap<(u64, u64), PendingRequest>> {
        self.requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Registers a real pending continuation. Callers must still hold the
    /// registry state lock so draining cannot begin between the gate check and
    /// the insert. Returns `Closing` once drainage is visible; a rejected
    /// registration is never reported as a cancellation.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn inject_request(
        &self,
        browser: BrowserId,
        cancel: impl FnOnce() + Send + 'static,
    ) -> Result<RequestId, EngineError> {
        let state = self.lock();
        if state.draining {
            return Err(EngineError::Closing);
        }
        let Some(entry) = state.browsers.get(&browser) else {
            return Err(EngineError::Closed);
        };
        match entry.session.snapshot().state {
            SessionState::Alive => {}
            SessionState::Creating => return Err(EngineError::NotReady),
            _ => return Err(EngineError::Closing),
        }
        let sequence = self.request_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let id = RequestId { browser, sequence };
        self.lock_requests().insert(
            (browser.local(), sequence),
            PendingRequest {
                cancel: Box::new(cancel),
            },
        );
        Ok(id)
    }

    pub(in crate::registry) fn lock_evals(&self) -> std::sync::MutexGuard<'_, EvalLedger> {
        self.evals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn js_bridge_stats(&self) -> (u64, u64, u64, u64, u64) {
        let evals = self.lock_evals();
        (
            evals.pending_count(),
            evals.completed_count(),
            evals.cancelled_count(),
            evals.stale_dropped(),
            self.js_messages_dropped.load(Ordering::Acquire),
        )
    }

    pub(in crate::registry) fn eval_is_pending(&self, id: EvalRequestId) -> bool {
        self.lock_evals().contains(id)
    }

    pub(in crate::registry) fn record_eval_terminal(
        &self,
        browser: BrowserId,
        event: BrowserEvent,
    ) {
        {
            let mut state = self.lock();
            if let Some(entry) = state.browsers.get_mut(&browser)
                && !matches!(
                    entry.session.snapshot().state,
                    SessionState::Closed | SessionState::CreateFailed
                )
            {
                if entry.eval_events.len() >= 128 {
                    entry.eval_events.pop_front();
                }
                entry.eval_events.push_back(event.clone());
            }
        }
        self.emit(browser, event);
    }

    pub(in crate::registry) fn complete_eval(
        &self,
        id: EvalRequestId,
        expected_epoch: Option<u64>,
        outcome: EvalOutcome,
    ) {
        let resolved = self.lock_evals().complete(id, expected_epoch, outcome);
        if let Some((eval_id, outcome)) = resolved {
            self.record_eval_terminal(
                eval_id.browser,
                BrowserEvent::EvalCompleted {
                    id: eval_id,
                    outcome,
                },
            );
        }
    }

    pub(in crate::registry) fn cancel_browser_evals(&self, browser: BrowserId, reason: EvalError) {
        let cancelled = self.lock_evals().cancel_for_browser(browser, reason);
        for (eval_id, outcome) in cancelled {
            self.record_eval_terminal(
                eval_id.browser,
                BrowserEvent::EvalCompleted {
                    id: eval_id,
                    outcome,
                },
            );
        }
    }

    pub(in crate::registry) fn cancel_all_evals(&self, reason: EvalError) {
        let cancelled = self.lock_evals().cancel_all(reason);
        for (eval_id, outcome) in cancelled {
            self.record_eval_terminal(
                eval_id.browser,
                BrowserEvent::EvalCompleted {
                    id: eval_id,
                    outcome,
                },
            );
        }
    }

    pub(crate) fn audit_ref(&self) -> &NativeAudit {
        &self.audit
    }

    pub(crate) fn host_capabilities(&self) -> cef_rs_core::host_capabilities::HostCapabilities {
        self.policy
            .get()
            .map(|p| p.host_capabilities())
            .unwrap_or_default()
    }

    pub(crate) fn browser_client_state(
        &self,
        browser: BrowserId,
    ) -> Option<Arc<BrowserClientState>> {
        let state = self.lock();
        state
            .browsers
            .get(&browser)
            .filter(|e| !state.draining && !e.cleanup_started)
            .and_then(|e| e.client_state.clone())
    }

    pub(crate) fn is_headless_cdp_enabled(
        &self,
        browser: BrowserId,
    ) -> Result<bool, cef_rs_core::host_capabilities::HostCapabilityError> {
        use cef_rs_core::host_capabilities::HostCapabilityError;
        if browser.runtime() != self.runtime {
            return Err(HostCapabilityError::WrongRuntime);
        }
        let state = self.lock();
        if state.draining {
            return Err(HostCapabilityError::BrowserClosed);
        }
        let Some(entry) = state.browsers.get(&browser) else {
            return Err(HostCapabilityError::BrowserClosed);
        };
        if entry.cleanup_started {
            return Err(HostCapabilityError::BrowserClosed);
        }
        match entry.session.snapshot().state {
            SessionState::Alive => Ok(entry.headless_cdp_enabled),
            SessionState::Creating => Err(HostCapabilityError::NotReady),
            _ => Err(HostCapabilityError::BrowserClosed),
        }
    }

    pub(crate) fn pending_requests(&self) -> u64 {
        let deferred_dialogs = self
            .lock()
            .browsers
            .values()
            .filter(|entry| entry.deferred_force_dialog.is_some())
            .count() as u64;
        self.lock_requests().len() as u64
            + deferred_dialogs
            + self.dialogs.pending()
            + self.menus.pending()
            + self.sources.pending()
            + self.finds.pending()
            + self.prints.pending()
            + self.devtools.pending()
            + self.popups.pending()
            + self.lock_evals().pending_count()
            + self.host_requests.pending_count()
            + self.pdf_exports.pending_count()
            + self.nav_history.pending()
            + self.headless_cdp.active_registrations()
            + self.outbound_drags.pending_count()
            + self.url_requests().map_or(0, |u| u.pending_count())
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn probe_arm_prints<const N: usize>(
        &self,
        owners: [cef_rs_core::ports::WindowBinding; N],
    ) -> Result<[cef_rs_core::print::PrintId; N], EngineError> {
        let state = self.lock();
        if state.draining {
            return Err(EngineError::Closing);
        }
        if !owners.iter().all(|binding| {
            state
                .browsers
                .get(&binding.browser)
                .is_some_and(|e| !e.cleanup_started && e.session.snapshot().is_ready())
        }) {
            return Err(EngineError::NotReady);
        }
        self.prints.probe_arm(self.runtime, owners)
    }

    pub(crate) fn cancelled_requests(&self) -> u64 {
        self.cancelled_requests.load(Ordering::Acquire)
    }

    pub(in crate::registry) fn take_browser_requests(&self, local: u64) -> Vec<PendingRequest> {
        let mut requests = self.lock_requests();
        let keys: Vec<_> = requests
            .range((local, 0)..=(local, u64::MAX))
            .map(|(key, _)| *key)
            .collect();
        keys.into_iter()
            .filter_map(|key| requests.remove(&key))
            .collect()
    }

    pub(in crate::registry) fn take_all_requests(&self) -> Vec<PendingRequest> {
        std::mem::take(&mut *self.lock_requests())
            .into_values()
            .collect()
    }

    /// Invoked from the CEF UI sequence. Callbacks run after the state and
    /// request locks are released, exactly once per taken continuation.
    pub(in crate::registry) fn cancel_requests(&self, requests: Vec<PendingRequest>) {
        let count = requests.len() as u64;
        for request in requests {
            let PendingRequest { cancel } = request;
            cancel();
        }
        self.cancelled_requests.fetch_add(count, Ordering::AcqRel);
    }

    pub(crate) fn cancel_all_requests(&self, on_ui: bool) {
        // Taking the state lock first serializes with `inject_request`, so a
        // concurrent registration either precedes this drain or observes
        // `draining` and is rejected.
        let _state = self.lock();
        let requests = self.take_all_requests();
        drop(_state);
        self.cancel_requests(requests);
        for work in self.menus.drain() {
            work.cancel(&self.audit);
        }
        let _ = self.sources.cancel(None, None, None);
        self.cancel_finds(None, None);
        self.request_auxiliary_close(None, None);
        self.close_child_popups(None, true);
        self.cancel_all_evals(EvalError::Closed);
        let caps = self.host_capabilities();
        self.host_requests.cancel_all(&self.audit, &caps);
        self.headless_cdp.detach_all(on_ui);
        self.frame_texts.cancel_all();
        self.pdf_exports.close_all();
        self.nav_history.close();
        if let Some(urls) = self.url_requests() {
            urls.drain_on_ui(on_ui);
        }
    }
}
