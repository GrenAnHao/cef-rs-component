use super::*;

impl Runtime {
    pub fn start(mut config: RuntimeConfig, services: RuntimeServices) -> Result<Self, StartError> {
        if !config.root_cache_path.is_absolute() || config.root_cache_path.as_os_str().is_empty() {
            return Err(StartError::InvalidRootCachePath(
                config.root_cache_path.clone(),
            ));
        }
        // Reject the real arguments before ANY CEF bootstrap call. Single
        // process mode would force every profile onto the first request
        // context, so the isolation guarantee cannot be claimed.
        if contains_single_process_switch(std::env::args_os().skip(1)) {
            return Err(StartError::SingleProcessUnsupported);
        }
        if contains_storage_override_switch(std::env::args_os().skip(1)) {
            return Err(StartError::ConflictingStorageSwitch);
        }
        if contains_policy_override_switch(std::env::args_os().skip(1)) {
            return Err(StartError::ConflictingPolicySwitch);
        }
        config
            .settings
            .validate()
            .map_err(StartError::InvalidSettings)?;
        let compiled_policy = Arc::new(
            CompiledPolicy::compile_with_custom_schemes(
                &config.content_policy,
                &config.settings.custom_schemes,
            )
            .map_err(StartError::InvalidContentPolicy)?,
        );
        if config.files.helper_executable.as_os_str().is_empty() {
            return Err(StartError::Deployment(DeploymentError::EmptyHelperPath));
        }
        let host = std::env::current_exe()
            .map_err(|error| StartError::HostExecutableUnavailable(error.to_string()))?;
        // Preflight file validation is pure I/O and may run before the lease.
        let validated =
            deployment::validate_files(&config.files, &host).map_err(StartError::Deployment)?;

        // The process token must be acquired before ANY CEF bootstrap call.
        // `cef_version_info`/`api_hash`/thread helpers already touch libcef; if a
        // previous initialize returned false or a shutdown completed, a second
        // `start` must be rejected here without entering CEF at all.
        let lease = ProcessLease::acquire()?;
        // Validate storage and take the cooperative root lease before any CEF
        // call. Pre-initialize failures release both guards by ordinary RAII.
        let mut root_lease =
            RootLease::acquire(&config.root_cache_path).map_err(StartError::StoragePath)?;
        let root_cache = root_lease.root().to_path_buf();
        if let ProfileStorage::Persistent { directory } = &config.default_profile {
            // A missing directory cannot name the already-created runtime root.
            // Refuse it without creating an unrelated directory outside root.
            if !directory.is_dir() {
                return Err(StartError::InvalidDefaultProfile(
                    "default persistent directory must name the runtime root".into(),
                ));
            }
            let directory = prepare_directory(directory).map_err(StartError::StoragePath)?;
            if !paths_equal(&directory, &root_cache) {
                return Err(StartError::InvalidDefaultProfile(
                    "default persistent directory must equal the real runtime root".into(),
                ));
            }
            config.default_profile = ProfileStorage::Persistent {
                directory: root_cache.clone(),
            };
        }
        config.root_cache_path = root_cache.clone();
        crate::subprocess::check_loaded_cef()
            .map_err(|error| StartError::CefDllMismatch(error.to_string()))?;

        // This cef-rs revision requires the API hash before any other CEF call.
        // Thread identity is OS-backed, so diagnostics need no libcef entry.
        if api_hash(sys::CEF_API_VERSION_LAST, 0).is_null() {
            return Err(StartError::ApiHashUnavailable);
        }
        let main_thread_id = current_thread_id();

        let generation = RuntimeGeneration::new(1);
        let audit = NativeAudit::new();
        let registry = UiRegistry::new(
            generation,
            services.events.clone(),
            services.frames.clone(),
            services.ui.clone(),
            audit.clone(),
        );
        registry.set_windowless_rendering_enabled(config.settings.windowless_rendering_enabled);
        registry.set_target_adapter_luid(config.settings.target_adapter_luid());
        let policy = NativePolicy::new(compiled_policy, Arc::downgrade(&registry));
        policy.add_forbidden_root(root_cache.clone());
        if let ProfileStorage::Persistent { directory } = &config.default_profile {
            policy.add_forbidden_root(directory.clone());
        }
        registry.attach_policy(policy.clone());
        let executor = Executor::new(generation, &registry, audit.clone());
        registry.attach_executor(&executor);
        let startup = StartupEndpoint::new(services.ui.clone());
        let profiles = ProfileManager::new(
            generation,
            config.default_profile.clone(),
            services.ui.clone(),
            audit.clone(),
            Some(ProfilePaths::new(root_cache.clone())),
        );
        profiles.attach_policy(policy.clone());
        let startup_scheme_bindings: Vec<cef_rs_core::custom_schemes::ProfileSchemeBinding> =
            config
                .settings
                .custom_schemes
                .iter()
                .filter_map(|scheme| {
                    scheme.asset_source.as_ref().map(|source| {
                        cef_rs_core::custom_schemes::ProfileSchemeBinding {
                            scheme: scheme.scheme.clone(),
                            domain: scheme.domain.clone(),
                            source: source.clone(),
                        }
                    })
                })
                .collect();
        profiles.attach_scheme_bindings(startup_scheme_bindings);
        let flushes =
            CookieFlushRegistry::new(&profiles, &executor, services.ui.clone(), audit.clone());
        let profile_cookies = crate::profile_cookies::ProfileCookieRegistry::new(
            &profiles,
            &executor,
            services.ui.clone(),
            audit.clone(),
        );
        let url_requests = crate::url_request::UrlRequestManager::new(
            generation,
            policy.clone(),
            &profiles,
            services.ui.clone(),
            audit.clone(),
        );
        registry.attach_flushes(&flushes);
        registry.attach_profile_cookies(&profile_cookies);
        registry.attach_url_requests(&url_requests);
        registry.attach_profiles(&profiles);
        profiles.attach_executor(&executor);
        let single_process: SingleProcessObservation =
            Arc::new(std::sync::atomic::AtomicU8::new(0));

        let custom_schemes_switch = if config.settings.custom_schemes.is_empty() {
            None
        } else {
            let encoded = cef_rs_core::custom_schemes::encode_custom_schemes_switch(
                &config.settings.custom_schemes,
            )
            .map_err(|_| {
                StartError::InvalidSettings(cef_rs_core::contracts::ConfigError::ForbiddenSwitch)
            })?;
            Some(encoded)
        };
        let args = cef::args::Args::new();
        let mut app = RuntimeAppBuilder::new(
            startup.clone(),
            Arc::downgrade(&profiles),
            single_process.clone(),
            config.settings.allowlisted_switches.clone(),
            config.settings.custom_schemes.clone(),
            custom_schemes_switch,
        );
        let settings = build_settings(
            &config,
            &root_cache,
            validated.directory(),
            validated.helper_executable(),
        );
        // Recorded immediately before the actual initialize call so the probe
        // reports the thread that really invoked it.
        let init_thread_id = current_thread_id();
        // From here CEF may be initialized, so the process token must stay
        // consumed even if initialize returns false.
        let lease = lease.commit();
        audit.record();
        let initialized = initialize(
            Some(args.as_main_args()),
            Some(&settings),
            Some(&mut app),
            std::ptr::null_mut(),
        );
        if initialized != 1 {
            // Native initialize requested process exit. Record the outcome and
            // return without any shutdown or further CEF call. The App wrapper
            // is leaked: releasing it would itself be a CEF call after the
            // failed initialize. Any profile reference a very early
            // ContextReady already stored is abandoned (leaked), never released.
            let exit_code = Some(get_exit_code());
            startup.initialize_returned(InitializeOutcome::ProcessExitRequired { exit_code });
            profiles.abandon_all();
            root_lease.abandon();
            std::mem::forget(app);
            return Err(StartError::ProcessExitRequired { exit_code });
        }
        startup.initialize_returned(InitializeOutcome::Accepted);

        Ok(Self {
            config,
            services,
            startup,
            registry,
            executor,
            profiles,
            policy,
            flushes,
            profile_cookies,
            url_requests,
            root_lease,
            single_process,
            lease,
            app: AppOwner::new(app),
            main_thread_id,
            init_thread_id,
            manual_pump_count: 0,
            shutdown_thread_id: None,
            shutdown_ticket: None,
            shutdown_deadline: None,
            barrier: ShutdownBarrier::new(InitializeOutcome::Accepted),
            finished: false,
            cef_shutdown_calls: 0,
            pending_tasks_at_shutdown: 0,
            audit,
            next_local: 0,
            _owner_thread: PhantomData,
        })
    }

    pub fn state(&self) -> RuntimeState {
        if self.finished {
            return RuntimeState::Stopped;
        }
        let startup = self.startup.snapshot().0;
        if startup != RuntimeState::Ready {
            return startup;
        }
        // Process ContextReady and default-profile readiness are distinct.
        // Memory additionally waits for its independent context's own handler;
        // Persistent becomes ready after acquiring the global context.
        if !self.profiles.default_ready() {
            return RuntimeState::Starting;
        }
        self.barrier.state()
    }

    pub fn mode(&self) -> ThreadMode {
        self.config.thread_mode
    }

    pub fn is_ready(&self) -> bool {
        self.state() == RuntimeState::Ready
    }

    /// One non-reentrant manual pump step. Threaded mode never calls this and
    /// returns WrongThread without touching CEF.
    pub fn pump(&mut self) -> Result<u32, EngineError> {
        if self.finished {
            return Err(EngineError::Closed);
        }
        if self.config.thread_mode != ThreadMode::Integrated {
            return Err(EngineError::WrongThread);
        }
        self.audit.record();
        do_message_loop_work();
        self.manual_pump_count = self.manual_pump_count.wrapping_add(1);
        Ok(1)
    }

    pub fn request_shutdown(&mut self, mode: CloseMode, deadline: Instant) -> ShutdownTicket {
        let first = self.shutdown_ticket.is_none();
        let ticket = *self.shutdown_ticket.get_or_insert(ShutdownTicket {
            runtime: self.generation(),
            sequence: 1,
        });
        if self.finished {
            // Refused before any native entry: CEF is already shut down.
            return ticket;
        }
        // The core barrier records the deadline once; a repeated request (for
        // example a Force escalation) keeps the original diagnostic deadline.
        let _ = self.barrier.request(deadline);
        self.shutdown_deadline.get_or_insert(deadline);
        self.registry.set_draining();
        let boundary_pending = self.executor.begin_drain();
        if first {
            self.pending_tasks_at_shutdown = boundary_pending;
        }
        for browser in self.registry.open_browsers() {
            self.registry.close_browser(browser, mode);
        }
        // Close scheduling goes through the UI payload; a rejected post leaves
        // the continuations pending and is reported, never faked as cancelled.
        // A repeated request (Force escalation) must not add a second drain task.
        if first {
            let _ = self.registry.post_drain_requests();
        }
        ticket
    }

    pub fn poll_shutdown(&mut self, ticket: &ShutdownTicket) -> ShutdownStatus {
        if self.shutdown_ticket.is_none()
            || ticket.runtime != self.generation()
            || ticket.sequence != 1
        {
            return ShutdownStatus::NotRequested;
        }
        if self.finished {
            return ShutdownStatus::Stopped;
        }
        let now = Instant::now();
        let decision = self.observe_shutdown(now);
        self.status_from(decision, now)
    }

    pub(in crate::runtime) fn observe_shutdown(&mut self, now: Instant) -> ShutdownDecision {
        self.barrier.observe(
            &self.registry.snapshots(),
            self.executor.pending(),
            self.registry.pending_requests(),
            now,
        )
    }

    /// Profile initialization and in-flight handler callbacks are a separate
    /// native gate. They are never folded into `pending_tasks`; the core barrier
    /// keeps its original browser/task/request semantics.
    pub(in crate::runtime) fn profile_gate(&self) -> u64 {
        self.profiles
            .pending_profiles()
            .saturating_add(self.profiles.callbacks_in_flight())
            .saturating_add(self.profile_cookies.pending())
    }

    pub(in crate::runtime) fn status_from(
        &self,
        decision: ShutdownDecision,
        now: Instant,
    ) -> ShutdownStatus {
        let pending_profiles = self.profile_gate();
        let timed_out = self
            .shutdown_deadline
            .is_some_and(|deadline| now >= deadline);
        shutdown_status_with_flushes(
            decision,
            self.executor.stats().post_failed,
            pending_profiles,
            self.flushes.pending(),
            timed_out,
        )
    }

    /// The only place that calls `cef::shutdown`, exactly once, and only after
    /// every Browser closed, every accepted task finished, native references
    /// were really released, and every pending continuation was terminated. A
    /// blocked barrier returns an error instead of shutting down early.
    pub fn finish_shutdown(&mut self) -> Result<ShutdownCompletion, ShutdownError> {
        if self.shutdown_ticket.is_none() {
            return Err(ShutdownError::NotRequested);
        }
        if self.finished {
            return Err(ShutdownError::AlreadyFinished);
        }
        let actual = current_thread_id();
        if actual != self.main_thread_id {
            return Err(ShutdownError::WrongThread {
                expected: self.main_thread_id,
                actual,
            });
        }
        let now = Instant::now();
        let decision = self.observe_shutdown(now);
        let post_failures = self.executor.stats().post_failed;
        let pending_profiles = self.profile_gate();
        let blocked =
            |open_browsers: Vec<BrowserId>, pending_tasks, pending_requests, pending_profiles| {
                ShutdownError::Blocked {
                    open_browsers,
                    pending_tasks,
                    pending_requests,
                    pending_profiles,
                    pending_cookie_flushes: self.flushes.pending(),
                    post_failures,
                }
            };
        match decision {
            ShutdownDecision::Ready => {}
            ShutdownDecision::NotRequested => return Err(ShutdownError::NotRequested),
            ShutdownDecision::ProcessExitRequired { exit_code } => {
                return Err(ShutdownError::ProcessExitRequired { exit_code });
            }
            ShutdownDecision::Draining {
                open_browsers,
                pending_tasks,
                pending_requests,
            }
            | ShutdownDecision::Blocked {
                open_browsers,
                pending_tasks,
                pending_requests,
            } => {
                return Err(blocked(
                    open_browsers,
                    pending_tasks,
                    pending_requests,
                    pending_profiles,
                ));
            }
            ShutdownDecision::Stopped => return Err(ShutdownError::AlreadyFinished),
        }
        // Core readiness is a snapshot; the adapter still proves the real
        // native table is empty, no profile initialization/callback is in
        // flight, and seals admission without blocking. A profile gate hit is
        // reported as Blocked, never folded into the task count.
        if pending_profiles != 0
            || self.flushes.pending() != 0
            || !self.registry.native_refs_clear()
            || !self.executor.try_seal_if_idle()
        {
            return Err(blocked(
                self.registry.open_browsers(),
                self.executor.pending(),
                self.registry.pending_requests(),
                pending_profiles,
            ));
        }
        // All CEF references are released on this owner thread, before the
        // single shutdown call. Contexts are released before the App wrapper;
        // no UI retirement task exists, so nothing can try to post after seal.
        let released_browsers = self.registry.snapshot_count();
        self.policy.clear_interceptor();
        self.policy.clear_host_capabilities();
        self.audit.record();
        let on_ui = cef::currently_on(cef::ThreadId::UI) != 0;
        self.registry.release_all_refs(on_ui);
        self.registry.pdf_exports.close_all();
        self.registry.nav_history.close();
        self.flushes.close();
        self.profile_cookies.close();
        self.url_requests.clear_auth_resolver();
        self.profiles.seal_and_release();
        debug_assert_eq!(
            self.profiles.references_retained(),
            0,
            "every profile reference must be released before cef::shutdown"
        );
        // Our App reference must be gone before the one shutdown call; CEF
        // keeps its own reference for the browser process lifetime.
        self.app.release_before_cef_shutdown();
        // Counted immediately before the real call only; the barrier itself
        // cannot prove this and diagnostics must not imply otherwise.
        self.cef_shutdown_calls = self.cef_shutdown_calls.wrapping_add(1);
        self.audit.record();
        shutdown();
        // Every public entry point now refuses before touching CEF; a call
        // recorded after this point is a real violation, not a rejected attempt.
        self.audit.shutdown_returned();
        self.root_lease.release();
        let _ = self.barrier.finish();
        self.shutdown_thread_id = Some(actual);
        self.finished = true;
        Ok(ShutdownCompletion {
            shutdown_thread_id: actual,
            released_browsers,
        })
    }

    pub fn diagnostics(&self) -> RuntimeDiagnostics {
        let (_, context_thread_id) = self.startup.snapshot();
        let tasks = self.executor.stats();
        let (native_calls, native_calls_after_shutdown) = self.audit.snapshot();
        RuntimeDiagnostics {
            mode: self.config.thread_mode,
            state: self.state(),
            main_thread_id: self.main_thread_id,
            init_thread_id: self.init_thread_id,
            context_thread_id,
            cef_ui_thread_id: tasks.ui_execute_thread_id,
            shutdown_thread_id: self.shutdown_thread_id,
            manual_pump_count: self.manual_pump_count,
            observed_backend: self.registry.observed_backend(),
            app_reference_retained: self.app.is_retained(),
            cef_shutdown_calls: self.cef_shutdown_calls,
            pending_tasks_at_shutdown: self.pending_tasks_at_shutdown,
            native_calls,
            native_calls_after_shutdown,
            pending_requests: self.registry.pending_requests(),
            cancelled_requests: self.registry.cancelled_requests(),
            before_unload_requested: self.registry.dialog_stats().0,
            before_unload_answered: self.registry.dialog_stats().1,
            before_unload_invalidated: self.registry.dialog_stats().2,
            before_unload_timeouts: self.registry.dialog_stats().3,
            pending_profiles: self.profiles.pending_profiles(),
            profile_references_retained: self.profiles.references_retained(),
            pending_cookie_flushes: self.flushes.pending(),
            cookie_flushes_accepted: self.flushes.accepted(),
            cookie_flushes_completed: self.flushes.completed_count(),
            root_lease_held: self.root_lease.is_held(),
            policy_denied: self.policy.snapshot().0,
            policy_unattributed_denials: self.policy.snapshot().1,
            policy_factory_without_browser: self.policy.factory_without_browser(),
            single_process_enabled: match self.single_process.load(Ordering::Acquire) {
                SINGLE_PROCESS_DISABLED => Some(false),
                SINGLE_PROCESS_ENABLED => Some(true),
                SINGLE_PROCESS_UNOBSERVED => None,
                // 0 is the only "never observed" value, but an unknown byte must
                // still never be reported as an observed "false".
                _ => None,
            },
            single_process_disabled: match self.single_process.load(Ordering::Acquire) {
                SINGLE_PROCESS_DISABLED => Some(true),
                SINGLE_PROCESS_ENABLED => Some(false),
                SINGLE_PROCESS_UNOBSERVED => None,
                _ => None,
            },
            tasks,
        }
    }

    pub fn observed_backend(&self) -> Option<RenderPreference> {
        self.registry.observed_backend()
    }

    pub fn frame_count(&self) -> u64 {
        self.registry.frame_count()
    }
}

/// Projects the core decision plus the native-only profile/callback gate.
///
/// The core barrier keeps its original browser/task/request semantics; this
/// projection never reports `Ready` while a profile initialization or handler
/// callback is still live. A deadline that elapsed while only the profile gate
/// is live reports `Blocked` (diagnostic), never an authorization to finish.
#[cfg(test)]
pub(in crate::runtime) fn shutdown_status(
    decision: ShutdownDecision,
    post_failures: u64,
    pending_profiles: u64,
    deadline_elapsed: bool,
) -> ShutdownStatus {
    shutdown_status_with_flushes(
        decision,
        post_failures,
        pending_profiles,
        0,
        deadline_elapsed,
    )
}

pub(in crate::runtime) fn shutdown_status_with_flushes(
    decision: ShutdownDecision,
    post_failures: u64,
    pending_profiles: u64,
    pending_cookie_flushes: u64,
    deadline_elapsed: bool,
) -> ShutdownStatus {
    match decision {
        ShutdownDecision::Ready if pending_profiles != 0 || pending_cookie_flushes != 0 => {
            if deadline_elapsed {
                ShutdownStatus::Blocked {
                    open_browsers: Vec::new(),
                    pending_tasks: 0,
                    pending_requests: 0,
                    pending_profiles,
                    pending_cookie_flushes,
                    post_failures,
                }
            } else {
                ShutdownStatus::Draining {
                    open_browsers: Vec::new(),
                    pending_tasks: 0,
                    pending_requests: 0,
                    pending_profiles,
                    pending_cookie_flushes,
                    post_failures,
                }
            }
        }
        ShutdownDecision::NotRequested => ShutdownStatus::NotRequested,
        ShutdownDecision::Draining {
            open_browsers,
            pending_tasks,
            pending_requests,
        } => ShutdownStatus::Draining {
            open_browsers,
            pending_tasks,
            pending_requests,
            pending_profiles,
            pending_cookie_flushes,
            post_failures,
        },
        ShutdownDecision::Blocked {
            open_browsers,
            pending_tasks,
            pending_requests,
        } => ShutdownStatus::Blocked {
            open_browsers,
            pending_tasks,
            pending_requests,
            pending_profiles,
            pending_cookie_flushes,
            post_failures,
        },
        ShutdownDecision::Ready => ShutdownStatus::Ready,
        ShutdownDecision::Stopped => ShutdownStatus::Stopped,
        ShutdownDecision::ProcessExitRequired { exit_code } => {
            ShutdownStatus::ProcessExitRequired { exit_code }
        }
    }
}
