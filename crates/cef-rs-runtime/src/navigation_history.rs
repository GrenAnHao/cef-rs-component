//! Asynchronous browser navigation history inspection (`GetNavigationEntries`)
//! with bounded entry count and shutdown-barrier tracking.
#![cfg(all(target_os = "windows", target_arch = "x86_64"))]

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use cef::*;
use cef_rs_core::{
    contracts::truncate_utf8_bytes,
    host_capabilities::{
        HostCapabilityError, MAX_NAVIGATION_ENTRIES, NavigationEntryInfo, NavigationHistoryId,
    },
    ports::UiDispatcher,
};

use crate::executor::NativeAudit;

const MAX_PENDING_NAV_HISTORY_QUERIES: usize = 32;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavigationHistoryStatus {
    Pending,
    Completed {
        request_id: NavigationHistoryId,
        entries: Vec<NavigationEntryInfo>,
        truncated: bool,
    },
    Failed {
        request_id: NavigationHistoryId,
        error: HostCapabilityError,
    },
}

pub struct NavigationHistoryTicket {
    request_id: NavigationHistoryId,
    state: Arc<Mutex<NavigationHistoryStatus>>,
}

impl NavigationHistoryTicket {
    #[must_use]
    pub fn request_id(&self) -> NavigationHistoryId {
        self.request_id
    }

    #[must_use]
    pub fn poll(&self) -> NavigationHistoryStatus {
        lock(&self.state).clone()
    }
}

impl std::fmt::Debug for NavigationHistoryTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NavigationHistoryTicket")
            .field("request_id", &self.request_id)
            .field("status", &self.poll())
            .finish()
    }
}

struct NavPendingGuard {
    pending: Arc<AtomicU64>,
    finished: bool,
}

impl NavPendingGuard {
    fn new(pending: Arc<AtomicU64>) -> Self {
        Self {
            pending,
            finished: false,
        }
    }

    fn release(&mut self) {
        if !self.finished {
            self.finished = true;
            self.pending.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for NavPendingGuard {
    fn drop(&mut self) {
        self.release();
    }
}

struct NavHistoryCollector {
    request_id: NavigationHistoryId,
    entries: Vec<NavigationEntryInfo>,
    truncated: bool,
    out: Arc<Mutex<NavigationHistoryStatus>>,
    guard: Option<NavPendingGuard>,
    ui: Arc<dyn UiDispatcher>,
}

impl NavHistoryCollector {
    fn finish_ok(&mut self) {
        let Some(mut guard) = self.guard.take() else {
            return;
        };
        let entries = std::mem::take(&mut self.entries);
        *lock(&self.out) = NavigationHistoryStatus::Completed {
            request_id: self.request_id,
            entries,
            truncated: self.truncated,
        };
        guard.release();
        let _ = self.ui.wake();
    }
}

impl Drop for NavHistoryCollector {
    fn drop(&mut self) {
        self.finish_ok();
    }
}

wrap_navigation_entry_visitor! {
    struct RuntimeNavEntryVisitor {
        collector: Arc<Mutex<NavHistoryCollector>>,
    }

    impl NavigationEntryVisitor {
        fn visit(
            &self,
            entry: Option<&mut NavigationEntry>,
            current: ::std::os::raw::c_int,
            _index: ::std::os::raw::c_int,
            _total: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let Some(entry) = entry else {
                return 1;
            };
            let mut guard = lock(&self.collector);
            if guard.entries.len() >= MAX_NAVIGATION_ENTRIES {
                guard.truncated = true;
                return 0;
            }
            let url = truncate_utf8_bytes(&CefString::from(&entry.url()).to_string(), 2048);
            let original_url =
                truncate_utf8_bytes(&CefString::from(&entry.original_url()).to_string(), 2048);
            let display_url =
                truncate_utf8_bytes(&CefString::from(&entry.display_url()).to_string(), 2048);
            let title = truncate_utf8_bytes(&CefString::from(&entry.title()).to_string(), 512);
            guard.entries.push(NavigationEntryInfo {
                url,
                original_url,
                display_url,
                title,
                http_status_code: entry.http_status_code(),
                transition_type: entry.transition_type().get_raw() as u32,
                has_post_data: entry.has_post_data() != 0,
                is_current: current != 0,
                is_valid: entry.is_valid() != 0,
            });
            1
        }
    }
}

pub(crate) struct NavigationHistoryRegistry {
    next_id: AtomicU64,
    closed: AtomicBool,
    pending: Arc<AtomicU64>,
    states: Mutex<BTreeMap<NavigationHistoryId, Arc<Mutex<NavigationHistoryStatus>>>>,
}

impl NavigationHistoryRegistry {
    pub(crate) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            pending: Arc::new(AtomicU64::new(0)),
            states: Mutex::new(BTreeMap::new()),
        }
    }

    pub(crate) fn pending(&self) -> u64 {
        self.pending.load(Ordering::Acquire)
    }

    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let leftover: Vec<(NavigationHistoryId, Arc<Mutex<NavigationHistoryStatus>>)> = {
            let mut map = lock(&self.states);
            std::mem::take(&mut *map).into_iter().collect()
        };
        for (request_id, state) in leftover {
            let mut st = lock(&state);
            if matches!(*st, NavigationHistoryStatus::Pending) {
                *st = NavigationHistoryStatus::Failed {
                    request_id,
                    error: HostCapabilityError::Cancelled,
                };
            }
            self.pending.fetch_sub(1, Ordering::AcqRel);
        }
    }

    pub(crate) fn reserve(&self) -> Result<NavigationHistoryTicket, HostCapabilityError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(HostCapabilityError::BrowserClosed);
        }
        let mut map = lock(&self.states);
        if map.len() >= MAX_PENDING_NAV_HISTORY_QUERIES {
            return Err(HostCapabilityError::QueueFull);
        }
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request_id = NavigationHistoryId(seq);
        let state = Arc::new(Mutex::new(NavigationHistoryStatus::Pending));
        map.insert(request_id, Arc::clone(&state));
        self.pending.fetch_add(1, Ordering::AcqRel);
        Ok(NavigationHistoryTicket { request_id, state })
    }

    pub(crate) fn rollback(&self, request_id: NavigationHistoryId, error: HostCapabilityError) {
        if let Some(state) = lock(&self.states).remove(&request_id) {
            *lock(&state) = NavigationHistoryStatus::Failed { request_id, error };
            self.pending.fetch_sub(1, Ordering::AcqRel);
        }
    }

    pub(crate) fn run_query(
        &self,
        on_ui: bool,
        request_id: NavigationHistoryId,
        current_only: bool,
        native: Option<Browser>,
        audit: &NativeAudit,
        ui: &Arc<dyn UiDispatcher>,
    ) {
        let Some(state) = lock(&self.states).remove(&request_id) else {
            return;
        };
        let mut guard = NavPendingGuard::new(Arc::clone(&self.pending));
        let fail = |guard: &mut NavPendingGuard, err: HostCapabilityError| {
            *lock(&state) = NavigationHistoryStatus::Failed {
                request_id,
                error: err,
            };
            guard.release();
            let _ = ui.wake();
        };
        if !on_ui {
            fail(&mut guard, HostCapabilityError::Cancelled);
            return;
        }
        let Some(host) = native.as_ref().and_then(|b| b.host()) else {
            fail(&mut guard, HostCapabilityError::BrowserClosed);
            return;
        };
        let collector = Arc::new(Mutex::new(NavHistoryCollector {
            request_id,
            entries: Vec::new(),
            truncated: false,
            out: state,
            guard: Some(guard),
            ui: Arc::clone(ui),
        }));
        let mut visitor = RuntimeNavEntryVisitor::new(collector);
        audit.record();
        host.navigation_entries(Some(&mut visitor), i32::from(current_only));
        drop(visitor);
        drop(host);
        drop(native);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cef_rs_core::ports::EngineError;

    struct NoopUi;
    impl UiDispatcher for NoopUi {
        fn wake(&self) -> Result<(), EngineError> {
            Ok(())
        }
    }

    #[test]
    fn reserve_rollback_and_close_preserve_pending_accounting() {
        let reg = NavigationHistoryRegistry::new();
        let t1 = reg.reserve().unwrap();
        let t2 = reg.reserve().unwrap();
        assert_eq!(reg.pending(), 2);
        assert_eq!(t1.poll(), NavigationHistoryStatus::Pending);

        reg.rollback(t1.request_id(), HostCapabilityError::PostFailed);
        assert_eq!(reg.pending(), 1);
        assert_eq!(
            t1.poll(),
            NavigationHistoryStatus::Failed {
                request_id: t1.request_id(),
                error: HostCapabilityError::PostFailed,
            }
        );

        reg.close();
        assert_eq!(reg.pending(), 0);
        assert_eq!(
            t2.poll(),
            NavigationHistoryStatus::Failed {
                request_id: t2.request_id(),
                error: HostCapabilityError::Cancelled,
            }
        );
        assert_eq!(
            reg.reserve().unwrap_err(),
            HostCapabilityError::BrowserClosed
        );

        let _ = NoopUi.wake();
    }
}
