use super::*;

/// Startup merge point shared with the App/BrowserProcessHandler. Both the
/// initialize return and OnContextInitialized are recorded regardless of order.
pub(crate) struct StartupEndpoint {
    pub(in crate::runtime) state: Mutex<StartupState>,
    /// Readiness notification for Threaded hosts that do not pump. The wake is
    /// plain owned data and is always sent after the state lock is released.
    pub(in crate::runtime) ui: Arc<dyn UiDispatcher>,
}

impl StartupEndpoint {
    pub(crate) fn new(ui: Arc<dyn UiDispatcher>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(StartupState::new()),
            ui,
        })
    }

    /// Wake only on the transition into Ready: a duplicate ContextReady or a
    /// second initialize record is not new readiness, and the host may already
    /// have consumed the first notification. The wake is sent after the state
    /// lock is released.
    pub(in crate::runtime) fn wake_if_newly_ready(
        before: RuntimeState,
        state: &StartupState,
    ) -> bool {
        before != RuntimeState::Ready && state.state() == RuntimeState::Ready
    }

    pub(crate) fn context_initialized(&self, thread_id: u64) {
        let wake = match self.state.lock() {
            Ok(mut state) => {
                let before = state.state();
                state.context_initialized(thread_id);
                Self::wake_if_newly_ready(before, &state)
            }
            Err(poisoned) => {
                let mut state = poisoned.into_inner();
                let before = state.state();
                state.context_initialized(thread_id);
                Self::wake_if_newly_ready(before, &state)
            }
        };
        if wake {
            let _ = self.ui.wake();
        }
    }

    pub(in crate::runtime) fn initialize_returned(&self, outcome: InitializeOutcome) {
        let wake = match self.state.lock() {
            Ok(mut state) => {
                let before = state.state();
                state.initialize_returned(outcome);
                Self::wake_if_newly_ready(before, &state)
            }
            Err(poisoned) => {
                let mut state = poisoned.into_inner();
                let before = state.state();
                state.initialize_returned(outcome);
                Self::wake_if_newly_ready(before, &state)
            }
        };
        if wake {
            let _ = self.ui.wake();
        }
    }

    pub(in crate::runtime) fn snapshot(&self) -> (RuntimeState, Option<u64>) {
        match self.state.lock() {
            Ok(state) => (state.state(), state.ui_thread_id()),
            Err(poisoned) => {
                let state = poisoned.into_inner();
                (state.state(), state.ui_thread_id())
            }
        }
    }
}

/// Pre-initialize process lease. This is a Windows kernel mutex handle owned by
/// this call, not a component global registry. Until `commit` the guard is
/// ordinary RAII: a preflight/API-hash failure releases the name so a later
/// `start` in the same process is still possible.
pub(in crate::runtime) struct ProcessLease {
    pub(in crate::runtime) handle: *mut c_void,
}

impl ProcessLease {
    pub(in crate::runtime) fn acquire() -> Result<Self, StartError> {
        Self::acquire_named(&format!("cef-rs-component-runtime-{}", std::process::id()))
    }

    /// Test-only naming hook. Production callers always use `acquire`, whose
    /// name is fixed per PID; a committed test token must never collide with it.
    pub(in crate::runtime) fn acquire_named(name: &str) -> Result<Self, StartError> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // Clear a stale error so ERROR_ALREADY_EXISTS is meaningful below.
        unsafe { SetLastError(0) };
        // SAFETY: no security attributes, initially unowned, NUL-terminated name.
        let handle = unsafe { CreateMutexW(std::ptr::null_mut(), 0, wide.as_ptr()) };
        if handle.is_null() {
            return Err(StartError::LeaseFailed {
                code: unsafe { GetLastError() },
            });
        }
        // ERROR_ALREADY_EXISTS means a live Runtime already owns the name.
        if unsafe { GetLastError() } == 183 {
            unsafe { CloseHandle(handle) };
            return Err(StartError::AlreadyActive);
        }
        Ok(Self { handle })
    }

    /// Called only immediately before `initialize`. The committed OS handle is
    /// kept until process exit whether initialize succeeds or returns false,
    /// because CEF cannot be re-initialized in the same process.
    pub(in crate::runtime) fn commit(mut self) -> ProcessToken {
        let handle = std::mem::replace(&mut self.handle, std::ptr::null_mut());
        ProcessToken { handle }
    }
}

impl Drop for ProcessLease {
    fn drop(&mut self) {
        // Pre-init failure reclaims the name. After `commit` the handle has
        // moved to the process token, which never closes it.
        if !self.handle.is_null() {
            unsafe { CloseHandle(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

/// A process token consumed by a real initialize attempt. It deliberately never
/// releases the OS handle: doing so would allow a second `Runtime::start` in
/// this process to pass the lease and re-enter unsupported CEF state.
pub(in crate::runtime) struct ProcessToken {
    pub(in crate::runtime) handle: *mut c_void,
}

impl Drop for ProcessToken {
    fn drop(&mut self) {
        let _ = self.handle;
    }
}

/// Owns the strong reference this Runtime created for the CEF App wrapper. CEF
/// takes its own reference during `initialize`; this owner only tracks ours.
/// Released explicitly before `cef::shutdown` on the normal path. If the owner
/// is dropped before the barrier, the reference is leaked instead of running a
/// wrapper release while native peers may still be live.
pub(in crate::runtime) struct AppOwner {
    pub(in crate::runtime) app: Option<cef::App>,
}

impl AppOwner {
    pub(in crate::runtime) fn new(app: cef::App) -> Self {
        Self { app: Some(app) }
    }

    pub(in crate::runtime) fn is_retained(&self) -> bool {
        self.app.is_some()
    }

    pub(in crate::runtime) fn release_before_cef_shutdown(&mut self) {
        self.app.take();
    }
}

impl Drop for AppOwner {
    fn drop(&mut self) {
        if let Some(app) = self.app.take() {
            std::mem::forget(app);
        }
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    pub(in crate::runtime) fn CreateMutexW(
        attributes: *mut c_void,
        initial_owner: i32,
        name: *const u16,
    ) -> *mut c_void;
    pub(in crate::runtime) fn CloseHandle(object: *mut c_void) -> i32;
    pub(in crate::runtime) fn GetLastError() -> u32;
    pub(in crate::runtime) fn SetLastError(code: u32);
}

/// Mirrors cef_command_line.h: Windows accepts --, - and / prefixes,
/// lowercases ASCII switch names, and stops parsing switches at --.
/// Pure argument inspection keeps rejected starts out of CEF entirely.
pub(in crate::runtime) fn contains_single_process_switch(
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
) -> bool {
    for argument in arguments {
        let argument = argument.to_string_lossy();
        if argument == "--" {
            break;
        }
        let switch = argument
            .strip_prefix("--")
            .or_else(|| argument.strip_prefix('-'))
            .or_else(|| argument.strip_prefix('/'));
        if switch.is_some_and(|value| {
            value
                .split('=')
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case("single-process"))
        }) {
            return true;
        }
    }
    false
}

pub(in crate::runtime) fn contains_storage_override_switch(
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
) -> bool {
    for argument in arguments {
        let argument = argument.to_string_lossy();
        if argument == "--" {
            break;
        }
        let name = argument
            .strip_prefix("--")
            .or_else(|| argument.strip_prefix('-'))
            .or_else(|| argument.strip_prefix('/'))
            .and_then(|value| value.split('=').next());
        if name.is_some_and(|name| {
            [
                "user-data-dir",
                "profile-directory",
                "incognito",
                "guest",
                "cache-path",
                "root-cache-path",
            ]
            .iter()
            .any(|key| name.eq_ignore_ascii_case(key))
        }) {
            return true;
        }
    }
    false
}

pub(in crate::runtime) fn contains_policy_override_switch(
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
) -> bool {
    for argument in arguments {
        let argument = argument.to_string_lossy();
        if argument == "--" {
            break;
        }
        let name = argument
            .strip_prefix("--")
            .or_else(|| argument.strip_prefix('-'))
            .or_else(|| argument.strip_prefix('/'))
            .and_then(|value| value.split('=').next());
        if name.is_some_and(|name| {
            [
                "ignore-certificate-errors",
                "ignore-certificate-errors-spki-list",
                "allow-insecure-localhost",
                "enable-media-stream",
                "use-fake-ui-for-media-stream",
                "disable-web-security",
                "allow-running-insecure-content",
                "allow-file-access-from-files",
                "disable-features",
            ]
            .iter()
            .any(|key| name.eq_ignore_ascii_case(key))
        }) {
            return true;
        }
    }
    false
}

pub(crate) fn dos_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    // std canonicalize yields \\?\C:\... (verbatim). CEF's file APIs expect the
    // normal DOS/UNC form; strip only the prefix, not the rest of the path.
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text.into_owned()
    }
}

pub(in crate::runtime) fn build_settings(
    config: &RuntimeConfig,
    root_cache: &Path,
    directory: &Path,
    helper: &Path,
) -> Settings {
    let locales = directory.join("locales");
    let cache_path = match &config.default_profile {
        cef_rs_core::contracts::ProfileStorage::Memory => String::new(),
        cef_rs_core::contracts::ProfileStorage::Persistent { .. } => dos_path(root_cache),
    };
    Settings {
        windowless_rendering_enabled: i32::from(config.settings.windowless_rendering_enabled),
        multi_threaded_message_loop: (config.thread_mode == ThreadMode::Threaded) as i32,
        external_message_pump: 0,
        // Trusted-content proof of concept only; this is not a security sandbox.
        no_sandbox: 1,
        browser_subprocess_path: CefString::from(dos_path(helper).as_str()),
        resources_dir_path: CefString::from(dos_path(directory).as_str()),
        locales_dir_path: CefString::from(dos_path(&locales).as_str()),
        root_cache_path: CefString::from(dos_path(root_cache).as_str()),
        cache_path: CefString::from(cache_path.as_str()),
        user_agent: config
            .settings
            .user_agent
            .as_deref()
            .map(CefString::from)
            .unwrap_or_default(),
        user_agent_product: config
            .settings
            .user_agent_product
            .as_deref()
            .map(CefString::from)
            .unwrap_or_default(),
        locale: config
            .settings
            .locale
            .as_deref()
            .map(CefString::from)
            .unwrap_or_default(),
        accept_language_list: config
            .settings
            .accept_language_list
            .as_deref()
            .map(CefString::from)
            .unwrap_or_default(),
        background_color: config.settings.background_color.unwrap_or(0),
        uncaught_exception_stack_size: i32::from(
            config.settings.uncaught_exception_stack_size.unwrap_or(0),
        ),
        ..Default::default()
    }
}
