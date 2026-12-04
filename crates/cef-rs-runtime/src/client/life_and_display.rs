use super::*;

wrap_life_span_handler! {
    pub(in crate::client) struct RuntimeLifeSpanHandler {
        state: Arc<BrowserClientState>,
    }

    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            popup_id: ::std::os::raw::c_int,
            target_url: Option<&CefString>,
            target_frame_name: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            user_gesture: ::std::os::raw::c_int,
            popup_features: Option<&PopupFeatures>,
            window_info: Option<&mut WindowInfo>,
            client: Option<&mut Option<Client>>,
            settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            let url = target_url.map(ToString::to_string).unwrap_or_default();
            let frame_name = target_frame_name
                .map(ToString::to_string)
                .unwrap_or_default();
            let policy_allowed = self.state.allows_popup_target(&url);
            let request = PopupRequest {
                browser: self.state.browser,
                target_url: url.clone(),
                target_frame_name: frame_name.clone(),
                disposition: map_window_disposition(target_disposition),
                user_gesture: user_gesture != 0,
                policy_allowed,
            };
            let (decision, record_policy_deny) = self.state.resolve_popup_decision(request);
            match decision {
                PopupDecision::Cancel => {
                    if record_policy_deny {
                        self.state.deny(PolicyAction::Popup);
                    }
                    1
                }
                PopupDecision::NavigateCurrentTab => {
                    if !policy_allowed {
                        self.state.deny_disallowed_url(&url);
                    } else if let Some(registry) = self.state.registry.upgrade() {
                        registry.post_navigate_main_frame(self.state.browser, url);
                    }
                    1
                }
                PopupDecision::AllowNativePopup {
                    no_javascript_access: disable_js,
                } => {
                    if !policy_allowed {
                        self.state.deny_disallowed_url(&url);
                        return 1;
                    }
                    let (Some(registry), Some(win_info), Some(client_slot)) =
                        (self.state.registry.upgrade(), window_info, client)
                    else {
                        return 1;
                    };
                    let title = if !frame_name.is_empty() && !frame_name.starts_with('_') {
                        frame_name.as_str()
                    } else if !url.trim().is_empty() {
                        url.as_str()
                    } else {
                        "CEF-RS Popup"
                    };
                    let Ok(popup_client) = registry.open_managed_popup_client(
                        self.state.browser,
                        popup_id,
                        self.state.policy.clone(),
                    ) else {
                        return 1;
                    };
                    *win_info =
                        crate::popup_window::build_popup_window_info(popup_features, title);
                    if let Some(s) = settings {
                        s.windowless_frame_rate = 0;
                        if s.background_color == 0 {
                            s.background_color = 0xFFFF_FFFF;
                        }
                    }
                    if disable_js
                        && let Some(no_js) = no_javascript_access
                    {
                        *no_js = 1;
                    }
                    *client_slot = Some(popup_client);
                    0
                }
            }
        }

        fn on_before_popup_aborted(
            &self,
            _browser: Option<&mut Browser>,
            popup_id: ::std::os::raw::c_int,
        ) {
            if let Some(registry) = self.state.registry.upgrade() {
                registry
                    .popups
                    .mark_aborted_by_popup_id(self.state.browser, popup_id);
            }
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            let Some(browser) = browser else { return };
            // Clone adds a CEF reference; the registry keeps it until
            // OnBeforeClose. The callback-scoped wrapper is not stored.
            let native = browser.clone();
            if let Some(registry) = self.state.registry.upgrade() {
                registry.after_created(self.state.browser, native);
            }
        }

        fn do_close(&self, browser: Option<&mut Browser>) -> ::std::os::raw::c_int {
            if self.state.options.surface_mode.is_native_child_hwnd() {
                let hwnd = browser
                    .and_then(|b| b.host())
                    .and_then(|host| crate::native_hwnd::hwnd_from_cef(host.window_handle()));
                if let Some(registry) = self.state.registry.upgrade()
                    && registry.schedule_native_child_destroy(self.state.browser, hwnd)
                {
                    return 1;
                }
            }
            // Windowless rendering (and fallback when child HWND is already gone):
            // returning false lets CEF proceed with teardown immediately.
            0
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            let _ = browser;
            self.state.active.store(false, Ordering::Release);
            self.state.clear_data_approvals();
            if let Some(registry) = self.state.registry.upgrade() {
                registry.before_close(self.state.browser);
            }
        }
    }
}

pub(crate) fn map_window_disposition(
    disposition: WindowOpenDisposition,
) -> cef_rs_core::host_capabilities::PopupDisposition {
    use cef_rs_core::host_capabilities::PopupDisposition;
    match disposition {
        WindowOpenDisposition::CURRENT_TAB => PopupDisposition::CurrentTab,
        WindowOpenDisposition::SINGLETON_TAB => PopupDisposition::SingletonTab,
        WindowOpenDisposition::NEW_FOREGROUND_TAB => PopupDisposition::NewForegroundTab,
        WindowOpenDisposition::NEW_BACKGROUND_TAB => PopupDisposition::NewBackgroundTab,
        WindowOpenDisposition::NEW_POPUP => PopupDisposition::NewPopup,
        WindowOpenDisposition::NEW_WINDOW => PopupDisposition::NewWindow,
        WindowOpenDisposition::SAVE_TO_DISK => PopupDisposition::SaveToDisk,
        WindowOpenDisposition::OFF_THE_RECORD => PopupDisposition::OffTheRecord,
        WindowOpenDisposition::IGNORE_ACTION => PopupDisposition::IgnoreAction,
        other => PopupDisposition::Unknown(other.get_raw()),
    }
}

pub(crate) fn map_cef_cursor(type_: CursorType) -> BrowserCursor {
    match type_ {
        CursorType::POINTER => BrowserCursor::Arrow,
        CursorType::IBEAM => BrowserCursor::IBeam,
        CursorType::CROSS => BrowserCursor::Crosshair,
        CursorType::GRABBING => BrowserCursor::ClosedHand,
        CursorType::GRAB => BrowserCursor::OpenHand,
        CursorType::HAND => BrowserCursor::PointingHand,
        CursorType::WESTRESIZE => BrowserCursor::ResizeLeft,
        CursorType::EASTRESIZE => BrowserCursor::ResizeRight,
        CursorType::EASTWESTRESIZE => BrowserCursor::ResizeLeftRight,
        CursorType::NORTHRESIZE => BrowserCursor::ResizeUp,
        CursorType::SOUTHRESIZE => BrowserCursor::ResizeDown,
        CursorType::NORTHSOUTHRESIZE => BrowserCursor::ResizeUpDown,
        CursorType::NORTHWESTRESIZE
        | CursorType::SOUTHEASTRESIZE
        | CursorType::NORTHWESTSOUTHEASTRESIZE => BrowserCursor::ResizeUpLeftDownRight,
        CursorType::NORTHEASTRESIZE
        | CursorType::SOUTHWESTRESIZE
        | CursorType::NORTHEASTSOUTHWESTRESIZE => BrowserCursor::ResizeUpRightDownLeft,
        CursorType::COLUMNRESIZE => BrowserCursor::ResizeColumn,
        CursorType::ROWRESIZE => BrowserCursor::ResizeRow,
        CursorType::VERTICALTEXT => BrowserCursor::IBeamVertical,
        CursorType::NOTALLOWED | CursorType::NODROP | CursorType::DND_NONE => {
            BrowserCursor::OperationNotAllowed
        }
        CursorType::ALIAS | CursorType::DND_LINK => BrowserCursor::DragLink,
        CursorType::COPY | CursorType::DND_COPY => BrowserCursor::DragCopy,
        CursorType::CONTEXTMENU => BrowserCursor::ContextualMenu,
        CursorType::CUSTOM => BrowserCursor::CustomUnsupported,
        _ => BrowserCursor::Arrow,
    }
}

pub(crate) fn map_log_severity(level: LogSeverity) -> ConsoleSeverity {
    match level {
        LogSeverity::VERBOSE => ConsoleSeverity::Verbose,
        LogSeverity::INFO => ConsoleSeverity::Info,
        LogSeverity::WARNING => ConsoleSeverity::Warning,
        LogSeverity::ERROR => ConsoleSeverity::Error,
        LogSeverity::FATAL => ConsoleSeverity::Fatal,
        _ => ConsoleSeverity::Default,
    }
}

pub(crate) fn read_cef_string_list(
    list: &mut CefStringList,
    max_items: usize,
    max_item_bytes: usize,
) -> Vec<String> {
    let raw: *mut cef::sys::_cef_string_list_t = list.into();
    if raw.is_null() || max_items == 0 {
        return Vec::new();
    }
    let count = unsafe { cef::sys::cef_string_list_size(raw) }.min(max_items);
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        let mut writable = WritableCefString::new();
        let ok = unsafe { cef::sys::cef_string_list_value(raw, index, writable.as_mut_raw()) };
        if ok != 0 {
            out.push(truncate_utf8_bytes(
                &writable.to_string_lossy(),
                max_item_bytes,
            ));
        }
    }
    out
}

wrap_display_handler! {
    pub(in crate::client) struct RuntimeDisplayHandler {
        state: Arc<BrowserClientState>,
    }

    impl DisplayHandler {
        fn on_address_change(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            url: Option<&CefString>,
        ) {
            if frame.is_some_and(|frame| frame.is_main() != 0)
                && let Some(url) = url
            {
                let url_str = url.to_string();
                if !self.state.is_post_bootstrap_url(&url_str) {
                    self.state
                        .navigation_event(BrowserEvent::AddressChanged(url_str));
                }
            }
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            if let Some(title) = title {
                self.state.navigation_event(BrowserEvent::TitleChanged(title.to_string()));
            }
        }

        fn on_favicon_urlchange(
            &self,
            _browser: Option<&mut Browser>,
            icon_urls: Option<&mut CefStringList>,
        ) {
            let urls = icon_urls
                .map(|list| read_cef_string_list(list, 8, 512))
                .unwrap_or_default();
            self.state
                .navigation_event(BrowserEvent::FaviconUrlsChanged(urls));
        }

        fn on_fullscreen_mode_change(&self, _browser: Option<&mut Browser>, fullscreen: i32) {
            self.state
                .navigation_event(BrowserEvent::FullscreenModeChanged(fullscreen != 0));
        }

        fn on_tooltip(&self, _browser: Option<&mut Browser>, text: Option<&mut CefString>) -> i32 {
            let wants_event = self.state.wants_extended_event(EXT_EVENT_TOOLTIP);
            if !self.state.options.enable_tooltip_events && !wants_event {
                return 0;
            }
            let raw = text.map(|t| t.to_string()).unwrap_or_default();
            let bounded = truncate_utf8_bytes(&raw, 512);
            let changed = {
                let mut last = self
                    .state
                    .last_tooltip
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if *last == bounded {
                    false
                } else {
                    *last = bounded.clone();
                    true
                }
            };
            if changed {
                self.state
                    .navigation_event(BrowserEvent::TooltipChanged(bounded));
            }
            i32::from(self.state.options.enable_tooltip_events)
        }

        fn on_status_message(&self, _browser: Option<&mut Browser>, value: Option<&CefString>) {
            let raw = value.map(ToString::to_string).unwrap_or_default();
            let bounded = truncate_utf8_bytes(&raw, 512);
            let changed = {
                let mut last = self
                    .state
                    .last_status
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if *last == bounded {
                    false
                } else {
                    *last = bounded.clone();
                    true
                }
            };
            if changed {
                self.state
                    .navigation_event(BrowserEvent::StatusMessageChanged(bounded));
            }
        }

        fn on_loading_progress_change(&self, _browser: Option<&mut Browser>, progress: f64) {
            self.state
                .navigation_event(BrowserEvent::LoadingProgressChanged(progress_to_per_mille(
                    progress,
                )));
        }

        fn on_auto_resize(
            &self,
            _browser: Option<&mut Browser>,
            new_size: Option<&Size>,
        ) -> ::std::os::raw::c_int {
            if !self.state.wants_extended_event(EXT_EVENT_AUTO_RESIZE) {
                return 0;
            }
            let Some(size) = new_size else {
                return 0;
            };
            self.state.navigation_event(BrowserEvent::AutoResized {
                width: size.width,
                height: size.height,
            });
            1
        }

        fn on_media_access_change(
            &self,
            _browser: Option<&mut Browser>,
            has_video_access: ::std::os::raw::c_int,
            has_audio_access: ::std::os::raw::c_int,
        ) {
            if !self.state.wants_extended_event(EXT_EVENT_MEDIA_ACCESS) {
                return;
            }
            self.state
                .navigation_event(BrowserEvent::MediaAccessChanged {
                    has_video: has_video_access != 0,
                    has_audio: has_audio_access != 0,
                });
        }

        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            cursor: cef::sys::HCURSOR,
            type_: CursorType,
            custom_cursor_info: Option<&CursorInfo>,
        ) -> i32 {
            let mapped = map_cef_cursor(type_);
            let changed = {
                let mut current = self
                    .state
                    .cursor
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if *current == mapped {
                    false
                } else {
                    *current = mapped;
                    true
                }
            };
            let native = crate::cursor_win::resolve_cef_cursor(cursor, type_, custom_cursor_info);
            let native_changed = self.state.cursor_slot.set(native);
            if changed {
                self.state
                    .navigation_event(BrowserEvent::CursorChanged(mapped));
            } else if native_changed {
                let _ = self.state.ui.wake();
            }
            // In windowed child HWND mode, return 0 so Chromium/Win32 updates the native child cursor.
            i32::from(!self.state.options.surface_mode.is_native_child_hwnd())
        }

        fn on_console_message(
            &self,
            _browser: Option<&mut Browser>,
            level: LogSeverity,
            message: Option<&CefString>,
            _source: Option<&CefString>,
            line: i32,
        ) -> i32 {
            let emit_event = self.state.options.console_policy.enabled
                || self.state.wants_extended_event(EXT_EVENT_CONSOLE);
            let raw_msg = if emit_event || cfg!(feature = "test-support") {
                message.map(ToString::to_string)
            } else {
                None
            };
            if emit_event {
                let max_bytes = if self.state.options.console_policy.enabled {
                    self.state.options.console_policy.max_message_bytes
                } else {
                    DEFAULT_CONSOLE_MESSAGE_BYTES
                };
                let bounded = truncate_utf8_bytes(raw_msg.as_deref().unwrap_or_default(), max_bytes);
                self.state.navigation_event(BrowserEvent::ConsoleMessage {
                    severity: map_log_severity(level),
                    message: bounded,
                    line,
                });
            }
            #[cfg(feature = "test-support")]
            {
                // Bounded diagnostic categories only: never log page source,
                // message text, data URI, URL/query, or native pointers.
                let text = raw_msg.unwrap_or_default().to_ascii_lowercase();
                let mut bits = 0u64;
                for (index, needle) in [
                    "syntaxerror",
                    "cors",
                    "local network",
                    "address space",
                    "mixed content",
                    "blocked_by_client",
                    "notallowed",
                    "failed to fetch",
                ]
                .iter()
                .enumerate()
                {
                    if text.contains(needle) {
                        bits |= 1 << (index + 1);
                    }
                }
                if bits == 0 {
                    bits = 1;
                }
                let previous = self
                    .state
                    .probe_console_kinds
                    .fetch_or(bits, Ordering::Relaxed);
                if bits & !previous != 0 {
                    eprintln!(
                        "probe-console runtime={} browser={} category_bits={}",
                        self.state.browser.runtime().value(),
                        self.state.browser.local(),
                        bits
                    );
                }
                return 1;
            }
            #[cfg(not(feature = "test-support"))]
            {
                i32::from(self.state.options.console_policy.enabled)
            }
        }
    }
}
