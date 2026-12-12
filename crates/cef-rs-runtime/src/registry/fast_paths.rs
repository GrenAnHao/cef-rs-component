use super::*;

pub(super) const MAX_UX_EVENTS: usize = 64;
pub(super) const MAX_VIEW_EVENTS: usize = 256;

pub(super) struct ViewEventBuffer {
    pub(in crate::registry) events: VecDeque<BrowserEvent>,
    pub(in crate::registry) created_emitted: bool,
    pub(in crate::registry) terminal_emitted: bool,
}
pub(super) const FAST_MOUSE_MOVE_CAPACITY: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FastPointerKind {
    Move {
        x: i32,
        y: i32,
        leaving: bool,
        modifiers: MouseModifiers,
    },
    Wheel {
        x: i32,
        y: i32,
        delta_x: i32,
        delta_y: i32,
        modifiers: MouseModifiers,
    },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FastMouseMove {
    pub(in crate::registry) order: u64,
    pub(in crate::registry) kind: FastPointerKind,
}

#[derive(Default)]
pub(super) struct FastMouseMoveState {
    pub(in crate::registry) queue: VecDeque<FastMouseMove>,
    pub(in crate::registry) drain_scheduled: bool,
}

pub(crate) struct FastMouseMoveQueue {
    pub(in crate::registry) ready: AtomicBool,
    pub(in crate::registry) next_order: AtomicU64,
    pub(in crate::registry) state: Mutex<FastMouseMoveState>,
}

impl FastMouseMoveQueue {
    pub(in crate::registry) fn new() -> Self {
        Self {
            ready: AtomicBool::new(false),
            next_order: AtomicU64::new(0),
            state: Mutex::new(FastMouseMoveState::default()),
        }
    }

    pub(in crate::registry) fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub(in crate::registry) fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::Release);
        if !ready {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.queue.clear();
        }
    }

    pub(in crate::registry) fn current_order(&self) -> u64 {
        self.next_order.load(Ordering::Acquire)
    }

    /// Enqueues one mouse move without touching `UiRegistry`'s global lock.
    /// Returns `Ok(true)` only on the `drain_scheduled: false -> true` transition
    /// so a burst of moves coalesces onto a single CEF UI `DrainMouseMoves` task.
    pub(in crate::registry) fn enqueue(
        &self,
        x: i32,
        y: i32,
        leaving: bool,
        modifiers: MouseModifiers,
    ) -> Result<bool, EngineError> {
        self.enqueue_kind(FastPointerKind::Move {
            x,
            y,
            leaving,
            modifiers,
        })
    }

    pub(in crate::registry) fn enqueue_wheel(
        &self,
        x: i32,
        y: i32,
        delta_x: i32,
        delta_y: i32,
        modifiers: MouseModifiers,
    ) -> Result<bool, EngineError> {
        self.enqueue_kind(FastPointerKind::Wheel {
            x,
            y,
            delta_x,
            delta_y,
            modifiers,
        })
    }

    pub(in crate::registry) fn enqueue_kind(
        &self,
        kind: FastPointerKind,
    ) -> Result<bool, EngineError> {
        if !self.is_ready() {
            return Err(EngineError::NotReady);
        }
        let order = self.next_order.fetch_add(1, Ordering::AcqRel) + 1;
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.is_ready() {
            return Err(EngineError::NotReady);
        }
        if st.queue.len() >= FAST_MOUSE_MOVE_CAPACITY {
            st.queue.pop_front();
        }
        st.queue.push_back(FastMouseMove { order, kind });
        let should_post = !st.drain_scheduled;
        if should_post {
            st.drain_scheduled = true;
        }
        Ok(should_post)
    }

    pub(in crate::registry) fn clear_scheduled(&self) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.drain_scheduled = false;
    }

    pub(in crate::registry) fn take_all_for_task(&self) -> VecDeque<FastMouseMove> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.drain_scheduled = false;
        std::mem::take(&mut st.queue)
    }

    pub(in crate::registry) fn take_up_to(&self, max_order: u64) -> Vec<FastMouseMove> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Vec::new();
        while st.queue.front().is_some_and(|item| item.order <= max_order) {
            if let Some(item) = st.queue.pop_front() {
                out.push(item);
            }
        }
        out
    }

    pub(in crate::registry) fn take_remaining_inline(&self) -> VecDeque<FastMouseMove> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut st.queue)
    }

    pub(in crate::registry) fn clear_moves(&self) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.queue
            .retain(|item| !matches!(item.kind, FastPointerKind::Move { .. }));
    }
}

/// Coalesces adjacent fast wheel items with matching modifiers while preserving
/// exact FIFO ordering across moves and modifier transitions.
pub(super) fn coalesce_fast_pointer_batch(
    batch: impl IntoIterator<Item = FastMouseMove>,
) -> Vec<FastMouseMove> {
    let iter = batch.into_iter();
    let (_, upper) = iter.size_hint();
    let mut coalesced: Vec<FastMouseMove> = Vec::with_capacity(upper.unwrap_or(0));
    for item in iter {
        if let (
            Some(FastMouseMove {
                kind:
                    FastPointerKind::Wheel {
                        x: prev_x,
                        y: prev_y,
                        delta_x: prev_dx,
                        delta_y: prev_dy,
                        modifiers: prev_mods,
                    },
                ..
            }),
            FastPointerKind::Wheel {
                x,
                y,
                delta_x,
                delta_y,
                modifiers,
            },
        ) = (coalesced.last_mut(), item.kind)
            && *prev_mods == modifiers
        {
            *prev_x = x;
            *prev_y = y;
            *prev_dx = prev_dx.saturating_add(delta_x);
            *prev_dy = prev_dy.saturating_add(delta_y);
            continue;
        }
        coalesced.push(item);
    }
    coalesced
}

pub(super) fn dispatch_fast_pointer_batch(
    batch: impl IntoIterator<Item = FastMouseMove>,
    ledger: &mut crate::input::NativeInput,
    host: &cef::BrowserHost,
    audit: &NativeAudit,
    osr_drag_active: bool,
) -> u64 {
    let coalesced = coalesce_fast_pointer_batch(batch);
    let mut dispatched = 0u64;
    for m in &coalesced {
        match m.kind {
            FastPointerKind::Move {
                x,
                y,
                leaving,
                modifiers,
            } => {
                if !osr_drag_active {
                    ledger.dispatch_mouse_move_raw(x, y, leaving, modifiers, host, audit);
                }
            }
            FastPointerKind::Wheel {
                x,
                y,
                delta_x,
                delta_y,
                modifiers,
            } => {
                ledger.dispatch_mouse_wheel_raw(x, y, delta_x, delta_y, modifiers, host, audit);
            }
        }
        dispatched += 1;
    }
    dispatched
}

#[derive(Clone, Copy)]
pub(super) struct FastOsrDragSample {
    pub(in crate::registry) drag_id: cef_rs_core::outbound_drag::DragSessionId,
    pub(in crate::registry) x: i32,
    pub(in crate::registry) y: i32,
    pub(in crate::registry) modifiers: MouseModifiers,
    pub(in crate::registry) in_view: bool,
}

#[derive(Default)]
pub(super) struct FastOsrDragState {
    pub(in crate::registry) pending: Option<FastOsrDragSample>,
    pub(in crate::registry) scheduled: bool,
}

pub(crate) struct FastOsrDragSlot {
    pub(in crate::registry) ready: AtomicBool,
    pub(in crate::registry) state: Mutex<FastOsrDragState>,
}

impl FastOsrDragSlot {
    pub(in crate::registry) fn new() -> Self {
        Self {
            ready: AtomicBool::new(false),
            state: Mutex::new(FastOsrDragState::default()),
        }
    }

    pub(in crate::registry) fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub(in crate::registry) fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::Release);
        if !ready {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.pending = None;
            st.scheduled = false;
        }
    }

    pub(in crate::registry) fn enqueue(
        &self,
        sample: FastOsrDragSample,
    ) -> Result<bool, EngineError> {
        if !self.is_ready() {
            return Err(EngineError::NotReady);
        }
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.is_ready() {
            return Err(EngineError::NotReady);
        }
        st.pending = Some(sample);
        let should_post = !st.scheduled;
        if should_post {
            st.scheduled = true;
        }
        Ok(should_post)
    }

    pub(in crate::registry) fn clear_scheduled(&self) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.scheduled = false;
    }

    pub(in crate::registry) fn clear_pending(&self) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.pending = None;
    }

    pub(in crate::registry) fn take_for_task(&self) -> Option<FastOsrDragSample> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.scheduled = false;
        st.pending.take()
    }
}

#[derive(Default)]
pub(super) struct FastZoomState {
    pub(in crate::registry) pending_level: Option<f64>,
    pub(in crate::registry) scheduled: bool,
}

pub(crate) struct FastZoomSlot {
    pub(in crate::registry) ready: AtomicBool,
    pub(in crate::registry) state: Mutex<FastZoomState>,
}

impl FastZoomSlot {
    pub(in crate::registry) fn new() -> Self {
        Self {
            ready: AtomicBool::new(false),
            state: Mutex::new(FastZoomState::default()),
        }
    }

    pub(in crate::registry) fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub(in crate::registry) fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::Release);
        if !ready {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.pending_level = None;
            st.scheduled = false;
        }
    }

    pub(in crate::registry) fn enqueue(&self, level: f64) -> Result<bool, EngineError> {
        let _ = zoom_level_to_milli(level).map_err(|_| EngineError::InvalidRequest)?;
        if !self.is_ready() {
            return Err(EngineError::NotReady);
        }
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.is_ready() {
            return Err(EngineError::NotReady);
        }
        st.pending_level = Some(level);
        let should_post = !st.scheduled;
        if should_post {
            st.scheduled = true;
        }
        Ok(should_post)
    }

    pub(in crate::registry) fn clear_scheduled(&self) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.scheduled = false;
    }

    pub(in crate::registry) fn clear_pending(&self) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.pending_level = None;
    }

    pub(in crate::registry) fn take_for_task(&self) -> Option<f64> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.scheduled = false;
        st.pending_level.take()
    }
}

pub(super) fn is_ux_event(event: &BrowserEvent) -> bool {
    matches!(
        event,
        BrowserEvent::CursorChanged(_)
            | BrowserEvent::TooltipChanged(_)
            | BrowserEvent::StatusMessageChanged(_)
            | BrowserEvent::FaviconUrlsChanged(_)
            | BrowserEvent::FullscreenModeChanged(_)
            | BrowserEvent::LoadingProgressChanged(_)
            | BrowserEvent::ConsoleMessage { .. }
            | BrowserEvent::ZoomLevelChanged(_)
            | BrowserEvent::AudioMutedChanged(_)
            | BrowserEvent::FocusTaken { .. }
            | BrowserEvent::GotFocus
            | BrowserEvent::HostShortcutTriggered { .. }
            | BrowserEvent::StartOutboundDrag(_)
            | BrowserEvent::OutboundDragCursorChanged(_)
            | BrowserEvent::AccessibilityTreeUpdated { .. }
            | BrowserEvent::AddressChanged(_)
            | BrowserEvent::PopupRequested(_)
    )
}

pub(super) fn should_buffer_view_event(event: &BrowserEvent) -> bool {
    match event {
        BrowserEvent::CaptureFailed(EngineError::Capture {
            kind: cef_rs_core::ports::CaptureFailureKind::DeviceRemoved,
            ..
        }) => true,
        BrowserEvent::StartOutboundDrag(_)
        | BrowserEvent::OutboundDragCursorChanged(_)
        | BrowserEvent::JsMessageReceived { .. }
        | BrowserEvent::BinaryMessageReceived { .. }
        | BrowserEvent::EvalCompleted { .. }
        | BrowserEvent::AccessibilityTreeUpdated { .. }
        | BrowserEvent::CaptureFailed(_)
        | BrowserEvent::PopupRequested(_)
        | BrowserEvent::FocusTaken { .. }
        | BrowserEvent::HostShortcutTriggered { .. }
        | BrowserEvent::AddressChanged(_) => false,
        _ => true,
    }
}
