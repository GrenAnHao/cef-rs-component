use super::*;

impl UiRegistry {
    /// Test-only stimulus for the exact trusted fixture. No caller script or
    /// renderer callback is manufactured; the result must come back through CEF.
    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn probe_pressure_title_now(&self, browser: BrowserId, step: u16) {
        use crate::test_support::{
            PRESSURE_EVENT_CAPACITY, PRESSURE_FIXTURE_URL, PRESSURE_SOURCE_FIXTURE_URL,
            PRESSURE_TITLE_PREFIX,
        };
        if step == 0 || usize::from(step) > PRESSURE_EVENT_CAPACITY + 1 {
            return;
        }
        let native = {
            let state = self.lock();
            state
                .browsers
                .get(&browser)
                .filter(|e| {
                    !state.draining && !e.cleanup_started && e.session.snapshot().is_ready()
                })
                .and_then(|e| e.native.clone())
        };
        let Some(native) = native else {
            return;
        };
        self.audit.record();
        let Some(frame) = native.main_frame() else {
            return;
        };
        self.audit.record();
        let url = CefString::from(&frame.url()).to_string();
        if !matches!(
            url.as_str(),
            PRESSURE_FIXTURE_URL | PRESSURE_SOURCE_FIXTURE_URL
        ) {
            return;
        }
        let script =
            CefString::from(format!("document.title='{PRESSURE_TITLE_PREFIX}{step}';").as_str());
        self.audit.record();
        frame.execute_java_script(Some(&script), None, 1);
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn post_command_pressure_close(
        &self,
        browser: BrowserId,
        executor: &Executor,
        expectation: crate::test_support::PressureExpectation,
    ) -> Result<(), EngineError> {
        if browser.runtime() != self.runtime {
            return Err(EngineError::WrongRuntime);
        }
        {
            let mut state = self.lock();
            if state.draining {
                return Err(EngineError::Closing);
            }
            if !state.browsers.contains_key(&browser) {
                return Err(EngineError::Closed);
            }
            if !Self::qualifies_pressure_flush(&state, browser, expectation) {
                return Err(EngineError::InvalidRequest);
            }
            let entry = state
                .browsers
                .get_mut(&browser)
                .ok_or(EngineError::Closed)?;
            if !entry.session.snapshot().is_ready()
                || entry.cleanup_started
                || entry.command_pressure.is_some()
            {
                return Err(EngineError::InvalidRequest);
            }
            entry.command_pressure = Some(crate::test_support::CommandPressure::default());
        }
        // Native PostTask is outside the registry borrow. A refusal rolls back
        // only the still-unexecuted reservation on this exact Browser.
        if let Err(error) = executor.post(TaskPayload::ProbeCommandPressureClose {
            browser,
            expectation,
        }) {
            if let Some(entry) = self.lock().browsers.get_mut(&browser)
                && entry
                    .command_pressure
                    .as_ref()
                    .is_some_and(|probe| probe.thread == 0)
            {
                entry.command_pressure = None;
            }
            return Err(error);
        }
        Ok(())
    }

    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn qualifies_pressure_flush(
        state: &RegistryState,
        a: BrowserId,
        expectation: crate::test_support::PressureExpectation,
    ) -> bool {
        let Some((profile, sequence)) = expectation.flush() else {
            return true;
        };
        let owner = match expectation.peer_flush() {
            Some(peer)
                if peer.browser != a
                    && peer.browser.runtime() == a.runtime()
                    && profile.local() != 0 =>
            {
                peer.browser
            }
            Some(_) => return false,
            None => a,
        };
        sequence > 0
            && profile.runtime() == a.runtime()
            && state.browsers.get(&owner).is_some_and(|entry| {
                entry.session.snapshot().is_ready()
                    && !entry.cleanup_started
                    && entry.session.configuration().profile == Some(profile)
            })
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn command_pressure_status(
        &self,
        browser: BrowserId,
    ) -> Option<crate::test_support::CommandPressure> {
        self.lock().browsers.get(&browser)?.command_pressure.clone()
    }

    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn sample_managed_pressure_cut(
        &self,
        browser: BrowserId,
        cut: crate::test_support::ManagedPressureCut,
    ) -> Result<crate::test_support::ManagedPressureReceipt, String> {
        use crate::test_support::{
            ManagedPressureReceipt, PRESSURE_EVENT_CAPACITY, PRESSURE_TITLE_PREFIX,
        };
        let state = self.snapshot(browser);
        let title = state
            .navigation
            .title
            .strip_prefix(PRESSURE_TITLE_PREFIX)
            .and_then(|value| value.parse::<u64>().ok());
        let menu = self
            .menu_bridge
            .get(browser)
            .ok_or("original managed registration missing")?
            .snapshot();
        if !state.is_ready()
            || title != Some(PRESSURE_EVENT_CAPACITY as u64 + 1)
            || cut.menu.browser != browser
            || !self.menus.is_pending(cut.menu)
            || self.menus.pending() != 1
            || menu.opened != 2
            || menu.published != 2
            || menu.cancelled != 1
            || menu.actions_submitted != 1
            || menu.retired
            || menu.first_failure.is_some()
        {
            return Err("original managed menu/title not present at command pressure".into());
        }
        let source = self.sources.snapshot();
        if cut.source.browser != browser
            || self.sources.held_visitor_probe() != Some(cut.source)
            || source.faulted
            || source.pending != 1
            || !matches!(source.active.as_slice(), [s] if s.operation == cut.source
                && s.native_live && s.host_live && !s.cancelled && s.callback_received)
        {
            return Err("original visitor not pending at command pressure".into());
        }
        if !self.original_peer_find_pending(browser, cut.find) {
            return Err("survivor Find did not remain unresolved at command pressure".into());
        }
        let key = |id: BrowserId, seq| [id.runtime().value(), id.local(), seq];
        Ok(ManagedPressureReceipt {
            menu: key(cut.menu.browser, cut.menu.sequence),
            source: key(cut.source.browser, cut.source.sequence),
            find: key(cut.find.browser, cut.find.sequence),
            title: title.expect("qualified title"),
        })
    }

    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn original_peer_find_pending(
        &self,
        a: BrowserId,
        id: cef_rs_core::find::FindOperationId,
    ) -> bool {
        let find = self.finds.snapshot();
        id.browser != a
            && id.browser.runtime() == a.runtime()
            && self.snapshot(id.browser).is_ready()
            && !find.faulted
            && find.first_failure.is_none()
            && find.started == 2
            && find.finished == 1
            && find.pending == 1
            && matches!(find.active.as_slice(), [f] if f.operation==id && f.issued && f.stop_attempted && f.stop_submitted
                && f.outcome.is_none() && f.last_result.is_none() && f.first_failure.is_none())
    }

    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn sample_window_menu_cut(
        &self,
        browser: BrowserId,
        request: cef_rs_core::menu::ContextMenuRequestId,
        window: u64,
        source: Option<cef_rs_core::source_view::SourceOperationId>,
        find: Option<cef_rs_core::find::FindOperationId>,
    ) -> Result<crate::test_support::WindowMenuCut, String> {
        let binding = self
            .menu_bridge
            .get(browser)
            .ok_or("original window menu registration missing")?;
        let status = binding.snapshot();
        let lease = binding
            .target
            .lease
            .snapshot()
            .map_err(|e| format!("original window menu lease: {e:?}"))?;
        let prior_source_actions = u64::from(source.is_some());
        if request.browser != browser
            || window == 0
            || lease.binding.browser != browser
            || lease.binding.window != window
            || lease.retired
            || lease.faulted
            || lease.in_flight != 0
            || binding.fixture.load(Ordering::Acquire) != 1
            || status.retired
            || status.first_failure.is_some()
            || status.opened != 1 + prior_source_actions
            || status.published != 1 + prior_source_actions
            || status.cancelled != prior_source_actions
            || status.actions_submitted != prior_source_actions
            || self.menus.pending() != 1
            || !self.menus.is_pending(request)
        {
            return Err("exact original window menu not pending at command pressure".into());
        }
        if let Some(id) = source {
            let d = self.sources.snapshot();
            if id.browser != browser
                || self.sources.held_visitor_probe() != Some(id)
                || d.faulted
                || d.pending != 1
                || d.native_live != 1
                || d.host_live != 1
                || !matches!(d.active.as_slice(), [s] if s.operation == id && s.menu.browser == browser
                    && s.menu.sequence > 0 && s.menu.sequence < request.sequence && s.callback_received
                    && s.native_live && s.host_live && !s.cancelled && s.first_failure.is_none())
            {
                return Err(
                    "original A source visitor did not survive to its pressured close".into(),
                );
            }
        }
        if find.is_some_and(|id| !self.original_peer_find_pending(browser, id)) {
            return Err("original B Find stopped being unresolved at pressured Close".into());
        }
        Ok(crate::test_support::WindowMenuCut {
            menu: [browser.runtime().value(), browser.local(), request.sequence],
            find: find.map(|id| {
                [
                    id.browser.runtime().value(),
                    id.browser.local(),
                    id.sequence,
                ]
            }),
            host_window: window,
            source: source.map(|id| {
                [
                    id.browser.runtime().value(),
                    id.browser.local(),
                    id.sequence,
                ]
            }),
        })
    }

    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn run_command_pressure_close(
        self: &Arc<Self>,
        browser: BrowserId,
        expectation: crate::test_support::PressureExpectation,
    ) {
        use crate::test_support::{CommandPressure, PressureExpectation};
        let Some(executor) = self.executor() else {
            return;
        };
        let mut w = CommandPressure {
            thread: crate::executor::current_thread_id(),
            ..Default::default()
        };
        w.menu_pending_before = self.menus.pending();
        let outcome = (|| {
            if let PressureExpectation::ManagedMenu(cut) = expectation {
                self.sample_managed_pressure_cut(browser, cut)?;
            } else if let PressureExpectation::WindowMenu(request, window, _, source, find, _) =
                expectation
            {
                self.sample_window_menu_cut(browser, request, window, source, find)?;
            } else if matches!(expectation, PressureExpectation::ProbeMenu(_)) {
                let menu = self
                    .probe_menu_status(browser)
                    .ok_or("original menu status missing")?;
                if w.menu_pending_before != 1
                    || !menu.deferred
                    || menu.copies != 1
                    || menu.cancel_calls != 0
                    || menu.answering.is_some()
                    || menu.error.is_some()
                    || menu
                        .witnesses
                        .first()
                        .is_none_or(|m| m.browser != (browser.runtime().value(), browser.local()))
                {
                    return Err("original menu continuation not pending at pressure entry".into());
                }
            } else if w.menu_pending_before != 0 {
                return Err("no-menu pressure admitted with a pending native menu".into());
            }
            // A single CEF UI turn posts owned commands without executing any
            // of their tasks inline. No UI wait, pump or competing worker.
            for _ in 0..cef_rs_core::session::COMMAND_CAPACITY {
                let id = self
                    .submit_command(browser, &executor, BrowserCommand::StopLoading)
                    .map_err(|e| format!("post pressured command: {e:?}"))?;
                if w.accepted == 0 {
                    w.first_sequence = id.sequence;
                }
                if w.first_sequence.checked_add(w.accepted) != Some(id.sequence) {
                    return Err("noncontiguous admitted command sequence".into());
                }
                w.accepted += 1;
            }
            w.overflow_refused =
                self.submit_command(browser, &executor, BrowserCommand::StopLoading)
                    == Err(EngineError::Backpressure);
            w.pending_at_close = self
                .lock()
                .browsers
                .get(&browser)
                .map_or(0, |e| e.session.pending_commands());
            w.menu_pending_at_close = self.menus.pending();
            if expectation == PressureExpectation::NoMenu && w.menu_pending_at_close != 0 {
                return Err("unexpected menu at no-menu pressure Close".into());
            }
            if let Some((profile, sequence)) = expectation.flush() {
                if expectation.peer_flush().is_some()
                    && !Self::qualifies_pressure_flush(&self.lock(), browser, expectation)
                {
                    return Err("original survivor no longer owns the named flush profile".into());
                }
                if !self
                    .flushes
                    .get()
                    .and_then(Weak::upgrade)
                    .is_some_and(|flushes| {
                        flushes.probe_marker_pending_at_close(profile, sequence, w.thread)
                    })
                {
                    return Err("exact original cookie flush not pending at pressured close".into());
                }
                w.held_cookie_flush_at_close =
                    Some([profile.runtime().value(), profile.local(), sequence]);
                w.peer_flush_browser_at_close = expectation
                    .peer_flush()
                    .map(|f| (f.browser.runtime().value(), f.browser.local()));
            }
            if let PressureExpectation::ManagedMenu(cut) = expectation {
                if !w.overflow_refused
                    || w.pending_at_close != cef_rs_core::session::COMMAND_CAPACITY
                {
                    return Err("managed close requires a full original command queue".into());
                }
                w.held_managed_at_close = Some(self.sample_managed_pressure_cut(browser, cut)?);
            } else if let PressureExpectation::WindowMenu(
                request,
                window,
                _,
                source,
                find,
                prints,
            ) = expectation
            {
                if !w.overflow_refused
                    || w.pending_at_close != cef_rs_core::session::COMMAND_CAPACITY
                {
                    return Err("window menu close requires a full original command queue".into());
                }
                w.held_window_menu_at_close =
                    Some(self.sample_window_menu_cut(browser, request, window, source, find)?);
                if let Some(cut) = prints {
                    let qualified = cut.ids.into_iter().zip(cut.windows).all(|(id, window)| {
                        self.prints.probe_status(id).is_some_and(|status| {
                            status.origin.binding.browser == id.browser
                                && status.origin.binding.window == window
                                && status.phase
                                    == cef_rs_core::print::PrintPhase::AwaitingConfirmation
                                && !status.cancel_requested
                                && !status.resources_retired
                                && status.accepted_job.is_none()
                                && status.outcome.is_none()
                        })
                    });
                    if !qualified {
                        return Err(
                            "original print confirmations not pending at pressure Close cut".into(),
                        );
                    }
                    w.held_window_prints_at_close = Some(cut.identities());
                }
            }
            match self.schedule_browser_close(browser, CloseMode::Force, None) {
                Some(Ok(task)) => w.close_task = Some((task.runtime.value(), task.sequence)),
                Some(Err(error)) => return Err(format!("original close post rejected: {error:?}")),
                None => return Err("original close was not posted".into()),
            }
            w.new_command_refused_after_intent =
                self.submit_command(browser, &executor, BrowserCommand::StopLoading)
                    == Err(EngineError::Closing);
            if !(w.overflow_refused && w.new_command_refused_after_intent) {
                return Err("command backpressure or close slot mismatch".into());
            }
            Ok(())
        })();
        w.error = outcome.err();
        if let Some(entry) = self.lock().browsers.get_mut(&browser) {
            entry.command_pressure = Some(w);
        }
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn probe_menu_status(
        &self,
        browser: BrowserId,
    ) -> Option<crate::test_support::MenuProbeSnapshot> {
        let (client, retired) = {
            let s = self.lock();
            let e = s.browsers.get(&browser)?;
            (e.client_state.clone(), e.menu_probe_final.clone())
        };
        let mut snapshot = client
            .map(|c| c.menu_probe.snapshot())
            .or_else(|| retired.map(|p| p.snapshot()))?;
        snapshot.pending_continuations = self.menus.pending();
        Some(snapshot)
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn probe_menu_deferred_enable(
        &self,
        browser: BrowserId,
        lease: cef_rs_core::menu_lease::MenuLease,
    ) -> Result<(), EngineError> {
        let client = {
            let s = self.lock();
            s.browsers
                .get(&browser)
                .filter(|e| !s.draining && !e.cleanup_started && e.session.snapshot().is_ready())
                .and_then(|e| e.client_state.clone())
                .ok_or(EngineError::Closed)?
        };
        let nz = |n| std::num::NonZeroUsize::new(n).unwrap();
        if lease
            .snapshot()
            .map_err(|_| EngineError::InvalidRequest)?
            .binding
            .browser
            != browser
        {
            return Err(EngineError::InvalidRequest);
        }
        self.menus.configure(
            nz(1),
            cef_rs_core::menu::MenuLimits {
                max_entries: nz(32),
                max_label_bytes: nz(256),
                max_total_label_bytes: nz(2048),
            },
        )?;
        client.menu_probe.enable_deferred(lease)
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn probe_menu_cancel(&self, browser: BrowserId) -> Result<(), EngineError> {
        let client = self
            .lock()
            .browsers
            .get(&browser)
            .and_then(|e| e.client_state.clone())
            .ok_or(EngineError::Closed)?;
        let (id, binding, revision) = client.menu_probe.reply_scope(browser)?;
        self.post_menu_cancel(id, binding, revision)
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn menu_probe_cancel_work(&self, work: crate::menu_native::MenuWork) {
        work.cancel(&self.audit);
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn menu_probe_native_call(&self) {
        self.audit.record();
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn menu_probe_matches(&self, browser: BrowserId, native: &Browser) -> bool {
        let current = {
            let s = self.lock();
            s.browsers
                .get(&browser)
                .filter(|e| !e.cleanup_started && e.session.snapshot().state == SessionState::Alive)
                .and_then(|e| e.native.clone())
        };
        if let Some(current) = current {
            let mut current = current.as_ref().clone();
            self.audit.record();
            native.is_same(Some(&mut current)) != 0
        } else {
            false
        }
    }
    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn menu_probe_open_now(&self, browser: BrowserId) {
        let pair = {
            let s = self.lock();
            if s.draining {
                None
            } else {
                s.browsers
                    .get(&browser)
                    .filter(|e| {
                        !e.cleanup_started && e.session.snapshot().state == SessionState::Alive
                    })
                    .and_then(|e| Some((e.native.clone()?, e.client_state.clone()?)))
            }
        };
        let Some((native, client)) = pair else { return };
        if !client.menu_probe.start_input() {
            return;
        }
        let Some(host) = native.host() else {
            client.menu_probe.fail("native host unavailable");
            return;
        };
        self.audit.record();
        host.set_focus(1);
        let mut event = MouseEvent {
            x: 20,
            y: 20,
            modifiers: 0,
        };
        self.audit.record();
        host.send_mouse_move_event(Some(&event), 0);
        event.modifiers = cef_rs_core::keymap::EVENTFLAG_RIGHT_MOUSE_BUTTON;
        client.menu_probe.sent_mouse();
        self.audit.record();
        host.send_mouse_click_event(Some(&event), MouseButtonType::RIGHT, 0, 1);
        event.modifiers = 0;
        client.menu_probe.sent_mouse();
        self.audit.record();
        host.send_mouse_click_event(Some(&event), MouseButtonType::RIGHT, 1, 1);
    }
    /// Enable CEF spellchecking on the browser's own request context. A dictionary
    /// on disk is not enough: Chromium needs `browser.enable_spellchecking` plus
    /// `spellcheck.dictionaries` before it will offer 200..=204 suggestions.
    pub(in crate::registry) fn apply_spelling_preferences(&self, browser: BrowserId) {
        let mut detail = String::from("start");
        let native = {
            let s = self.lock();
            s.browsers
                .get(&browser)
                .filter(|e| {
                    !s.draining
                        && !e.cleanup_started
                        && e.session.snapshot().state == SessionState::Alive
                })
                .and_then(|e| e.native.clone())
        };
        let mut ok = false;
        if let Some(native) = native {
            detail = "no-host".into();
            self.audit.record();
            if let Some(host) = native.host() {
                detail = "no-context".into();
                self.audit.record();
                if let Some(context) = host.request_context() {
                    let enable_name = CefString::from("browser.enable_spellchecking");
                    let dicts_name = CefString::from("spellcheck.dictionaries");
                    self.audit.record();
                    let can_enable = context.can_set_preference(Some(&enable_name)) != 0;
                    self.audit.record();
                    let can_dicts = context.can_set_preference(Some(&dicts_name)) != 0;

                    let mut enable = match cef::value_create() {
                        Some(v) => v,
                        None => return,
                    };
                    enable.set_bool(1);
                    let mut error_enabled = WritableCefString::new();
                    let mut error_enabled_cef = error_enabled.as_mut_cef();
                    self.audit.record();
                    let enabled_ok = context.set_preference(
                        Some(&enable_name),
                        Some(&mut enable),
                        Some(&mut error_enabled_cef),
                    ) != 0;

                    let mut list = match cef::list_value_create() {
                        Some(v) => v,
                        None => return,
                    };
                    list.set_size(1);
                    list.set_string(0, Some(&CefString::from("en-US")));
                    let mut dictionaries = match cef::value_create() {
                        Some(v) => v,
                        None => return,
                    };
                    dictionaries.set_list(Some(&mut list));
                    let mut error_dictionaries = WritableCefString::new();
                    let mut error_dictionaries_cef = error_dictionaries.as_mut_cef();
                    self.audit.record();
                    let list_ok = context.set_preference(
                        Some(&dicts_name),
                        Some(&mut dictionaries),
                        Some(&mut error_dictionaries_cef),
                    ) != 0;

                    let mut list_read = String::from("absent");
                    self.audit.record();
                    if let Some(v) = context.preference(Some(&dicts_name))
                        && let Some(list) = v.list()
                    {
                        let count = list.size();
                        let mut langs = Vec::with_capacity(count.min(4));
                        for i in 0..count.min(4) {
                            let s = list.string(i);
                            if let Ok(lang) = crate::menu_model::read_userfree(&s, 32) {
                                langs.push(lang);
                            }
                        }
                        list_read = format!("size={count}[{}]", langs.join(","));
                    }
                    let mut readback = String::from("absent");
                    self.audit.record();
                    if let Some(v) = context.preference(Some(&enable_name)) {
                        readback = format!("{}", v.bool() != 0);
                    }
                    ok = enabled_ok && list_ok;
                    detail = format!(
                        "can_enable={can_enable} enabled={enabled_ok}({}) can_dicts={can_dicts} dictionaries={list_ok}({}) readback={readback} list={list_read}",
                        error_enabled.to_string_lossy(),
                        error_dictionaries.to_string_lossy()
                    );
                }
            }
        }
        if let Some(binding) = self.menu_bridge.get(browser) {
            binding.spelling.note_preferences(ok, &detail);
        }
    }
    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn menu_bridge_open_now(&self, browser: BrowserId, kind: u8) {
        let Some(binding) = self.menu_bridge.get(browser) else {
            return;
        };
        let native = {
            let s = self.lock();
            s.browsers
                .get(&browser)
                .filter(|e| {
                    !s.draining
                        && !e.cleanup_started
                        && e.session.snapshot().state == SessionState::Alive
                })
                .and_then(|e| e.native.clone())
        };
        let Some(native) = native else {
            binding.fail("fixture original Browser unavailable");
            return;
        };
        binding.fixture.store(kind, Ordering::Release);
        self.audit.record();
        let Some(host) = native.host() else {
            binding.fail("fixture original host unavailable");
            return;
        };
        self.audit.record();
        host.set_focus(1);
        let mut event = MouseEvent {
            x: 20,
            y: 20,
            modifiers: 0,
        };
        self.audit.record();
        host.send_mouse_move_event(Some(&event), 0);
        event.modifiers = cef_rs_core::keymap::EVENTFLAG_RIGHT_MOUSE_BUTTON;
        self.audit.record();
        host.send_mouse_click_event(Some(&event), MouseButtonType::RIGHT, 0, 1);
        event.modifiers = 0;
        self.audit.record();
        host.send_mouse_click_event(Some(&event), MouseButtonType::RIGHT, 1, 1);
    }
    /// Executed only from a CEF UI task; all native calls below stay here.
    /// Test-support-only stage marker for the managed DevTools open path. Normal
    /// builds compile this to nothing; it never changes admission or ordering.
    #[cfg(feature = "test-support")]
    pub(in crate::registry) fn aux_open_stage(stage: &str) {
        eprintln!("aux-open stage={stage}");
    }
    #[cfg(not(feature = "test-support"))]
    pub(in crate::registry) fn aux_open_stage(_stage: &str) {}
}
