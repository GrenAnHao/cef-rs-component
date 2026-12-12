use super::*;

impl UiRegistry {
    pub(crate) fn snapshot(&self, browser: BrowserId) -> BrowserSnapshot {
        let state = self.lock();
        state.browsers.get(&browser).map_or(
            BrowserSnapshot {
                browser,
                creation_accepted: false,
                state: SessionState::CreateFailed,
                navigation: Default::default(),
                renderer: Default::default(),
            },
            |entry| entry.session.snapshot(),
        )
    }

    /// Read-only endpoint retains the very same mailbox as every CEF callback.
    /// It remains a closed snapshot after OnBeforeClose, never a replacement slot.
    pub(crate) fn frame_source(
        &self,
        browser: BrowserId,
    ) -> Result<Arc<dyn FrameSource>, EngineError> {
        self.mailbox(browser)
            .map(|store| store as Arc<dyn FrameSource>)
    }

    /// Test an already-owned VIEW frame against the authoritative closed and
    /// live mailbox publication gates. Does not emulate a CEF callback or
    /// call the observer; no native handle or caller-provided mailbox is used.
    #[cfg(feature = "test-support")]
    pub(crate) fn probe_replay_retired_view(
        &self,
        live: BrowserId,
        frame: &cef_rs_core::ports::OwnedFrame,
    ) -> Result<[Option<String>; 2], EngineError> {
        let original = frame.info.browser;
        if original.runtime() != self.runtime || live.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        if original == live || frame.info.surface != SurfaceKind::View {
            return Err(EngineError::InvalidRequest);
        }
        let (closed_store, live_store) = {
            let state = self.lock();
            if state.draining {
                return Err(EngineError::Closing);
            }
            let closed = state.browsers.get(&original).ok_or(EngineError::Closed)?;
            let successor = state.browsers.get(&live).ok_or(EngineError::Closed)?;
            if closed.session.snapshot().state != SessionState::Closed
                || !successor.session.snapshot().is_ready()
                || successor.cleanup_started
            {
                return Err(EngineError::NotReady);
            }
            (closed.store.clone(), successor.store.clone())
        };
        let rejection =
            |store: &FrameMailbox| store.publish(frame.clone()).err().map(|e| format!("{e:?}"));
        Ok([rejection(&closed_store), rejection(&live_store)])
    }

    /// One-shot view binding, checked entirely under the existing registry
    /// state lock. The complete `BrowserId` (Runtime generation + local) must
    /// designate a live entry that is not draining, not Closing/Closed/
    /// CreateFailed, and whose authoritative frame source is still open.
    /// `Creating` is accepted because creation was already requested by the
    /// Runtime; this never creates or initializes a Browser itself.
    pub(crate) fn claim_view_attachment(
        &self,
        browser: BrowserId,
    ) -> Result<(Arc<dyn FrameSource>, BrowserSurfaceMode), AttachmentError> {
        let mut state = self.lock();
        // Both identity components are validated under the same registry lock as
        // the one-shot flag. `browsers` is keyed by the full BrowserId, so a
        // foreign generation can never match a local entry.
        if browser.runtime() != self.runtime {
            return Err(AttachmentError::Engine(EngineError::WrongRuntime));
        }
        if state.draining {
            return Err(AttachmentError::Engine(EngineError::Closing));
        }
        let entry = state
            .browsers
            .get_mut(&browser)
            .ok_or(AttachmentError::Engine(EngineError::Closed))?;
        match entry.session.snapshot().state {
            SessionState::Creating | SessionState::Alive => {}
            SessionState::Closing => return Err(AttachmentError::Engine(EngineError::Closing)),
            SessionState::Closed | SessionState::CreateFailed => {
                return Err(AttachmentError::Engine(EngineError::Closed));
            }
        }
        if entry.store.is_closed() {
            return Err(AttachmentError::Engine(EngineError::Closed));
        }
        if entry.view_attachment_claimed {
            return Err(AttachmentError::AlreadyAttached);
        }
        entry.view_attachment_claimed = true;
        entry.routing.set_view_attached(true);
        let seed_created =
            entry.created_reported || entry.session.snapshot().state == SessionState::Alive;
        {
            let mut view_events = self
                .view_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut initial = VecDeque::new();
            if seed_created {
                initial.push_back(BrowserEvent::Created);
            }
            view_events.insert(
                browser,
                ViewEventBuffer {
                    events: initial,
                    created_emitted: seed_created,
                    terminal_emitted: false,
                },
            );
        }
        let source: Arc<dyn FrameSource> = entry.store.clone();
        Ok((source, entry.session.surface_mode()))
    }

    pub(crate) fn native_browser_hwnd(&self, browser: BrowserId) -> Option<NonZeroUsize> {
        if browser.runtime() != self.runtime {
            return None;
        }
        self.lock()
            .browsers
            .get(&browser)
            .and_then(|entry| entry.native_hwnd.as_ref()?.browser_hwnd)
    }

    pub(crate) fn schedule_native_child_destroy(
        &self,
        browser: BrowserId,
        live_hwnd: Option<NonZeroUsize>,
    ) -> bool {
        let stored_hwnd = self
            .lock()
            .browsers
            .get(&browser)
            .and_then(|entry| entry.native_hwnd.as_ref()?.browser_hwnd);
        let Some(hwnd) = live_hwnd.or(stored_hwnd) else {
            return false;
        };
        if !crate::native_hwnd::is_valid_window(hwnd) {
            return false;
        }
        let Some(executor) = self.executor() else {
            return false;
        };
        executor
            .post_close(TaskPayload::DestroyNativeChildHwnd { browser, hwnd })
            .is_ok()
    }

    pub(crate) fn surface_mode(&self, browser: BrowserId) -> Option<BrowserSurfaceMode> {
        if browser.runtime() != self.runtime {
            return None;
        }
        self.lock()
            .browsers
            .get(&browser)
            .map(|entry| entry.session.surface_mode())
    }

    pub(in crate::registry) fn update_native_bounds_state(
        &self,
        browser: BrowserId,
        rect: PixelRect,
    ) -> Result<(Option<NonZeroUsize>, bool), EngineError> {
        let mut state = self.lock();
        let entry = state
            .browsers
            .get_mut(&browser)
            .ok_or(EngineError::Closed)?;
        let child = entry
            .native_hwnd
            .as_mut()
            .ok_or(EngineError::InvalidRequest)?;
        child.last_bounds = rect;
        Ok((child.browser_hwnd, child.visible))
    }

    pub(in crate::registry) fn native_set_visible_state(
        &self,
        browser: BrowserId,
        visible: bool,
    ) -> Option<(Option<NonZeroUsize>, PixelRect)> {
        let mut state = self.lock();
        let entry = state.browsers.get_mut(&browser)?;
        let child = entry.native_hwnd.as_mut()?;
        child.visible = visible;
        Some((child.browser_hwnd, child.last_bounds))
    }

    pub(crate) fn mailbox(&self, browser: BrowserId) -> Result<Arc<FrameMailbox>, EngineError> {
        if browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        self.lock()
            .browsers
            .get(&browser)
            .map(|entry| entry.store.clone())
            .ok_or(EngineError::Closed)
    }

    pub(crate) fn frame_budget_stats(
        &self,
        browser: BrowserId,
    ) -> Result<cef_rs_core::frame_budget::BudgetStats, EngineError> {
        if browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        let budget = {
            let state = self.lock();
            state
                .browsers
                .get(&browser)
                .ok_or(EngineError::Closed)?
                .store
                .budget()
        };
        // Reaping an external CPU owner can run its destructor; never do this
        // while a registry/native ownership lock is held.
        Ok(budget.stats())
    }

    pub(crate) fn snapshots(&self) -> Vec<BrowserSnapshot> {
        self.lock()
            .browsers
            .values()
            .map(|entry| entry.session.snapshot())
            .collect()
    }

    /// Every instance released its durable CefBrowser reference and UI-owned
    /// capture resources. Frame/pixel ownership alone is pure data, but a client
    /// can now contain D3D COM refs: those must retire before the barrier.
    pub(crate) fn native_refs_clear(&self) -> bool {
        let clear = self.lock().browsers.values().all(|entry| {
            entry.native.is_none()
                && !entry.cleanup_started
                && entry.deferred_force_dialog.is_none()
                && entry
                    .capture
                    .as_ref()
                    .is_none_or(|capture| capture.native_refs_clear())
        });
        let clear = clear
            && self.prints.pending() == 0
            && self.auxiliary_native.is_empty()
            && self.auxiliary_windows.is_empty()
            && !self.devtools.faulted()
            && self.popups.is_clear()
            && self.lock_evals().pending_count() == 0
            && self.host_requests.is_clear()
            && self.pdf_exports.pending_count() == 0
            && self.nav_history.pending() == 0
            && self.headless_cdp.active_registrations() == 0
            && self.outbound_drags.is_clear()
            && self.url_requests().is_none_or(|u| u.is_clear());
        #[cfg(feature = "test-support")]
        {
            clear
                && self
                    .probe_dialogs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty()
                && self
                    .probe_renderers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty()
        }
        #[cfg(not(feature = "test-support"))]
        {
            clear
        }
    }

    pub(crate) fn open_browsers(&self) -> Vec<BrowserId> {
        let state = self.lock();
        state
            .browsers
            .values()
            .filter(|entry| {
                !matches!(
                    entry.session.snapshot().state,
                    SessionState::Closed | SessionState::CreateFailed
                )
            })
            .map(|entry| entry.session.snapshot().browser)
            .collect()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn all_terminal(&self) -> bool {
        let state = self.lock();
        state.browsers.values().all(|entry| {
            matches!(
                entry.session.snapshot().state,
                SessionState::Closed | SessionState::CreateFailed
            )
        })
    }
}
