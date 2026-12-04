use super::*;

pub(crate) struct PopupAndNavRoutingState {
    pub(in crate::client) popup_policy: AtomicU8,
    pub(in crate::client) view_attached: AtomicBool,
    pub(in crate::client) popup_ui_listener_active: AtomicBool,
    pub(in crate::client) extended_event_mask: AtomicU32,
    pub(in crate::client) popup_filter: Mutex<Option<PopupFilter>>,
    pub(in crate::client) navigation_filter: Mutex<Option<NavigationFilter>>,
    pub(in crate::client) drag_enter_filter: Mutex<Option<DragEnterFilter>>,
    pub(in crate::client) focus_filter: Mutex<Option<SetFocusFilter>>,
    pub(in crate::client) pre_key_filter: Mutex<Option<PreKeyFilter>>,
    pub(in crate::client) key_event_filter: Mutex<Option<KeyEventFilter>>,
    pub(in crate::client) protocol_execution_filter: Mutex<Option<ProtocolExecutionFilter>>,
    pub(in crate::client) browser_host_capabilities: Mutex<Option<HostCapabilities>>,
    pub(in crate::client) browser_resource_interceptor: Mutex<Option<Arc<dyn ResourceInterceptor>>>,
}

impl PopupAndNavRoutingState {
    pub(crate) fn new(policy: PopupPolicy) -> Self {
        Self {
            popup_policy: AtomicU8::new(policy as u8),
            view_attached: AtomicBool::new(false),
            popup_ui_listener_active: AtomicBool::new(false),
            extended_event_mask: AtomicU32::new(0),
            popup_filter: Mutex::new(None),
            navigation_filter: Mutex::new(None),
            drag_enter_filter: Mutex::new(None),
            focus_filter: Mutex::new(None),
            pre_key_filter: Mutex::new(None),
            key_event_filter: Mutex::new(None),
            protocol_execution_filter: Mutex::new(None),
            browser_host_capabilities: Mutex::new(None),
            browser_resource_interceptor: Mutex::new(None),
        }
    }

    pub(crate) fn set_popup_policy(&self, policy: PopupPolicy) {
        self.popup_policy.store(policy as u8, Ordering::Release);
    }

    pub(crate) fn popup_policy(&self) -> PopupPolicy {
        match self.popup_policy.load(Ordering::Acquire) {
            1 => PopupPolicy::Deny,
            2 => PopupPolicy::AllowNativePopup,
            3 => PopupPolicy::NavigateCurrentTab,
            _ => PopupPolicy::Auto,
        }
    }

    pub(crate) fn set_view_attached(&self, attached: bool) {
        self.view_attached.store(attached, Ordering::Release);
    }

    pub(crate) fn effective_popup_policy(&self) -> PopupPolicy {
        match self.popup_policy() {
            PopupPolicy::Auto => {
                if self.view_attached.load(Ordering::Acquire) {
                    PopupPolicy::AllowNativePopup
                } else {
                    PopupPolicy::Deny
                }
            }
            other => other,
        }
    }

    pub(crate) fn set_popup_ui_listener_active(&self, active: bool) {
        self.popup_ui_listener_active
            .store(active, Ordering::Release);
    }

    pub(crate) fn is_popup_ui_listener_active(&self) -> bool {
        self.popup_ui_listener_active.load(Ordering::Acquire)
    }

    pub(crate) fn set_extended_event_mask(&self, mask: u32) {
        self.extended_event_mask.store(mask, Ordering::Release);
    }

    pub(crate) fn extended_event_mask(&self) -> u32 {
        self.extended_event_mask.load(Ordering::Acquire)
    }

    pub(crate) fn set_popup_filter(&self, filter: Option<PopupFilter>) {
        *self
            .popup_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filter;
    }

    pub(crate) fn popup_filter(&self) -> Option<PopupFilter> {
        self.popup_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_navigation_filter(&self, filter: Option<NavigationFilter>) {
        *self
            .navigation_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filter;
    }

    pub(crate) fn navigation_filter(&self) -> Option<NavigationFilter> {
        self.navigation_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_drag_enter_filter(&self, filter: Option<DragEnterFilter>) {
        *self
            .drag_enter_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filter;
    }

    pub(crate) fn drag_enter_filter(&self) -> Option<DragEnterFilter> {
        self.drag_enter_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_focus_filter(&self, filter: Option<SetFocusFilter>) {
        *self
            .focus_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filter;
    }

    pub(crate) fn focus_filter(&self) -> Option<SetFocusFilter> {
        self.focus_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_pre_key_filter(&self, filter: Option<PreKeyFilter>) {
        *self
            .pre_key_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filter;
    }

    pub(crate) fn pre_key_filter(&self) -> Option<PreKeyFilter> {
        self.pre_key_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_key_event_filter(&self, filter: Option<KeyEventFilter>) {
        *self
            .key_event_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filter;
    }

    pub(crate) fn key_event_filter(&self) -> Option<KeyEventFilter> {
        self.key_event_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_protocol_execution_filter(&self, filter: Option<ProtocolExecutionFilter>) {
        *self
            .protocol_execution_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filter;
    }

    pub(crate) fn protocol_execution_filter(&self) -> Option<ProtocolExecutionFilter> {
        self.protocol_execution_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_browser_host_capabilities(&self, capabilities: Option<HostCapabilities>) {
        *self
            .browser_host_capabilities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = capabilities;
    }

    pub(crate) fn browser_host_capabilities(&self) -> Option<HostCapabilities> {
        self.browser_host_capabilities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_browser_resource_interceptor(
        &self,
        interceptor: Option<Arc<dyn ResourceInterceptor>>,
    ) {
        *self
            .browser_resource_interceptor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = interceptor;
    }

    pub(crate) fn browser_resource_interceptor(&self) -> Option<Arc<dyn ResourceInterceptor>> {
        self.browser_resource_interceptor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}
