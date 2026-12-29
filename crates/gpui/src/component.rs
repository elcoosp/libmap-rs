use std::cell::{Cell, RefCell};
use std::rc::Rc;

use nsh_core::JsonValue;
use nsh_map::TILE_ERROR_EVENT;
use nsh_map::bridge::{
    PendingBridgeQueue, build_native_map_html, format_command_js, format_set_prop_js, parse_bridge_message,
};
use nsh_platform_gpui::gpui::{
    AnyElement, App, Bounds, IntoElement, ParentElement, Pixels, Styled, Window, canvas, div, px, rgb,
};
use nsh_platform_gpui::{ComponentContext, NativeComponent};
#[cfg(not(target_os = "linux"))]
use wry::dpi::{LogicalPosition, LogicalSize};
#[cfg(target_os = "linux")]
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::{PageLoadEvent, Rect};

#[cfg(target_os = "linux")]
mod linux {
    use std::cell::Cell;
    use std::time::Duration;

    use gtk::prelude::WidgetExt as _;
    use nsh_platform_gpui::gpui::{App, Window};
    use wry::WebViewExtUnix as _;
    use wry::raw_window_handle::{
        HandleError, HasWindowHandle, RawWindowHandle, WindowHandle, XlibWindowHandle,
    };

    const GTK_POLL: Duration = Duration::from_millis(16);

    thread_local! {
        static GTK: Cell<bool> = const { Cell::new(false) };
        static LIVE: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn made() {
        LIVE.set(LIVE.get() + 1);
    }

    pub(super) fn gone() {
        LIVE.set(LIVE.get().saturating_sub(1));
    }

    fn ensure_gtk(cx: &mut App) -> Result<(), String> {
        if GTK.get() {
            return Ok(());
        }
        if !gtk::is_initialized_main_thread() {
            gtk::gdk::set_allowed_backends("x11");
            gtk::init().map_err(|e| format!("GTK did not start: {e}"))?;
        }
        GTK.set(true);
        cx.spawn(async move |cx| {
            loop {
                while gtk::events_pending() {
                    gtk::main_iteration_do(false);
                }
                if LIVE.get() == 0 {
                    GTK.set(false);
                    break;
                }
                cx.background_executor().timer(GTK_POLL).await;
            }
        })
        .detach();
        Ok(())
    }

    struct X11Parent(XlibWindowHandle);

    impl X11Parent {
        fn from_raw(handle: RawWindowHandle) -> Option<Self> {
            match handle {
                RawWindowHandle::Xcb(handle) => {
                    let mut xlib = XlibWindowHandle::new(handle.window.get().into());
                    xlib.visual_id = handle.visual_id.map_or(0, |id| id.get().into());
                    Some(Self(xlib))
                },
                RawWindowHandle::Xlib(handle) => Some(Self(handle)),
                _ => None,
            }
        }
    }

    impl HasWindowHandle for X11Parent {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            // SAFETY: The parent X11 window belongs to GPUI's live `Window` and outlives this child WebView.
            Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Xlib(self.0)) })
        }
    }

    pub(super) fn build(
        builder: wry::WebViewBuilder<'_>,
        window: &Window,
        cx: &mut App,
    ) -> Result<wry::WebView, String> {
        let raw = HasWindowHandle::window_handle(window)
            .map(|h| h.as_raw())
            .map_err(|e| e.to_string())?;
        let Some(parent) = X11Parent::from_raw(raw) else {
            return Err(
                "WebKitGTK requires an X11 or Xwayland window on Linux; unset WAYLAND_DISPLAY or use mode=\"raster\""
                    .to_owned(),
            );
        };
        ensure_gtk(cx)?;
        builder.build_as_child(&parent).map_err(|e| e.to_string())
    }

    pub(super) fn match_scale(webview: &wry::WebView, scale: f32) {
        let gdk = webview.webview().scale_factor().max(1);
        let _ = webview.zoom(f64::from(scale.max(0.5)) / f64::from(gdk));
    }
}

#[cfg(windows)]
mod windows_parent {
    use wry::raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, WindowHandle};

    pub(super) struct Parent(pub(super) RawWindowHandle);

    impl HasWindowHandle for Parent {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            // SAFETY: The parent HWND belongs to GPUI's live window on the main thread;
            // the async build checks `state.alive` before and after `build_as_child`.
            Ok(unsafe { WindowHandle::borrow_raw(self.0) })
        }
    }
}

#[cfg(any(windows, test))]
struct BuildingGuard(Rc<SharedState>);

#[cfg(any(windows, test))]
impl Drop for BuildingGuard {
    fn drop(&mut self) {
        self.0.building.set(false);
    }
}

#[cfg(any(windows, test))]
fn begin_guarded_build(state: &Rc<SharedState>) -> Option<BuildingGuard> {
    if state.building.replace(true) {
        return None;
    }
    Some(BuildingGuard(Rc::clone(state)))
}

struct SharedState {
    webview: RefCell<Option<wry::WebView>>,
    pending_ops: RefCell<PendingBridgeQueue>,
    clip_bounds: Cell<Option<Bounds<Pixels>>>,
    error: RefCell<Option<String>>,
    #[cfg(any(windows, test))]
    building: Cell<bool>,
    loaded: Cell<bool>,
    alive: Cell<bool>,
}

impl SharedState {
    fn flush_pending(&self) {
        if !self.alive.get() || !self.loaded.get() {
            return;
        }
        let webview = self.webview.borrow();
        let Some(view) = webview.as_ref() else {
            return;
        };
        let scripts = self.pending_ops.borrow_mut().drain_scripts();
        for script in &scripts {
            let _ = view.evaluate_script(script);
        }
    }

    fn record_error(&self, context: &ComponentContext, message: String) {
        self.pending_ops.borrow_mut().clear();
        context.emit(
            TILE_ERROR_EVENT,
            serde_json::json!({
                "url": "webview",
                "message": message
            }),
        );
        *self.error.borrow_mut() = Some(message);
    }

    fn take_visible_placement(&self, bounds: Option<Bounds<Pixels>>) -> Option<Bounds<Pixels>> {
        let clip = self.clip_bounds.take();
        resolve_visible_placement(bounds, clip)
    }
}

fn resolve_visible_placement(
    bounds: Option<Bounds<Pixels>>,
    clip: Option<Bounds<Pixels>>,
) -> Option<Bounds<Pixels>> {
    let bounds = bounds?;
    let mask = clip?;
    let effective = bounds.intersect(&mask);
    (effective.size.width > px(0.0) && effective.size.height > px(0.0)).then_some(effective)
}

fn make_webview_builder(state: &Rc<SharedState>, ctx: ComponentContext) -> wry::WebViewBuilder<'static> {
    let weak_state = Rc::downgrade(state);
    wry::WebViewBuilder::new()
        .with_visible(false)
        .with_html(build_native_map_html())
        .with_on_page_load_handler(move |event, _| {
            if matches!(event, PageLoadEvent::Finished)
                && let Some(state) = weak_state.upgrade()
            {
                state.loaded.set(true);
                state.flush_pending();
            }
        })
        .with_ipc_handler(move |req| {
            if let Some((name, data)) = parse_bridge_message(req.body()) {
                ctx.emit(&name, data);
            }
        })
}

pub(crate) struct GpuiMapView {
    context: ComponentContext,
    state: Rc<SharedState>,
    placed: Option<(f32, f32, f32, f32, f32)>,
    #[cfg(target_os = "linux")]
    scale_factor: f32,
    #[cfg(target_os = "linux")]
    applied_scale: f32,
}

impl GpuiMapView {
    pub(crate) fn new(context: ComponentContext) -> Self {
        Self {
            context,
            state: Rc::new(SharedState {
                webview: RefCell::new(None),
                pending_ops: RefCell::new(PendingBridgeQueue::default()),
                clip_bounds: Cell::new(None),
                error: RefCell::new(None),
                #[cfg(any(windows, test))]
                building: Cell::new(false),
                loaded: Cell::new(false),
                alive: Cell::new(true),
            }),
            placed: None,
            #[cfg(target_os = "linux")]
            scale_factor: 1.0,
            #[cfg(target_os = "linux")]
            applied_scale: 0.0,
        }
    }

    #[cfg(windows)]
    fn build(&mut self, window: &Window, cx: &mut App) {
        use wry::raw_window_handle::HasWindowHandle;

        let Some(guard) = begin_guarded_build(&self.state) else {
            return;
        };
        let raw = match HasWindowHandle::window_handle(window) {
            Ok(handle) => handle.as_raw(),
            Err(err) => {
                drop(guard);
                self.state.record_error(&self.context, err.to_string());
                return;
            },
        };
        let state = Rc::clone(&self.state);
        let ctx = self.context.clone();
        // Run WebView2 controller creation outside GPUI's `AppCell` prepaint borrow so
        // Win32 message pumping inside `build_as_child` cannot re-enter `AppCell`.
        cx.spawn(async move |_cx| {
            let _guard = guard;
            if !state.alive.get() || state.webview.borrow().is_some() || state.error.borrow().is_some() {
                return;
            }
            let builder = make_webview_builder(&state, ctx.clone());
            let parent = windows_parent::Parent(raw);
            let built = builder.build_as_child(&parent).map_err(|e| e.to_string());
            if !state.alive.get() || state.webview.borrow().is_some() {
                drop(built);
                return;
            }
            match built {
                Ok(view) => {
                    *state.webview.borrow_mut() = Some(view);
                    if state.loaded.get() {
                        state.flush_pending();
                    }
                    ctx.redraw();
                },
                Err(err) => {
                    state.record_error(&ctx, err);
                    ctx.redraw();
                },
            }
        })
        .detach();
    }

    #[cfg(not(windows))]
    fn build(&mut self, window: &Window, cx: &mut App) {
        let builder = make_webview_builder(&self.state, self.context.clone());

        #[cfg(target_os = "linux")]
        let built = linux::build(builder, window, cx);
        #[cfg(not(target_os = "linux"))]
        let built = {
            let _ = cx;
            builder.build_as_child(window).map_err(|e| e.to_string())
        };

        match built {
            Ok(view) => {
                #[cfg(target_os = "linux")]
                {
                    linux::made();
                    linux::match_scale(&view, self.scale_factor);
                    self.applied_scale = self.scale_factor;
                }
                *self.state.webview.borrow_mut() = Some(view);
                if self.state.loaded.get() {
                    self.state.flush_pending();
                }
                self.placed = None;
            },
            Err(err) => {
                self.state.record_error(&self.context, err);
            },
        }
    }
}

impl Drop for GpuiMapView {
    fn drop(&mut self) {
        self.state.alive.set(false);
        self.state.loaded.set(false);
        self.state.clip_bounds.set(None);
        self.state.pending_ops.borrow_mut().clear();
        let had_view = self.state.webview.borrow_mut().take().is_some();
        #[cfg(target_os = "linux")]
        if had_view {
            linux::gone();
        }
        #[cfg(not(target_os = "linux"))]
        let _ = had_view;
    }
}

impl NativeComponent for GpuiMapView {
    fn render(&mut self, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        #[cfg(target_os = "linux")]
        {
            let scale = window.scale_factor();
            self.scale_factor = scale;
            if (self.applied_scale - scale).abs() > f32::EPSILON
                && let Some(view) = self.state.webview.borrow().as_ref()
            {
                linux::match_scale(view, scale);
                self.applied_scale = scale;
            }
        }
        if self.state.webview.borrow().is_none() && self.state.error.borrow().is_none() {
            self.build(window, cx);
        }
        let error = self.state.error.borrow().clone();
        match error {
            Some(msg) => Some(
                div()
                    .size_full()
                    .p_3()
                    .bg(rgb(0x1b1f24))
                    .text_color(rgb(0xe6edf3))
                    .child(format!("MapView unavailable: {msg}"))
                    .into_any_element(),
            ),
            None => {
                let state = Rc::clone(&self.state);
                Some(
                    canvas(
                        move |_bounds, window, _cx| {
                            state.clip_bounds.set(Some(window.content_mask().bounds));
                        },
                        |_, (), _, _| {},
                    )
                    .size_full()
                    .into_any_element(),
                )
            },
        }
    }

    fn placed(&mut self, bounds: Option<Bounds<Pixels>>) {
        let effective = self.state.take_visible_placement(bounds);
        let webview = self.state.webview.borrow();
        let Some(view) = webview.as_ref() else {
            return;
        };
        let Some(effective) = effective else {
            self.placed = None;
            let _ = view.set_visible(false);
            return;
        };
        #[cfg(target_os = "linux")]
        let scale_key = self.scale_factor;
        #[cfg(not(target_os = "linux"))]
        let scale_key = 1.0f32;
        let key = (
            f32::from(effective.origin.x),
            f32::from(effective.origin.y),
            f32::from(effective.size.width),
            f32::from(effective.size.height),
            scale_key,
        );
        if self.placed == Some(key) {
            return;
        }
        #[cfg(target_os = "linux")]
        let rect = {
            let scale = self.scale_factor.max(0.5);
            Rect {
                position: PhysicalPosition::new(
                    (key.0 * scale).round() as i32,
                    (key.1 * scale).round() as i32,
                )
                .into(),
                size: PhysicalSize::new(
                    (key.2 * scale).round().max(1.0) as u32,
                    (key.3 * scale).round().max(1.0) as u32,
                )
                .into(),
            }
        };
        #[cfg(not(target_os = "linux"))]
        let rect = Rect {
            position: LogicalPosition::new(f64::from(key.0), f64::from(key.1)).into(),
            size: LogicalSize::new(f64::from(key.2), f64::from(key.3)).into(),
        };
        if view.set_bounds(rect).is_ok() {
            let _ = view.set_visible(true);
            self.placed = Some(key);
        }
    }

    fn set_prop(&mut self, name: &str, value: Option<&JsonValue>, _window: &mut Window, _cx: &mut App) {
        if self.state.error.borrow().is_some() {
            return;
        }
        if self.state.loaded.get()
            && let Some(view) = self.state.webview.borrow().as_ref()
        {
            let _ = view.evaluate_script(&format_set_prop_js(name, value));
        } else {
            self.state
                .pending_ops
                .borrow_mut()
                .push_prop(name, value.cloned());
        }
    }

    fn command(&mut self, name: &str, args: &JsonValue, _window: &mut Window, _cx: &mut App) {
        if self.state.error.borrow().is_some() {
            return;
        }
        if self.state.loaded.get()
            && let Some(view) = self.state.webview.borrow().as_ref()
        {
            let _ = view.evaluate_script(&format_command_js(name, args));
        } else {
            self.state
                .pending_ops
                .borrow_mut()
                .push_command(name, args.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use nsh_platform_gpui::gpui::{point, size};

    use super::*;

    fn make_bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    fn empty_state() -> Rc<SharedState> {
        Rc::new(SharedState {
            webview: RefCell::new(None),
            pending_ops: RefCell::new(PendingBridgeQueue::default()),
            clip_bounds: Cell::new(None),
            error: RefCell::new(None),
            building: Cell::new(false),
            loaded: Cell::new(false),
            alive: Cell::new(true),
        })
    }

    #[test]
    fn placed_consumes_clip_bounds_so_skipped_render_hides_webview() {
        let state = empty_state();
        let doc = make_bounds(10.0, 20.0, 200.0, 150.0);
        let mask = make_bounds(10.0, 40.0, 100.0, 80.0);

        // Frame 1: render() recorded clip_bounds; placed() consumes it and returns intersection.
        state.clip_bounds.set(Some(mask));
        let first = state
            .take_visible_placement(Some(doc))
            .expect("visible intersection on frame 1");
        assert_eq!(first, make_bounds(10.0, 40.0, 100.0, 80.0));

        // Frame 2: view is fully clipped so render() was skipped, but placed(Some(doc)) still fires.
        // Without a fresh clip_bounds from render(), take_visible_placement must return None (hide).
        assert!(
            state.take_visible_placement(Some(doc)).is_none(),
            "stale clip_bounds must not be reused when render() was skipped"
        );

        // Frame 3: disjoint clip mask also hides the surface.
        state.clip_bounds.set(Some(make_bounds(500.0, 500.0, 50.0, 50.0)));
        assert!(state.take_visible_placement(Some(doc)).is_none());
    }

    #[test]
    fn async_build_guard_blocks_reentrancy_and_always_resets_building_flag() {
        // 1. Ok path: while guard is held (simulating build_as_child pumping frames),
        // building remains true and reentrant begin_guarded_build is suppressed; drops to false after.
        let state = empty_state();
        {
            let _guard = begin_guarded_build(&state).expect("first build acquires guard");
            assert!(state.building.get(), "building must stay true while build executes");
            assert!(
                begin_guarded_build(&state).is_none(),
                "reentrant build while guard is held must be suppressed"
            );
        }
        assert!(!state.building.get(), "guard drop must reset building to false on Ok");

        // 2. Err / early return path: guard resets building to false even on error.
        {
            let _guard = begin_guarded_build(&state).expect("build after completion acquires guard");
            assert!(state.building.get());
            *state.error.borrow_mut() = Some("init failed".to_owned());
        }
        assert!(!state.building.get(), "guard drop must reset building to false on Err");

        // 3. !alive cancellation path: guard resets building to false and flush stays inert.
        let cancel_state = empty_state();
        {
            let _guard = begin_guarded_build(&cancel_state).expect("acquire guard");
            assert!(cancel_state.building.get());
            cancel_state.alive.set(false);
            assert!(
                begin_guarded_build(&cancel_state).is_none(),
                "reentrant build during drop cancellation must be suppressed"
            );
        }
        assert!(!cancel_state.building.get(), "guard drop must reset building on !alive");
        cancel_state
            .pending_ops
            .borrow_mut()
            .push_prop("zoom", Some(serde_json::json!(4)));
        cancel_state.flush_pending();
        assert!(cancel_state.webview.borrow().is_none());
    }
}
