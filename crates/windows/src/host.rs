use std::cell::{Cell, RefCell};
use std::rc::Rc;

use nsh_core::JsonValue;
use nsh_map::bridge::{
    PendingBridgeQueue, build_native_map_html, format_command_js, format_set_prop_js, parse_bridge_message,
};
use nsh_platform_windows::ComponentContext;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS, CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2,
    ICoreWebView2Controller, ICoreWebView2Controller3, ICoreWebView2Environment,
};
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    NavigationCompletedEventHandler, WebMessageReceivedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, RegisterClassW,
    WINDOW_EX_STYLE, WM_NCDESTROY, WM_SIZE, WNDCLASSW, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_POPUP,
};
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, w};

const CLASS: PCWSTR = w!("nsh_map_webview2_host");

pub(crate) struct MapHost {
    state: Rc<SharedState>,
}

struct SharedState {
    hwnd: HWND,
    context: ComponentContext,
    webview: RefCell<Option<ICoreWebView2>>,
    controller: RefCell<Option<ICoreWebView2Controller>>,
    pending_ops: RefCell<PendingBridgeQueue>,
    ready: Cell<bool>,
    failed: Cell<bool>,
    destroyed: Cell<bool>,
}

fn retain_live_controller<S, C>(
    upgraded: Option<S>,
    is_destroyed: impl FnOnce(&S) -> bool,
    ctrl: Option<C>,
    close: impl FnOnce(C),
) -> Option<(S, Option<C>)> {
    match upgraded {
        Some(state) if !is_destroyed(&state) => Some((state, ctrl)),
        _ => {
            if let Some(ctrl) = ctrl {
                close(ctrl);
            }
            None
        },
    }
}

fn profile_folder() -> String {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("nsh-map")
        .join("WebView2")
        .to_string_lossy()
        .into_owned()
}

impl MapHost {
    pub(crate) fn new(context: ComponentContext) -> Self {
        let hwnd = create_host_window();
        let state = Rc::new(SharedState {
            hwnd,
            context,
            webview: RefCell::new(None),
            controller: RefCell::new(None),
            pending_ops: RefCell::new(PendingBridgeQueue::default()),
            ready: Cell::new(false),
            failed: Cell::new(false),
            destroyed: Cell::new(false),
        });

        if hwnd.is_invalid() {
            state.mark_failed("failed to create WebView2 host window".to_owned());
            return Self { state };
        }

        let weak_env = Rc::downgrade(&state);
        let env_handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |res, env: Option<ICoreWebView2Environment>| {
                let Some(state_env) = weak_env.upgrade() else {
                    return Ok(());
                };
                if state_env.destroyed.get() {
                    return Ok(());
                }
                if let Err(err) = res {
                    state_env.mark_failed(format!("WebView2 environment initialization failed: {err}"));
                    return Ok(());
                }
                let Some(env) = env else {
                    state_env.mark_failed("WebView2 environment initialization returned null".to_owned());
                    return Ok(());
                };
                let weak_ctrl = Rc::downgrade(&state_env);
                let ctrl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                    move |res, ctrl: Option<ICoreWebView2Controller>| {
                        let Some((state_ctrl, ctrl)) = retain_live_controller(
                            weak_ctrl.upgrade(),
                            |s| s.destroyed.get(),
                            ctrl,
                            |orphan| {
                                // SAFETY: Closing orphaned WebView2 controller after host drop or teardown.
                                unsafe {
                                    let _ = orphan.Close();
                                }
                            },
                        ) else {
                            return Ok(());
                        };
                        if let Err(err) = res {
                            state_ctrl
                                .mark_failed(format!("WebView2 controller initialization failed: {err}"));
                            return Ok(());
                        }
                        let Some(ctrl) = ctrl else {
                            state_ctrl
                                .mark_failed("WebView2 controller initialization returned null".to_owned());
                            return Ok(());
                        };
                        if let Ok(ctrl3) = ctrl.cast::<ICoreWebView2Controller3>() {
                            // SAFETY: Valid WebView2 controller interface call.
                            unsafe {
                                let _ = ctrl3.SetBoundsMode(COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS);
                            }
                        }
                        // SAFETY: Valid WebView2 controller CoreWebView2 accessor.
                        let core = match unsafe { ctrl.CoreWebView2() } {
                            Ok(core) => core,
                            Err(err) => {
                                // SAFETY: Valid controller close on failure.
                                unsafe {
                                    let _ = ctrl.Close();
                                }
                                state_ctrl.mark_failed(format!("failed to acquire CoreWebView2: {err}"));
                                return Ok(());
                            },
                        };
                        attach_message_handler(&core, Rc::clone(&state_ctrl));
                        attach_navigation_completed(&core, Rc::clone(&state_ctrl));
                        *state_ctrl.webview.borrow_mut() = Some(core.clone());
                        *state_ctrl.controller.borrow_mut() = Some(ctrl);
                        state_ctrl.resize_to_client();
                        let html = HSTRING::from(build_native_map_html());
                        // SAFETY: Valid CoreWebView2 instance and HSTRING HTML payload.
                        if let Err(err) = unsafe { core.NavigateToString(&html) } {
                            state_ctrl.mark_failed(format!("failed to load WebView2 map bridge: {err}"));
                        }
                        Ok(())
                    },
                ));
                // SAFETY: Valid host HWND and COM callback.
                if let Err(err) = unsafe { env.CreateCoreWebView2Controller(state_env.hwnd, &ctrl_handler) } {
                    state_env.mark_failed(format!("failed to start WebView2 controller creation: {err}"));
                }
                Ok(())
            },
        ));
        let user_data_folder = HSTRING::from(profile_folder());
        // SAFETY: Valid per-user writable profile path and owned COM handler.
        if let Err(err) = unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(user_data_folder.as_ptr()),
                None,
                &env_handler,
            )
        } {
            state.mark_failed(format!("failed to start WebView2 environment creation: {err}"));
        }

        Self { state }
    }

    pub(crate) fn window(&self) -> HWND {
        self.state.hwnd
    }

    pub(crate) fn sync_bounds_to_client(&self) {
        self.state.resize_to_client();
    }

    pub(crate) fn set_prop(&self, name: &str, value: Option<&JsonValue>) {
        if self.state.failed.get() {
            return;
        }
        if self.state.ready.get()
            && let Some(core) = self.state.webview.borrow().as_ref()
        {
            exec_js(core, &format_set_prop_js(name, value));
        } else {
            self.state
                .pending_ops
                .borrow_mut()
                .push_prop(name, value.cloned());
        }
    }

    pub(crate) fn command(&self, name: &str, args: &JsonValue) {
        if self.state.failed.get() {
            return;
        }
        if self.state.ready.get()
            && let Some(core) = self.state.webview.borrow().as_ref()
        {
            exec_js(core, &format_command_js(name, args));
        } else {
            self.state
                .pending_ops
                .borrow_mut()
                .push_command(name, args.clone());
        }
    }
}

impl Drop for MapHost {
    fn drop(&mut self) {
        self.state.destroyed.set(true);
        self.state.ready.set(false);
        self.state.pending_ops.borrow_mut().clear();
        self.state.webview.borrow_mut().take();
        if let Some(ctrl) = self.state.controller.borrow_mut().take() {
            // SAFETY: Valid WebView2 controller shutdown.
            unsafe {
                let _ = ctrl.Close();
            }
        }
        if !self.state.hwnd.is_invalid() {
            // SAFETY: Valid child window destruction.
            unsafe {
                let _ = DestroyWindow(self.state.hwnd);
            }
        }
    }
}

impl SharedState {
    fn mark_failed(&self, message: String) {
        if self.failed.replace(true) {
            return;
        }
        self.ready.set(false);
        self.pending_ops.borrow_mut().clear();
        log::warn!("nsh-map-windows: {message}");
        self.context.emit(
            nsh_map::TILE_ERROR_EVENT,
            serde_json::json!({
                "url": "webview2",
                "message": message,
            }),
        );
    }

    fn resize_to_client(&self) {
        let mut rect = RECT::default();
        // SAFETY: Valid host HWND client area query.
        if unsafe { GetClientRect(self.hwnd, &mut rect) }.is_ok()
            && let Some(ctrl) = self.controller.borrow().as_ref()
        {
            // SAFETY: Valid controller SetBounds.
            unsafe {
                let _ = ctrl.SetBounds(rect);
            }
        }
    }
}

fn attach_navigation_completed(core: &ICoreWebView2, state: Rc<SharedState>) {
    let weak = Rc::downgrade(&state);
    let mut token = 0i64;
    let handler = NavigationCompletedEventHandler::create(Box::new(move |_, _| {
        let Some(state) = weak.upgrade() else {
            return Ok(());
        };
        if state.destroyed.get() || state.failed.get() {
            return Ok(());
        }
        state.ready.set(true);
        if let Some(core) = state.webview.borrow().as_ref() {
            let scripts = state.pending_ops.borrow_mut().drain_scripts();
            for script in &scripts {
                exec_js(core, script);
            }
        }
        Ok(())
    }));
    // SAFETY: Valid WebView2 event registration.
    unsafe {
        let _ = core.add_NavigationCompleted(&handler, &mut token);
    }
}

fn attach_message_handler(core: &ICoreWebView2, state: Rc<SharedState>) {
    let weak = Rc::downgrade(&state);
    let mut token = 0i64;
    let handler = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
        let Some(state) = weak.upgrade() else {
            return Ok(());
        };
        if state.destroyed.get() || state.failed.get() {
            return Ok(());
        }
        let Some(args) = args else {
            return Ok(());
        };
        let mut raw_ptr = PWSTR::null();
        // SAFETY: Valid WebMessageReceivedEventArgs pointer.
        if unsafe { args.WebMessageAsJson(&mut raw_ptr) }.is_ok() {
            let raw = take_pwstr(raw_ptr);
            if let Some((name, data)) = parse_bridge_message(&raw) {
                state.context.emit(&name, data);
            }
        }
        Ok(())
    }));
    // SAFETY: Valid WebView2 event registration.
    unsafe {
        let _ = core.add_WebMessageReceived(&handler, &mut token);
    }
}

fn exec_js(core: &ICoreWebView2, script: &str) {
    let js = HSTRING::from(script);
    // SAFETY: Valid CoreWebView2 ExecuteScript invocation.
    unsafe {
        let _ = core.ExecuteScript(&js, None);
    }
}

fn create_host_window() -> HWND {
    // SAFETY: Standard Win32 window class registration and child window creation.
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!(""),
            WS_POPUP | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            None,
        )
        .unwrap_or_default()
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_SIZE | WM_NCDESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(all(test, windows))]
mod tests {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetClientRect, GetWindowLongPtrW, HWND_TOP, SWP_NOACTIVATE, SWP_NOZORDER, SetParent,
        SetWindowLongPtrW, SetWindowPos, WS_CHILD, WS_CLIPSIBLINGS, WS_POPUP,
    };

    use super::*;

    #[test]
    fn host_window_is_unparented_popup_and_can_be_adopted_and_resized() {
        let parent = create_host_window();
        assert!(!parent.is_invalid(), "parent host HWND must be created");
        let child = create_host_window();
        assert!(!child.is_invalid(), "child host HWND must be created");

        // SAFETY: Valid newly created Win32 test windows owned by this test thread.
        unsafe {
            let initial_style = GetWindowLongPtrW(child, GWL_STYLE) as u32;
            assert_ne!(initial_style & WS_POPUP.0, 0, "initial host window must have WS_POPUP");
            assert_eq!(initial_style & WS_CHILD.0, 0, "initial host window must not have WS_CHILD");

            let adopted_style = (initial_style & !WS_POPUP.0) | WS_CHILD.0 | WS_CLIPSIBLINGS.0;
            SetWindowLongPtrW(child, GWL_STYLE, adopted_style as isize);
            SetParent(child, Some(parent)).expect("SetParent must succeed for adopted host window");
            SetWindowPos(child, Some(HWND_TOP), 0, 0, 320, 240, SWP_NOZORDER | SWP_NOACTIVATE)
                .expect("SetWindowPos must resize adopted host window");

            let mut rect = RECT::default();
            GetClientRect(child, &mut rect).expect("GetClientRect must succeed");
            assert_eq!(rect.right - rect.left, 320);
            assert_eq!(rect.bottom - rect.top, 240);

            let _ = DestroyWindow(child);
            let _ = DestroyWindow(parent);
        }
    }

    #[test]
    fn orphaned_controller_is_closed_on_dropped_weak_and_destroyed_state() {
        // 1. Dropped host (Weak::upgrade() == None) must close the orphaned controller.
        let destroyed = Rc::new(Cell::new(false));
        let weak = Rc::downgrade(&destroyed);
        drop(destroyed);
        let closed_on_drop = Cell::new(false);
        let res = retain_live_controller(
            weak.upgrade(),
            |d| d.get(),
            Some("orphan-ctrl"),
            |_| closed_on_drop.set(true),
        );
        assert!(res.is_none());
        assert!(
            closed_on_drop.get(),
            "controller must be closed when host Weak::upgrade() returns None"
        );

        // 2. Live host already marked destroyed must also close the orphaned controller.
        let destroyed = Rc::new(Cell::new(true));
        let closed_on_destroyed = Cell::new(false);
        let res = retain_live_controller(
            Some(Rc::clone(&destroyed)),
            |d| d.get(),
            Some("destroyed-ctrl"),
            |_| closed_on_destroyed.set(true),
        );
        assert!(res.is_none());
        assert!(
            closed_on_destroyed.get(),
            "controller must be closed when host destroyed flag is true"
        );

        // 3. Live non-destroyed host retains the controller without closing it.
        let live = Rc::new(Cell::new(false));
        let closed_on_live = Cell::new(false);
        let res = retain_live_controller(
            Some(Rc::clone(&live)),
            |d| d.get(),
            Some("live-ctrl"),
            |_| closed_on_live.set(true),
        );
        assert!(!closed_on_live.get());
        assert_eq!(res.map(|(_, c)| c), Some(Some("live-ctrl")));
    }
}
