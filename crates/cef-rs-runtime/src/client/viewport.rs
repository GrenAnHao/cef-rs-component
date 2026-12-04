use super::*;

pub(in crate::client) type MonitorRectPair = ((i32, i32, i32, i32), (i32, i32, i32, i32));

pub(in crate::client) const MAX_OSR_TEXTURE_DIMENSION: i32 =
    cef_rs_core::contracts::MAX_NATIVE_BOUND as i32;

#[derive(Clone, Copy)]
pub(in crate::client) struct ViewportInner {
    pub(in crate::client) viewport: Viewport,
    pub(in crate::client) parent_hwnd: Option<std::num::NonZeroUsize>,
    pub(in crate::client) client_offset_dip: (f32, f32),
    pub(in crate::client) screen_origin: Option<(i32, i32)>,
    pub(in crate::client) last_monitor: Option<MonitorRectPair>,
}

pub(crate) struct ViewportState {
    pub(in crate::client) inner: Mutex<ViewportInner>,
}

impl ViewportState {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(viewport: Viewport) -> Self {
        Self::new_with_parent(viewport, None)
    }

    pub(crate) fn new_with_parent(
        viewport: Viewport,
        parent_hwnd: Option<std::num::NonZeroUsize>,
    ) -> Self {
        Self {
            inner: Mutex::new(ViewportInner {
                viewport,
                parent_hwnd,
                client_offset_dip: (0.0, 0.0),
                screen_origin: None,
                last_monitor: None,
            }),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn snapshot(&self) -> (Viewport, Option<(i32, i32)>) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.viewport, guard.screen_origin)
    }

    pub(crate) fn set_client_offset(&self, x_dip: f32, y_dip: f32) -> bool {
        if !x_dip.is_finite() || !y_dip.is_finite() {
            return false;
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = (x_dip, y_dip);
        if guard.client_offset_dip == next {
            return false;
        }
        guard.client_offset_dip = next;
        true
    }

    pub(crate) fn get(&self) -> Viewport {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .viewport
    }

    pub(crate) fn set(&self, viewport: Viewport) {
        let (x_px, y_px) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.viewport = viewport;
            let Some(origin) = guard.screen_origin else {
                return;
            };
            origin
        };
        if let Some((m, w)) = monitor_screen_rects(x_px, y_px, viewport.scale) {
            let next_rects = ((m.x, m.y, m.width, m.height), (w.x, w.y, w.width, w.height));
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.viewport == viewport && guard.screen_origin == Some((x_px, y_px)) {
                guard.last_monitor = Some(next_rects);
            }
        }
    }

    pub(crate) fn set_screen_origin(&self, x_px: i32, y_px: i32) -> (bool, bool) {
        let (origin_changed, scale) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let next = Some((x_px, y_px));
            if guard.screen_origin == next {
                return (false, false);
            }
            guard.screen_origin = next;
            (true, guard.viewport.scale)
        };
        let next_monitor = monitor_screen_rects(x_px, y_px, scale)
            .map(|(m, w)| ((m.x, m.y, m.width, m.height), (w.x, w.y, w.width, w.height)));
        let monitor_changed = if let Some(next_rects) = next_monitor {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.screen_origin != Some((x_px, y_px)) {
                false
            } else {
                let changed = guard.last_monitor != Some(next_rects);
                if changed {
                    guard.last_monitor = Some(next_rects);
                }
                changed
            }
        } else {
            false
        };
        (origin_changed, monitor_changed)
    }

    pub(crate) fn screen_point(&self, view_x: i32, view_y: i32) -> Option<(i32, i32)> {
        let (viewport, parent_hwnd, client_offset_dip, origin) = {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                guard.viewport,
                guard.parent_hwnd,
                guard.client_offset_dip,
                guard.screen_origin,
            )
        };
        if let Some(hwnd) = parent_hwnd
            && viewport.scale.is_finite()
            && viewport.scale > 0.0
        {
            let client_x_f = ((view_x as f32 + client_offset_dip.0) * viewport.scale).round();
            let client_y_f = ((view_y as f32 + client_offset_dip.1) * viewport.scale).round();
            if client_x_f.is_finite()
                && client_y_f.is_finite()
                && client_x_f >= i32::MIN as f32
                && client_x_f <= i32::MAX as f32
                && client_y_f >= i32::MIN as f32
                && client_y_f <= i32::MAX as f32
                && let Some(screen_pt) =
                    crate::native_hwnd::client_to_screen(hwnd, client_x_f as i32, client_y_f as i32)
            {
                return Some(screen_pt);
            }
        }
        let (ox, oy) = origin?;
        let sx = ox.saturating_add((view_x as f32 * viewport.scale).round() as i32);
        let sy = oy.saturating_add((view_y as f32 * viewport.scale).round() as i32);
        Some((sx, sy))
    }
}

pub(in crate::client) fn monitor_screen_rects(
    origin_x: i32,
    origin_y: i32,
    scale: f32,
) -> Option<(Rect, Rect)> {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Win32Point {
        x: i32,
        y: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Win32Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: Win32Rect,
        rc_work: Win32Rect,
        dw_flags: u32,
    }
    #[allow(clashing_extern_declarations)]
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromPoint(pt: Win32Point, flags: u32) -> *mut std::ffi::c_void;
        fn GetMonitorInfoW(hmonitor: *mut std::ffi::c_void, lpmi: *mut MonitorInfo) -> i32;
    }
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let hmon = unsafe {
        MonitorFromPoint(
            Win32Point {
                x: origin_x,
                y: origin_y,
            },
            MONITOR_DEFAULTTONEAREST,
        )
    };
    if hmon.is_null() {
        return None;
    }
    let mut info = MonitorInfo {
        cb_size: std::mem::size_of::<MonitorInfo>() as u32,
        rc_monitor: Win32Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        rc_work: Win32Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        dw_flags: 0,
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) } == 0 {
        return None;
    }
    let to_cef = |r: Win32Rect| -> Rect {
        let x = (r.left as f32 / scale).round() as i32;
        let y = (r.top as f32 / scale).round() as i32;
        let width = ((r.right - r.left) as f32 / scale).round().max(1.0) as i32;
        let height = ((r.bottom - r.top) as f32 / scale).round().max(1.0) as i32;
        Rect {
            x,
            y,
            width,
            height,
        }
    };
    Some((to_cef(info.rc_monitor), to_cef(info.rc_work)))
}

/// Callback sizes are device pixels, whereas CEF view/popup rectangles are DIP.
/// This is a local target-size guard, not a native callback epoch identifier.
pub(crate) fn pixel_extent(width: i32, height: i32, scale: f32) -> Result<(u32, u32), FrameError> {
    if width <= 0 || height <= 0 || !scale.is_finite() || scale <= 0.0 {
        return Err(FrameError::InvalidDimensions);
    }
    // Fixed Chromium SizeF scales in float before ClampCeil. Widening the
    // already-rounded scale to f64 first miscomputes e.g. 10 * 1.1 as 12.
    let scaled_width = width as f32 * scale;
    let scaled_height = height as f32 * scale;
    // SizeF clamps trivial dimensions to zero; do not accept a viewport for
    // which the fixed native implementation cannot produce a positive frame.
    if scaled_width <= 8.0 * f32::EPSILON || scaled_height <= 8.0 * f32::EPSILON {
        return Err(FrameError::InvalidDimensions);
    }
    let w = scaled_width.ceil();
    let h = scaled_height.ceil();
    if !w.is_finite() || !h.is_finite() || w >= u32::MAX as f32 || h >= u32::MAX as f32 {
        return Err(FrameError::InvalidDimensions);
    }
    let (w, h) = (w as u32, h as u32);
    frame_len(w, h).ok_or(FrameError::InvalidDimensions)?;
    Ok((w, h))
}

pub(crate) fn new_frame_mailbox(
    browser: BrowserId,
    viewport: Viewport,
) -> Result<Arc<FrameMailbox>, FrameError> {
    let (width, height) = pixel_extent(viewport.width, viewport.height, viewport.scale)?;
    let mailbox = Arc::new(FrameMailbox::new(browser));
    mailbox.configure_view_with_scale(
        SurfaceBounds {
            x: 0,
            y: 0,
            width: viewport.width,
            height: viewport.height,
        },
        width,
        height,
        viewport.scale,
    )?;
    // Initial configuration precedes exposure to any reader. Do not leave an
    // armed but never-dispatched wake that would swallow the first real paint.
    let _ = mailbox.take_update();
    Ok(mailbox)
}
