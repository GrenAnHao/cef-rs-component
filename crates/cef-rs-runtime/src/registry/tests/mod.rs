use super::*;
use crate::attachment::BrowserAttachment;
use cef_rs_core::ime::{ImeRect, ImeRejection, ImeStatus, MAX_IME_CHARACTER_BOUNDS};
use cef_rs_core::ports::{BrowserHandle, OwnedFrame};
use std::sync::Mutex as StdMutex;

#[derive(Default)]
struct Sinks {
    events: StdMutex<Vec<BrowserEvent>>,
}
impl BrowserEventSink for Sinks {
    fn publish(&self, envelope: BrowserEventEnvelope) -> PublishResult {
        self.events.lock().unwrap().push(envelope.event);
        PublishResult::Published
    }
}
impl FrameSink for Sinks {
    fn publish(&self, _frame: OwnedFrame) -> PublishResult {
        PublishResult::Published
    }
}
impl UiDispatcher for Sinks {
    fn wake(&self) -> Result<(), EngineError> {
        Ok(())
    }
}

/// Same owned sinks plus a wake counter, so an IME update can be proven to
/// notify the host without any frame or pump.
#[derive(Default)]
struct ImeSinks {
    events: StdMutex<Vec<BrowserEvent>>,
    wakes: std::sync::atomic::AtomicUsize,
    registry: StdMutex<Weak<UiRegistry>>,
    on_wake: StdMutex<Option<Box<dyn FnOnce() + Send>>>,
}
impl BrowserEventSink for ImeSinks {
    fn publish(&self, envelope: BrowserEventEnvelope) -> PublishResult {
        self.events.lock().unwrap().push(envelope.event);
        PublishResult::Published
    }
}
impl FrameSink for ImeSinks {
    fn publish(&self, _frame: OwnedFrame) -> PublishResult {
        PublishResult::Published
    }
}
impl UiDispatcher for ImeSinks {
    fn wake(&self) -> Result<(), EngineError> {
        if let Some(registry) = self.registry.lock().unwrap().upgrade() {
            assert!(
                registry.state.try_lock().is_ok(),
                "IME wake held the registry lock"
            );
        }
        self.wakes.fetch_add(1, Ordering::AcqRel);
        let on_wake = self.on_wake.lock().unwrap().take();
        if let Some(on_wake) = on_wake {
            on_wake();
        }
        Ok(())
    }
}

fn ime_registry() -> (Arc<UiRegistry>, Arc<ImeSinks>) {
    let sinks = Arc::new(ImeSinks::default());
    let registry = UiRegistry::new(
        RuntimeGeneration::new(1),
        sinks.clone(),
        sinks.clone(),
        sinks.clone(),
        NativeAudit::new(),
    );
    *sinks.registry.lock().unwrap() = Arc::downgrade(&registry);
    (registry, sinks)
}

fn ime_rect(x: i32, y: i32, width: i32, height: i32) -> ImeRect {
    ImeRect {
        x,
        y,
        width,
        height,
    }
}

fn registry() -> (Arc<UiRegistry>, Arc<Sinks>) {
    let sinks = Arc::new(Sinks::default());
    let registry = UiRegistry::new(
        RuntimeGeneration::new(1),
        sinks.clone(),
        sinks.clone(),
        sinks.clone(),
        NativeAudit::new(),
    );
    (registry, sinks)
}

fn config() -> BrowserConfig {
    BrowserConfig {
        initial_url: "data:text/html,fixture".into(),
        profile: None,
        render_preference: RenderPreference::SoftwareRequired,
        viewport: cef_rs_core::contracts::Viewport {
            width: 320,
            height: 240,
            scale: 1.0,
        },
        options: Default::default(),
    }
}

fn registry_with_posting(
    accept: bool,
) -> (
    Arc<UiRegistry>,
    Arc<Sinks>,
    Arc<StdMutex<Vec<TaskPayload>>>,
    Arc<Executor>,
) {
    let (registry, sinks) = registry();
    let executor = Executor::new(registry.runtime_generation(), &registry, NativeAudit::new());
    registry.attach_executor(&executor);
    let posted = Arc::new(StdMutex::new(Vec::new()));
    let observed = posted.clone();
    executor.set_test_post(Arc::new(move |payload| {
        if accept {
            observed.lock().unwrap().push(payload.clone());
        }
        accept
    }));
    (registry, sinks, posted, executor)
}

fn alive(registry: &UiRegistry, id: BrowserId) {
    registry.begin_create(id, config()).unwrap();
    registry
        .lock()
        .browsers
        .get_mut(&id)
        .unwrap()
        .session
        .after_created();
    registry.mark_created_reported(id);
}

mod auxiliary_and_frames;
mod commands_and_attachments;
mod dialogs_and_navigation;
mod fast_paths;
mod ime_and_close;
mod input_and_lifecycle;

fn close_prompt_cut_in_test(registry: &UiRegistry, browser: BrowserId) -> Option<ClosePromptCut> {
    let (cut, force) = registry.before_unload_status(browser).unwrap();
    assert!(!force && cut.is_some());
    cut
}

fn cancel_graceful_in_test(registry: &UiRegistry, browser: BrowserId) {
    let request = registry
        .dialogs
        .insert_test(
            browser,
            close_prompt_cut_in_test(registry, browser),
            std::time::Instant::now(),
            Box::new(|allow| assert!(!allow)),
        )
        .ok()
        .unwrap();
    registry.answer_before_unload(request, false).unwrap();
}

fn admit_queued_close_in_test(registry: &UiRegistry, payload: &TaskPayload) {
    let TaskPayload::Close {
        browser,
        mode,
        ticket: Some(ticket),
    } = payload
    else {
        panic!("caller ticket missing from the actual queued Close")
    };
    registry.close_now_inner(
        *browser,
        *mode,
        Some(ticket),
        #[cfg(feature = "test-support")]
        None,
    );
}
