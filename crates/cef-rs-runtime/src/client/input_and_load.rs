use super::*;

wrap_focus_handler! {
    pub(in crate::client) struct RuntimeFocusHandler {
        state: Arc<BrowserClientState>,
    }

    impl FocusHandler {
        fn on_take_focus(&self, _browser: Option<&mut Browser>, next: i32) {
            self.state
                .navigation_event(BrowserEvent::FocusTaken { next: next != 0 });
        }

        fn on_set_focus(&self, _browser: Option<&mut Browser>, source: FocusSource) -> i32 {
            if let Some(filter) = self.state.routing.focus_filter() {
                let mapped = if source == FocusSource::NAVIGATION {
                    FocusRequestSource::Navigation
                } else if source == FocusSource::SYSTEM {
                    FocusRequestSource::System
                } else {
                    FocusRequestSource::Unknown(source.get_raw())
                };
                return i32::from(filter(self.state.browser, mapped) == FocusDecision::Cancel);
            }
            // Allow focus to be set by default (matches CefSharp ClientAdapter::OnSetFocus).
            0
        }

        fn on_got_focus(&self, _browser: Option<&mut Browser>) {
            self.state.navigation_event(BrowserEvent::GotFocus);
        }
    }
}

pub(crate) fn map_cef_key_event(event: &KeyEvent) -> BrowserKeyEvent {
    let kind = if event.type_ == KeyEventType::RAWKEYDOWN {
        BrowserKeyEventKind::RawKeyDown
    } else if event.type_ == KeyEventType::KEYDOWN {
        BrowserKeyEventKind::KeyDown
    } else if event.type_ == KeyEventType::KEYUP {
        BrowserKeyEventKind::KeyUp
    } else if event.type_ == KeyEventType::CHAR {
        BrowserKeyEventKind::Char
    } else {
        BrowserKeyEventKind::Unknown(event.type_.get_raw())
    };
    BrowserKeyEvent {
        kind,
        windows_key_code: event.windows_key_code,
        native_key_code: event.native_key_code,
        modifiers: event.modifiers,
        is_system_key: event.is_system_key != 0,
        character: event.character,
        unmodified_character: event.unmodified_character,
    }
}

wrap_keyboard_handler! {
    pub(in crate::client) struct RuntimeKeyboardHandler {
        state: Arc<BrowserClientState>,
    }

    impl KeyboardHandler {
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut cef::sys::MSG>,
            is_keyboard_shortcut: Option<&mut i32>,
        ) -> i32 {
            let Some(event) = event else {
                return 0;
            };
            if (event.type_ == KeyEventType::RAWKEYDOWN || event.type_ == KeyEventType::KEYDOWN)
                && let Some(id) = self
                    .state
                    .options
                    .shortcut_filter
                    .match_key(event.windows_key_code, event.modifiers)
            {
                self.state
                    .navigation_event(BrowserEvent::HostShortcutTriggered { id });
                return 1;
            }
            if let Some(filter) = self.state.routing.pre_key_filter() {
                let mapped = map_cef_key_event(event);
                match filter(self.state.browser, &mapped) {
                    PreKeyDecision::Handled => return 1,
                    PreKeyDecision::PassAsShortcut => {
                        if let Some(flag) = is_keyboard_shortcut {
                            *flag = 1;
                        }
                        return 0;
                    }
                    PreKeyDecision::PassThrough => {}
                }
            }
            0
        }

        fn on_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut cef::sys::MSG>,
        ) -> ::std::os::raw::c_int {
            let (Some(event), Some(filter)) = (event, self.state.routing.key_event_filter())
            else {
                return 0;
            };
            let mapped = map_cef_key_event(event);
            i32::from(filter(self.state.browser, &mapped) == KeyEventDecision::Handled)
        }
    }
}

pub(in crate::client) fn frame_load_error(is_main_frame: bool, error: Errorcode) -> BrowserEvent {
    let code = error.get_raw();
    if error == Errorcode::ABORTED {
        BrowserEvent::LoadCancelled {
            is_main_frame,
            code,
        }
    } else {
        BrowserEvent::LoadFailed {
            is_main_frame,
            code,
        }
    }
}

wrap_load_handler! {
    pub(in crate::client) struct RuntimeLoadHandler {
        state: Arc<BrowserClientState>,
    }

    impl LoadHandler {
        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: ::std::os::raw::c_int,
            can_go_back: ::std::os::raw::c_int,
            can_go_forward: ::std::os::raw::c_int,
        ) {
            self.state.navigation_event(BrowserEvent::LoadingChanged {
                loading: is_loading != 0,
                can_go_back: can_go_back != 0,
                can_go_forward: can_go_forward != 0,
            });
        }

        fn on_load_start(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _transition_type: TransitionType,
        ) {
            if let Some(frame) = frame {
                let is_main = frame.is_main() != 0;
                if is_main
                    && self
                        .state
                        .is_post_bootstrap_url(&CefString::from(&frame.url()).to_string())
                {
                    return;
                }
                self.state.navigation_event(BrowserEvent::LoadStarted {
                    is_main_frame: is_main,
                });
            }
        }

        fn on_load_end(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            http_status_code: ::std::os::raw::c_int,
        ) {
            if let Some(frame) = frame {
                let is_main = frame.is_main() != 0;
                let frame_url = CefString::from(&frame.url()).to_string();
                if is_main
                    && let Some(pending) = self.state.take_ready_pending_post(&frame_url)
                    && frame.is_valid() != 0
                {
                    if let Ok(mut req) = BrowserClientState::build_post_cef_request(
                        &pending.url,
                        &pending.post_data,
                        pending.content_type.as_deref(),
                    ) {
                        self.state.audit_native();
                        frame.load_request(Some(&mut req));
                    }
                    return;
                }
                self.state.navigation_observation(BrowserEvent::LoadFinished {
                    is_main_frame: is_main,
                    http_status_code,
                }, Some(frame_url));
            }
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            _error_text: Option<&CefString>,
            failed_url: Option<&CefString>,
        ) {
            if let Some(frame) = frame {
                let is_main = frame.is_main() != 0;
                let url_opt = failed_url.map(ToString::to_string);
                if is_main && url_opt.as_deref().is_some_and(|u| self.state.is_post_bootstrap_url(u)) {
                    self.state.clear_pending_post();
                }
                self.state.navigation_observation(
                    frame_load_error(is_main, error_code),
                    url_opt,
                );
            }
        }
    }
}
