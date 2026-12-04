use super::*;

struct FrameObservers {
    source: Mutex<Option<Arc<dyn cef_rs_core::ports::FrameSource>>>,
    wakes: std::sync::atomic::AtomicUsize,
    frames: std::sync::atomic::AtomicUsize,
    failures: std::sync::atomic::AtomicUsize,
}
impl cef_rs_core::ports::BrowserEventSink for FrameObservers {
    fn publish(
        &self,
        event: cef_rs_core::ports::BrowserEventEnvelope,
    ) -> cef_rs_core::ports::PublishResult {
        if matches!(event.event, BrowserEvent::CaptureFailed(_)) {
            self.failures.fetch_add(1, Ordering::Relaxed);
        }
        cef_rs_core::ports::PublishResult::Published
    }
}
impl FrameSink for FrameObservers {
    fn publish(&self, frame: cef_rs_core::ports::OwnedFrame) -> cef_rs_core::ports::PublishResult {
        // Re-enter read-only consumption from the actual observer routing:
        // no mailbox/registry lock may span this callback.
        let source = self.source.lock().unwrap();
        let latest = source.as_ref().unwrap().latest(frame.info.surface).unwrap();
        assert_eq!(latest.info, frame.info);
        assert!(Arc::ptr_eq(
            latest.cpu_pixels().unwrap(),
            frame.cpu_pixels().unwrap()
        ));
        self.frames.fetch_add(1, Ordering::Relaxed);
        // A refused observation tap cannot discard the Source's good slot.
        cef_rs_core::ports::PublishResult::Rejected
    }
}
impl UiDispatcher for FrameObservers {
    fn wake(&self) -> Result<(), cef_rs_core::ports::EngineError> {
        if let Some(source) = self.source.lock().unwrap().as_ref() {
            let _ = source.snapshot();
        }
        self.wakes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}
fn frame_fixture() -> (
    Arc<UiRegistry>,
    Arc<BrowserClientState>,
    Arc<FrameObservers>,
) {
    use cef_rs_core::contracts::*;
    let observers = Arc::new(FrameObservers {
        source: Mutex::new(None),
        wakes: std::sync::atomic::AtomicUsize::new(0),
        frames: std::sync::atomic::AtomicUsize::new(0),
        failures: std::sync::atomic::AtomicUsize::new(0),
    });
    let generation = RuntimeGeneration::new(1);
    let id = BrowserId::new(generation, 1);
    let viewport = Viewport {
        width: 2,
        height: 2,
        scale: 1.0,
    };
    let registry = UiRegistry::new(
        generation,
        observers.clone(),
        observers.clone(),
        observers.clone(),
        crate::executor::NativeAudit::new(),
    );
    registry
        .begin_create(
            id,
            BrowserConfig {
                initial_url: "data:text/html,fixture".into(),
                profile: None,
                render_preference: RenderPreference::SoftwareRequired,
                viewport,
                options: Default::default(),
            },
        )
        .unwrap();
    let policy = NativePolicy::new(
        Arc::new(
            crate::policy::CompiledPolicy::compile(&TrustedContentPolicy {
                allowed_origins: vec![],
                allow_embedded_data: true,
            })
            .unwrap(),
        ),
        Arc::downgrade(&registry),
    );
    let state = Arc::new(BrowserClientState::new(
        id,
        Arc::new(ViewportState::new(viewport)),
        registry.mailbox(id).unwrap(),
        observers.clone(),
        observers.clone(),
        Arc::downgrade(&registry),
        policy,
        "data:text/html,fixture",
    ));
    state.capture.prepare_adapter_test();
    *observers.source.lock().unwrap() = Some(registry.frame_source(id).unwrap());
    (registry, state, observers)
}

mod callbacks_and_input;
mod routing_and_lifecycle;
