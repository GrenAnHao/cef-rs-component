use super::*;

/// Seconds between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01).
const WINDOWS_TO_UNIX_EPOCH_SECS: i64 = 11_644_473_600;

fn cef_basetime_to_unix_secs(bt: Basetime) -> Option<i64> {
    if bt.val <= 0 {
        return None;
    }
    let secs_since_1601 = bt.val / 1_000_000;
    Some(secs_since_1601 - WINDOWS_TO_UNIX_EPOCH_SECS)
}

fn extract_ssl_cert_details(
    ssl_info: Option<&mut Sslinfo>,
) -> (String, String, String, Option<i64>, Option<i64>, bool) {
    let Some(cert) = ssl_info.and_then(|info| info.x509_certificate()) else {
        return (
            String::new(),
            String::new(),
            String::new(),
            None,
            None,
            false,
        );
    };
    let subject = cert
        .subject()
        .map(|p| truncate_utf8_bytes(&CefString::from(&p.display_name()).to_string(), 256))
        .unwrap_or_default();
    let issuer = cert
        .issuer()
        .map(|p| truncate_utf8_bytes(&CefString::from(&p.display_name()).to_string(), 256))
        .unwrap_or_default();
    let valid_start = cef_basetime_to_unix_secs(cert.valid_start());
    let valid_expiry = cef_basetime_to_unix_secs(cert.valid_expiry());
    let mut sha256_hex = String::new();
    if let Some(der) = cert.derencoded() {
        let len = der.size().min(64 * 1024);
        if len > 0 {
            let mut buf = vec![0u8; len];
            let copied = der.data(Some(&mut buf), 0).min(len);
            if copied > 0 {
                use sha2::Digest;
                let digest = sha2::Sha256::digest(&buf[..copied]);
                sha256_hex.reserve(digest.len() * 2);
                for b in digest {
                    use std::fmt::Write;
                    let _ = write!(&mut sha256_hex, "{b:02x}");
                }
            }
        }
    }
    let is_self_signed = !subject.is_empty() && subject == issuer;
    (
        subject,
        issuer,
        sha256_hex,
        valid_start,
        valid_expiry,
        is_self_signed,
    )
}

wrap_request_handler! {
    pub(in crate::client) struct RuntimeRequestHandler {
        state: Arc<BrowserClientState>,
    }

    impl RequestHandler {
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            user_gesture: ::std::os::raw::c_int,
            is_redirect: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let Some(frame) = frame else { self.state.deny(PolicyAction::Navigation); return 1; };
            let Some(request) = request else { self.state.deny(PolicyAction::Navigation); return 1; };
            let url = CefString::from(&request.url()).to_string();
            let main = frame.is_main() != 0;
            if !self.state.allows_navigation(&url, main) {
                self.state.deny_disallowed_url(&url);
                return 1;
            }
            if main && self.state.is_post_bootstrap_url(&url) {
                return 0;
            }
            if let Some(filter) = self.state.routing.navigation_filter() {
                let req = NavigationRequest {
                    browser: self.state.browser,
                    url: url.clone(),
                    method: CefString::from(&request.method()).to_string(),
                    is_main_frame: main,
                    is_redirect: is_redirect != 0,
                    user_gesture: user_gesture != 0,
                    transition_type: request.transition_type().get_raw() as u32,
                };
                if filter(&req) == NavigationDecision::Cancel {
                    return 1;
                }
            }
            self.state.navigation_observation(BrowserEvent::NavigationRequested {
                is_main_frame: main,
                is_redirect: is_redirect != 0,
            }, Some(url));
            0
        }

        fn on_open_urlfrom_tab(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            target_url: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            user_gesture: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let url = target_url.map(ToString::to_string).unwrap_or_default();
            let policy_allowed = self.state.allows_popup_target(&url);
            let request = PopupRequest {
                browser: self.state.browser,
                target_url: url.clone(),
                target_frame_name: String::new(),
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
                PopupDecision::NavigateCurrentTab
                | PopupDecision::AllowNativePopup { .. } => {
                    if !policy_allowed {
                        self.state.deny_disallowed_url(&url);
                        1
                    } else {
                        0
                    }
                }
            }
        }

        fn resource_request_handler(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>,
            _request: Option<&mut Request>, is_navigation: ::std::os::raw::c_int,
            _is_download: ::std::os::raw::c_int, _request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut ::std::os::raw::c_int>) -> Option<ResourceRequestHandler> {
            let main = frame.is_some_and(|frame| frame.is_main() != 0);
            Some(crate::resource_policy::browser_handler(self.state.clone(), is_navigation != 0 && main))
        }

        fn auth_credentials(
            &self,
            _browser: Option<&mut Browser>,
            origin_url: Option<&CefString>,
            is_proxy: ::std::os::raw::c_int,
            host: Option<&CefString>,
            port: ::std::os::raw::c_int,
            realm: Option<&CefString>,
            scheme: Option<&CefString>,
            callback: Option<&mut AuthCallback>,
        ) -> ::std::os::raw::c_int {
            if let Some(svc) = self.state.effective_host_capabilities().auth {
                let (Some(registry), Some(callback)) = (self.state.registry.upgrade(), callback)
                else {
                    return 0;
                };
                let _guard = registry.host_requests.enter_callback();
                match registry
                    .host_requests
                    .register_auth(self.state.browser, callback.clone())
                {
                    Ok(id) => {
                        svc.on_auth_credentials(cef_rs_core::host_capabilities::AuthRequest {
                            id,
                            origin_url: origin_url.map(ToString::to_string).unwrap_or_default(),
                            is_proxy: is_proxy != 0,
                            host: host.map(ToString::to_string).unwrap_or_default(),
                            port,
                            realm: realm.map(ToString::to_string).unwrap_or_default(),
                            scheme: scheme.map(ToString::to_string).unwrap_or_default(),
                        });
                        1
                    }
                    Err((cb, _)) => {
                        drop(cb);
                        0
                    }
                }
            } else {
                self.state.deny(PolicyAction::Authentication);
                0
            }
        }

        fn on_render_view_ready(&self,_browser:Option<&mut Browser>){
            if let Some(registry)=self.state.registry.upgrade(){registry.renderer_event(self.state.browser,BrowserEvent::RenderViewReady);}
        }
        fn on_render_process_unresponsive(&self,_browser:Option<&mut Browser>,_callback:Option<&mut UnresponsiveProcessCallback>)->i32{
            if let Some(registry)=self.state.registry.upgrade(){registry.renderer_event(self.state.browser,BrowserEvent::Unresponsive);}
            // Fixed SDK explicitly supports true without executing callback:
            // keep waiting, no default Chrome modal, no automatic termination.
            1
        }
        fn on_render_process_responsive(&self,_browser:Option<&mut Browser>){
            if let Some(registry)=self.state.registry.upgrade(){registry.renderer_event(self.state.browser,BrowserEvent::Responsive);}
        }
        fn on_render_process_terminated(&self,_browser:Option<&mut Browser>,status:TerminationStatus,error_code:i32,error_string:Option<&CefString>){
            self.state.clear_pending_post();
            let reason = error_string.map(ToString::to_string).unwrap_or_default();
            if let Some(registry)=self.state.registry.upgrade(){
                registry.record_diagnostic(cef_rs_core::ports::DiagnosticEvent::new(
                    Some(self.state.browser),
                    cef_rs_core::ports::DiagnosticLevel::Error,
                    cef_rs_core::ports::DiagnosticKind::Renderer,
                    Some(error_code),
                    format!(
                        "renderer terminated status={} code={} (0x{:08X}) reason={}",
                        status.get_raw(),
                        error_code,
                        error_code as u32,
                        reason
                    ),
                ));
                registry.renderer_event(self.state.browser,BrowserEvent::RendererTerminated{native_status:status.get_raw(),code:Some(error_code)});
            }
        }

        fn on_certificate_error(
            &self,
            _browser: Option<&mut Browser>,
            cert_error: Errorcode,
            request_url: Option<&CefString>,
            ssl_info: Option<&mut Sslinfo>,
            callback: Option<&mut Callback>,
        ) -> ::std::os::raw::c_int {
            if let Some(svc) = self.state.effective_host_capabilities().certificate {
                let (Some(registry), Some(callback)) = (self.state.registry.upgrade(), callback)
                else {
                    return 0;
                };
                let (
                    cert_subject,
                    cert_issuer,
                    cert_sha256_hex,
                    cert_valid_start_unix,
                    cert_valid_expiry_unix,
                    is_self_signed,
                ) = extract_ssl_cert_details(ssl_info);
                let _guard = registry.host_requests.enter_callback();
                match registry.host_requests.register_certificate(
                    self.state.browser,
                    crate::host_requests::CertificateReply::Server(callback.clone()),
                ) {
                    Ok(id) => {
                        svc.on_certificate_error(
                            cef_rs_core::host_capabilities::CertificateErrorRequest {
                                id,
                                cert_error: cert_error.get_raw(),
                                request_url: request_url.map(ToString::to_string).unwrap_or_default(),
                                cert_subject,
                                cert_issuer,
                                cert_sha256_hex,
                                cert_valid_start_unix,
                                cert_valid_expiry_unix,
                                is_self_signed,
                            },
                        );
                        1
                    }
                    Err((reply, _)) => {
                        if let crate::host_requests::CertificateReply::Server(cb) = reply {
                            drop(cb);
                        }
                        0
                    }
                }
            } else {
                self.state.deny(PolicyAction::Certificate);
                0
            }
        }

        fn on_document_available_in_main_frame(&self, _browser: Option<&mut Browser>) {
            if self.state.wants_extended_event(EXT_EVENT_DOCUMENT_AVAILABLE) {
                self.state
                    .navigation_event(BrowserEvent::DocumentAvailableInMainFrame);
            }
        }

        fn on_select_client_certificate(
            &self,
            _browser: Option<&mut Browser>,
            is_proxy: ::std::os::raw::c_int,
            host: Option<&CefString>,
            port: ::std::os::raw::c_int,
            certificates: Option<&[Option<X509Certificate>]>,
            callback: Option<&mut SelectClientCertificateCallback>,
        ) -> ::std::os::raw::c_int {
            if let Some(svc) = self.state.effective_host_capabilities().certificate {
                let Some(registry) = self.state.registry.upgrade() else {
                    if let Some(callback) = callback {
                        self.state.audit_native();
                        callback.select(None);
                    }
                    return 1;
                };
                let Some(callback) = callback else {
                    return 1;
                };
                let _guard = registry.host_requests.enter_callback();
                let mut owned_certs = Vec::new();
                let mut infos = Vec::new();
                for cert in certificates.unwrap_or(&[]).iter().flatten() {
                    let subject = cert
                        .subject()
                        .map(|p| CefString::from(&p.display_name()).to_string())
                        .unwrap_or_default();
                    let issuer = cert
                        .issuer()
                        .map(|p| CefString::from(&p.display_name()).to_string())
                        .unwrap_or_default();
                    infos.push(cef_rs_core::host_capabilities::ClientCertificateInfo {
                        index: owned_certs.len(),
                        subject,
                        issuer,
                    });
                    owned_certs.push(cert.clone());
                }
                match registry.host_requests.register_certificate(
                    self.state.browser,
                    crate::host_requests::CertificateReply::Client {
                        callback: callback.clone(),
                        certs: owned_certs,
                    },
                ) {
                    Ok(id) => {
                        svc.on_select_client_certificate(
                            cef_rs_core::host_capabilities::ClientCertificateRequest {
                                id,
                                is_proxy: is_proxy != 0,
                                host: host.map(ToString::to_string).unwrap_or_default(),
                                port,
                                certificates: infos,
                            },
                        );
                    }
                    Err((reply, _)) => {
                        if let crate::host_requests::CertificateReply::Client { callback, certs } =
                            reply
                        {
                            self.state.audit_native();
                            callback.select(None);
                            drop(certs);
                        }
                    }
                }
                1
            } else {
                self.state.deny(PolicyAction::ClientCertificate);
                if let Some(callback) = callback {
                    self.state.audit_native();
                    callback.select(None);
                }
                // Continue without a client certificate; this is not a claim that
                // every server will reject the resulting TLS connection.
                1
            }
        }
    }
}

pub(crate) fn context_resource_handler(policy: Arc<NativePolicy>) -> ResourceRequestHandler {
    crate::resource_policy::context_handler(policy)
}

// Managed print entry point: deny until a host-owned provider can supply a
// real printer, a confirmed job and positive result evidence. Returning 0 from
// the dialog/job callbacks cancels; CEF never falls back to a system dialog.
wrap_print_handler! {
    pub(in crate::client) struct HostPrintHandler {
        state: Arc<BrowserClientState>,
    }
    impl PrintHandler {
        fn on_print_dialog(
            &self,
            _browser: Option<&mut cef::Browser>,
            _has_selection: i32,
            callback: Option<&mut cef::PrintDialogCallback>,
        ) -> i32 {
            // 1 = handled asynchronously; the host must resolve it. Never let
            // CEF fall back to a system dialog when the handoff is refused.
            let stored = crate::print_provider::store(self.state.browser, callback);
            #[cfg(feature = "test-support")]
            eprintln!("print-handler dialog stored={stored}");
            if stored { 1 } else { 0 }
        }
        fn on_print_job(
            &self,
            _browser: Option<&mut cef::Browser>,
            document_name: Option<&cef::CefString>,
            _pdf_file_path: Option<&cef::CefString>,
            callback: Option<&mut cef::PrintJobCallback>,
        ) -> i32 {
            let document = document_name.map(|n| n.to_string()).unwrap_or_default();
            let epoch = self
                .state
                .registry
                .upgrade()
                .and_then(|registry| registry.document_epoch(self.state.browser))
                .unwrap_or_default();
            let job = crate::print_provider::take_job(self.state.browser, &document, epoch);
            #[cfg(feature = "test-support")]
            eprintln!("print-handler job document={document:?} epoch={epoch} matched={}", job.is_some());
            if job.is_some() {
                crate::print_provider::continue_job(callback);
                1
            } else {
                0
            }
        }
    }
}

// Explicit passthrough `CefContextMenuHandler` used when the host has not bound
// a custom menu bridge. Leaves CEF's default menu model intact and returns `0`
// (`false`) from `run_context_menu` and `on_context_menu_command` so CEF
// renders and executes its native OS/Views context menu directly.
#[cfg(any(test, not(feature = "test-support")))]
wrap_context_menu_handler! {
    pub(crate) struct NativeContextMenuHandler {
        state: Arc<BrowserClientState>,
    }
    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            _model: Option<&mut cef::MenuModel>,
        ) {
            // Do not call `model.clear()`: keep CEF's default menu items intact.
        }

        fn run_context_menu(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            _model: Option<&mut cef::MenuModel>,
            _callback: Option<&mut RunContextMenuCallback>,
        ) -> ::std::os::raw::c_int {
            self.state.native_context_menu.mark_opened();
            0
        }

        fn on_context_menu_command(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            _command_id: ::std::os::raw::c_int,
            _event_flags: EventFlags,
        ) -> ::std::os::raw::c_int {
            0
        }

        fn on_context_menu_dismissed(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
        ) {
            self.state.native_context_menu.mark_dismissed();
        }
    }
}
