use super::*;

wrap_render_handler! {
    pub(in crate::client) struct RuntimeRenderHandler {
        state: Arc<BrowserClientState>,
    }

    impl RenderHandler {
        fn accessibility_handler(&self) -> Option<AccessibilityHandler> {
            if self.state.options.accessibility_state == CefFeatureState::Disabled {
                return None;
            }
            Some(crate::accessibility::new_handler(
                self.state.browser,
                self.state.accessibility.clone(),
                self.state.registry.clone(),
                self.state.ui.clone(),
            ))
        }

        fn start_dragging(
            &self,
            browser: Option<&mut Browser>,
            drag_data: Option<&mut DragData>,
            allowed_ops: DragOperationsMask,
            x: i32,
            y: i32,
        ) -> i32 {
            if self.state.options.outbound_drag_policy == OutboundDragPolicy::Deny {
                #[cfg(feature = "test-support")]
                {
                    // Record only presence and ownership metadata, never DragData.
                    let thread = crate::executor::current_thread_id();
                    let active = self.state.active.load(Ordering::Acquire);
                    let arguments_present = browser.is_some() && drag_data.is_some();
                    let mut probes = self
                        .state
                        .frame_probe
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let denial = probes.outbound_drag_denial.get_or_insert_default();
                    denial.callbacks = denial.callbacks.saturating_add(1);
                    denial.thread = thread;
                    denial.active = active;
                    denial.arguments_present = arguments_present;
                }
                // CEF aborts the drag when we return false. No system drag loop or
                // embedder DragSource*Ended* calls are owed on this path.
                return 0;
            }
            if !self.state.active.load(Ordering::Acquire) {
                return 0;
            }
            let (Some(browser), Some(drag_data), Some(registry)) =
                (browser, drag_data, self.state.registry.upgrade())
            else {
                return 0;
            };
            let Some(host) = browser.host() else {
                return 0;
            };
            let scale = self.state.viewport.get().scale;
            let payload = crate::outbound_drag::extract_drag_payload(drag_data, scale);
            if payload.is_empty() {
                return 0;
            }
            let Some(cloned_drag_data) = ImplDragData::clone(drag_data) else {
                return 0;
            };
            cloned_drag_data.reset_file_contents();
            let mask = crate::outbound_drag::cef_mask_to_core(allowed_ops);
            i32::from(
                registry
                    .begin_outbound_drag_osr(
                        self.state.browser,
                        &host,
                        payload,
                        mask,
                        allowed_ops,
                        cloned_drag_data,
                        x,
                        y,
                    )
                    .is_ok(),
            )
        }

        fn update_drag_cursor(&self, _browser: Option<&mut Browser>, operation: DragOperationsMask) {
            if !self.state.active.load(Ordering::Acquire) {
                return;
            }
            let mask = crate::outbound_drag::cef_mask_to_core(operation);
            if let Some(registry) = self.state.registry.upgrade() {
                registry.update_drag_cursor(
                    self.state.browser,
                    mask,
                    self.state.options.outbound_drag_policy == OutboundDragPolicy::AllowAsync,
                );
            }
        }

        fn on_virtual_keyboard_requested(&self, _browser: Option<&mut Browser>, input_mode: TextInputMode) {
            if let Some(registry) = self.state.registry.upgrade() {
                registry.set_accepts_text(self.state.browser, input_mode != TextInputMode::NONE);
            }
        }

        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            let Some(rect) = rect else { return };
            let viewport = self.state.viewport.get();
            *rect = Rect { x: 0, y: 0, width: viewport.width, height: viewport.height };
        }

        fn screen_point(
            &self,
            _browser: Option<&mut Browser>,
            view_x: ::std::os::raw::c_int,
            view_y: ::std::os::raw::c_int,
            screen_x: Option<&mut ::std::os::raw::c_int>,
            screen_y: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            if !self.state.active.load(Ordering::Acquire) {
                return 0;
            }
            let Some((sx, sy)) = self.state.viewport.screen_point(view_x, view_y) else {
                return 0;
            };
            if let Some(out_x) = screen_x {
                *out_x = sx;
            }
            if let Some(out_y) = screen_y {
                *out_y = sy;
            }
            1
        }

        fn screen_info(
            &self,
            _browser: Option<&mut Browser>,
            screen_info: Option<&mut ScreenInfo>,
        ) -> ::std::os::raw::c_int {
            let Some(screen_info) = screen_info else { return 0 };
            let viewport = self.state.viewport.get();
            screen_info.device_scale_factor = viewport.scale;
            screen_info.depth = 32;
            screen_info.depth_per_component = 8;
            if let Some((ox, oy)) = self.state.viewport.screen_point(0, 0)
                && let Some((monitor_rect, work_rect)) =
                    monitor_screen_rects(ox, oy, viewport.scale)
            {
                screen_info.rect = monitor_rect;
                screen_info.available_rect = work_rect;
            } else {
                let view = Rect { x: 0, y: 0, width: viewport.width, height: viewport.height };
                screen_info.rect = view.clone();
                screen_info.available_rect = view;
            }
            1
        }

        fn on_popup_show(&self, _browser: Option<&mut Browser>, show: i32) {
            if !self.state.active.load(Ordering::Acquire) { return; }
            match self.state.store.set_popup_visible(show != 0) {
                Ok(wake) => wake_frames(&self.state.store, &self.state.ui, wake),
                Err(error) => self.report_capture_failure(error),
            }
        }

        fn on_popup_size(&self, _browser: Option<&mut Browser>, rect: Option<&Rect>) {
            if !self.state.active.load(Ordering::Acquire) { return; }
            let Some(rect) = rect else { return; };
            if let Err(error) = self.state.set_popup_bounds(SurfaceBounds {
                x: rect.x, y: rect.y, width: rect.width, height: rect.height,
            }) { self.report_capture_failure(error); }
        }

        /// Copies the borrowed range/rectangle list into bounded owned geometry.
        /// The last rectangle is not treated as the caret; the range is kept as
        /// reported. No text, host UI object or window handle crosses this boundary,
        /// and the only notification is the original capacity-one wake.
        fn on_ime_composition_range_changed(
            &self,
            _browser: Option<&mut Browser>,
            selected_range: Option<&Range>,
            character_bounds: Option<&[Rect]>,
        ) {
            // Only the CEF UI sequence may publish geometry, and a callback that
            // lands after OnBeforeClose is dropped rather than reviving a closed
            // instance. Unit tests drive the same body without a CEF UI thread;
            // release builds always require the real qualification.
            if !ime_callback_qualified(&self.state) || !self.state.active.load(Ordering::Acquire) {
                return;
            }
            let Some(registry) = self.state.registry.upgrade() else { return };
            let range = selected_range.map(|range| Utf16Range {
                start: range.from,
                end: range.to,
            });
            let bounds = match character_bounds {
                None => ImeReportedBounds::Missing,
                Some(bounds) => {
                    let mut next = bounds.iter();
                    ImeReportedBounds::from_reported(bounds.len(), || {
                        next.next().map(|rect| ImeRect {
                            x: rect.x,
                            y: rect.y,
                            width: rect.width,
                            height: rect.height,
                        })
                    })
                }
            };
            let _ = registry.observe_ime(self.state.browser, range, bounds);
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            element_type: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: ::std::os::raw::c_int,
            height: ::std::os::raw::c_int,
        ) {
            if !self.state.active.load(Ordering::Acquire) { return; }
            let surface = if element_type == PaintElementType::VIEW {
                SurfaceKind::View
            } else if element_type == PaintElementType::POPUP {
                SurfaceKind::Popup
            } else { return; };
            if buffer.is_null() || width < 0 || height < 0 {
                self.report_capture_failure(FrameError::InvalidDimensions);
                return;
            }
            if width == 0
                || height == 0
                || width > MAX_OSR_TEXTURE_DIMENSION
                || height > MAX_OSR_TEXTURE_DIMENSION
            {
                return;
            }
            let (width, height) = (width as u32, height as u32);
            let Some(length) = frame_len(width, height) else {
                self.report_capture_failure(FrameError::InvalidDimensions);
                return;
            };
            let token = match self.state.store.capture_token(surface, width, height) {
                Ok(token) => token,
                Err(error) => { self.report_capture_failure(error); return; }
            };
            #[cfg(feature="test-support")]
            if surface==SurfaceKind::View && !self.state.frame_probe_gate(token.generation(),width,height) {return;}
            // SAFETY: fixed CEF guarantees the whole width*height*4 BGRA buffer
            // for this callback. Only the synchronous copy reads the borrowed
            // bytes; both mailbox and observer receive budget-owned pixels.
            let pixels = unsafe { std::slice::from_raw_parts(buffer, length) };
            let copy_started = std::time::Instant::now();
            #[cfg(feature="test-support")]
            let captured = self.state.capture_fault_probe(surface, "Software", |inject| {
                // Keep the original CEF buffer borrow intact; the tested copy
                // sees one fewer byte and must reject without publishing.
                let input = if inject { &pixels[..pixels.len() - 1] } else { pixels };
                self.state.capture.software(token.info(), input)
            });
            #[cfg(not(feature="test-support"))]
            let captured = self.state.capture.software(token.info(), pixels);
            let copy_us = copy_started.elapsed().as_micros() as u64;
            let frame = match captured {
                Ok(frame) => frame,
                Err(error) => { self.report_engine_failure(error); return; }
            };
            if let Err(error) = self.state.frame_sink.publish_checked(frame) {
                self.report_capture_failure(error);
                return;
            }
            if !self.state.first_frame_logged.swap(true, Ordering::AcqRel) {
                eprintln!(
                    "[cef-rs] First frame active path: CpuPaint (Software OSR) browser={:?} size={}x{} copy_us={}",
                    self.state.browser, width, height, copy_us
                );
            }
            if frame_stats_enabled() {
                let count = self.state.frame_stats_count.fetch_add(1, Ordering::AcqRel) + 1;
                let total_us =
                    self.state.frame_stats_copy_us_sum.fetch_add(copy_us, Ordering::AcqRel)
                        + copy_us;
                if count == 1 || count.is_multiple_of(60) {
                    eprintln!(
                        "[cef-rs] Frame stats (CpuPaint): browser={:?} frames={} last_copy_us={} avg_copy_us={}",
                        self.state.browser,
                        count,
                        copy_us,
                        total_us / count
                    );
                }
            }
            if let Some(registry) = self.state.registry.upgrade() {
                registry.note_software_frame();
            }
        }

        fn on_accelerated_paint(
            &self,
            _browser: Option<&mut Browser>,
            element_type: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            info: Option<&AcceleratedPaintInfo>,
        ) {
            if !self.state.active.load(Ordering::Acquire) { return; }
            let surface = if element_type == PaintElementType::VIEW { SurfaceKind::View }
                else if element_type == PaintElementType::POPUP { SurfaceKind::Popup }
                else { return; };
            let Some(info) = info else {
                self.report_capture_failure(FrameError::InvalidDimensions); return;
            };
            let coded = &info.extra.coded_size;
            let vis = &info.extra.visible_rect;
            if coded.width == 0
                || coded.height == 0
                || vis.width == 0
                || vis.height == 0
                || coded.width > MAX_OSR_TEXTURE_DIMENSION
                || coded.height > MAX_OSR_TEXTURE_DIMENSION
                || vis.width > MAX_OSR_TEXTURE_DIMENSION
                || vis.height > MAX_OSR_TEXTURE_DIMENSION
            {
                return;
            }
            if let Err(error) = crate::capture::validate_accelerated(info) {
                #[cfg(feature = "test-support")]
                {
                    if matches!(
                        &error,
                        cef_rs_core::ports::EngineError::Capture {
                            kind: cef_rs_core::ports::CaptureFailureKind::IncompleteFrame,
                            ..
                        }
                    ) {
                        // The pure validator has not mutated Source. Observe only
                        // this refusal path, never prolong old pixels on success.
                        let before = (
                            self.state.store.snapshot(),
                            self.state.recovery.diagnostics(),
                            self.state.capture.diagnostics(),
                        );
                        let after = self.state.store.snapshot();
                        let recovery = self.state.recovery.diagnostics();
                        let capture = self.state.capture.diagnostics();
                        let identity = |frame: &Arc<cef_rs_core::ports::OwnedFrame>| {
                            (
                                frame.info.surface_generation,
                                frame.info.sequence,
                                frame.info.width,
                                frame.info.height,
                            )
                        };
                        let rect = |r: &cef::Rect| (r.x, r.y, r.width, r.height);
                        let witness = crate::test_support::NativeFrameRejection {
                            browser: format!("{:?}", self.state.browser),
                            surface: if surface == SurfaceKind::View { "View" } else { "Popup" },
                            thread: crate::executor::current_thread_id(),
                            failure_ordinal: before.2.failures.saturating_add(1),
                            frame_sha256: before.0.view.frame.as_ref().and_then(|frame| {
                                frame.cpu_pixels().map(|px| {
                                    use sha2::Digest as _;
                                    format!("{:x}", sha2::Sha256::digest(px.as_slice()))
                                })
                            }),
                            coded: (info.extra.coded_size.width, info.extra.coded_size.height),
                            visible: rect(&info.extra.visible_rect),
                            content: rect(&info.extra.content_rect),
                            source_generation_before: before.0.view.generation,
                            source_generation_after: after.view.generation,
                            frame_before: before.0.view.frame.as_ref().map(identity),
                            frame_after: after.view.frame.as_ref().map(identity),
                            same_frame: match (&before.0.view.frame, &after.view.frame) {
                                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                                (None, None) => true,
                                _ => false,
                            },
                            recovery_status_before: before.1.status,
                            recovery_status_after: recovery.status,
                            target_generation: before.1.generation,
                            target: (before.1.expected_width, before.1.expected_height),
                            acks_before: before.1.acks,
                            acks_after: recovery.acks,
                            native_io_before: (
                                before.2.opens,
                                before.2.copies,
                                before.2.maps,
                                before.2.unmaps,
                            ),
                            native_io_after: (
                                capture.opens,
                                capture.copies,
                                capture.maps,
                                capture.unmaps,
                            ),
                        };
                        let mut probe = self
                            .state
                            .frame_probe
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if probe.native_rejections.len() < 32 {
                            probe.native_rejections.push(witness);
                        } else {
                            probe.native_rejections_overflow = true;
                        }
                    }
                    self.report_engine_failure(error);
                    return;
                }
                #[cfg(not(feature = "test-support"))]
                {
                    if matches!(
                        &error,
                        cef_rs_core::ports::EngineError::Capture {
                            kind: cef_rs_core::ports::CaptureFailureKind::IncompleteFrame,
                            code: None,
                        }
                    ) {
                        // Drop Chromium's transient letterboxed intermediate texture silently so
                        // external callers keep the previous complete frame without fault noise.
                        return;
                    }
                    self.report_engine_failure(error);
                    return;
                }
            }
            let rect = &info.extra.visible_rect;
            let token = match self.state.store.capture_token(surface, rect.width as u32, rect.height as u32) {
                Ok(token) => token,
                Err(error) => { self.report_capture_failure(error); return; }
            };
            #[cfg(feature="test-support")]
            if surface==SurfaceKind::View && !self.state.frame_probe_gate(token.generation(),token.width(),token.height()) {return;}
            // Zero-CPU-copy capture copies on the CEF UI thread into the owned triple-buffered
            // shared texture pool; `Flush()` completes before `Slot` lease publication.
            let use_shared_pool = self.state.options.accelerated_osr;
            let copy_us = std::cell::Cell::new(0u64);
            #[cfg(feature="test-support")]
            let captured = self.state.capture_fault_probe(surface, "D3d11", |inject| {
                if inject {
                    self.state.capture.accelerated_after_map_probe(token.info(), info)
                } else if use_shared_pool {
                    self.state
                        .capture
                        .accelerated_shared(token.info(), info, || {
                            self.state.store.try_reclaim_unconsumed_gpu_slot(surface)
                        })
                        .map(|(frame, us)| {
                            copy_us.set(us);
                            frame
                        })
                } else {
                    self.state.capture.accelerated(token.info(), info)
                }
            });
            #[cfg(not(feature="test-support"))]
            let captured = if use_shared_pool {
                self.state
                    .capture
                    .accelerated_shared(token.info(), info, || {
                        self.state.store.try_reclaim_unconsumed_gpu_slot(surface)
                    })
                    .map(|(frame, us)| {
                        copy_us.set(us);
                        frame
                    })
            } else {
                self.state.capture.accelerated(token.info(), info)
            };
            let copy_us = copy_us.get();
            let frame = match captured {
                Ok(frame) => frame,
                Err(cef_rs_core::ports::EngineError::Capture {
                    kind: cef_rs_core::ports::CaptureFailureKind::Busy,
                    ..
                }) => {
                    // All pooled GPU slots are transiently busy between producer and UI;
                    // drop this intermediate frame rather than raising a fatal Browser fault.
                    return;
                }
                Err(error) => { self.report_engine_failure(error); return; }
            };
            let gpu_meta = frame.gpu_texture().map(|gpu| {
                (
                    gpu.slot_index,
                    gpu.generation,
                    gpu.is_nt_handle,
                    gpu.keyed_mutex_key.is_some(),
                    gpu.width,
                    gpu.height,
                )
            });
            if let Err(error) = self.state.frame_sink.publish_checked(frame) {
                self.report_capture_failure(error); return;
            }
            if let Some((slot_index, pool_gen, is_nt, has_km, width, height)) = gpu_meta {
                if !self.state.first_frame_logged.swap(true, Ordering::AcqRel) {
                    eprintln!(
                        "[cef-rs] First frame active path: AcceleratedPaint (D3D11 Shared Texture) browser={:?} size={}x{} slot={} pool_gen={} nt_handle={} keyed_mutex={} copy_us={}",
                        self.state.browser, width, height, slot_index, pool_gen, is_nt, has_km, copy_us
                    );
                }
                if frame_stats_enabled() {
                    let count = self.state.frame_stats_count.fetch_add(1, Ordering::AcqRel) + 1;
                    let total_us =
                        self.state.frame_stats_copy_us_sum.fetch_add(copy_us, Ordering::AcqRel)
                            + copy_us;
                    if count == 1 || count.is_multiple_of(60) {
                        eprintln!(
                            "[cef-rs] Frame stats (AcceleratedPaint): browser={:?} frames={} size={}x{} pool_gen={} last_copy_us={} avg_copy_us={}",
                            self.state.browser,
                            count,
                            width,
                            height,
                            pool_gen,
                            copy_us,
                            total_us / count
                        );
                    }
                }
            }
            if let Some(registry) = self.state.registry.upgrade() { registry.note_d3d11_frame(); }
        }
    }
}

/// Real UI-sequence qualification for adapter callbacks. CEF invokes render
/// handlers on its UI thread, so anything else is a stale/foreign call and must
/// not publish geometry. Only unit fixtures opt out, through a test-only flag
/// that has no production constructor.
pub(in crate::client) fn ime_callback_qualified(state: &BrowserClientState) -> bool {
    #[cfg(test)]
    if state.ime_adapter_test.load(Ordering::Acquire) {
        return true;
    }
    let _ = state;
    cef::currently_on(ThreadId::UI) != 0
}

impl RuntimeRenderHandler {
    pub(in crate::client) fn report_engine_failure(&self, error: cef_rs_core::ports::EngineError) {
        // A callback already in flight can observe main-thread abandon. This
        // is terminal cancellation, not a new capture fault after Source close.
        if error == cef_rs_core::ports::EngineError::Closed {
            return;
        }
        self.state.capture.record_failure(&error);
        if let Some(registry) = self.state.registry.upgrade() {
            registry.capture_failed(self.state.browser, error);
        }
    }

    pub(in crate::client) fn report_capture_failure(&self, error: FrameError) {
        // Expected stale/hidden/closed deliveries must not resurrect a terminal
        // Browser or turn cancellation into an unrelated Runtime failure.
        if matches!(
            error,
            FrameError::Hidden | FrameError::Closed | FrameError::StaleGeneration
        ) {
            return;
        }
        self.report_engine_failure(crate::capture::frame_error(error));
    }
}
