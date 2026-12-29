use std::cell::{Cell, RefCell};
use std::ptr;
use std::rc::Rc;
use std::sync::OnceLock;

use nsh_core::JsonValue;
use nsh_map::TILE_ERROR_EVENT;
use nsh_map::bridge::{
    PendingBridgeQueue, build_native_map_html, format_command_js, format_set_prop_js, parse_bridge_message,
};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
#[cfg(target_os = "macos")]
use objc2_app_kit::NSView;
use objc2_foundation::{
    NSJSONSerialization, NSJSONWritingOptions, NSObject, NSObjectProtocol, NSRect, NSString,
};
#[cfg(target_os = "ios")]
use objc2_ui_kit::UIView;

use crate::platform::{ComponentContext, NativeComponent};

#[cfg(target_os = "macos")]
type ContainerView = NSView;
#[cfg(target_os = "ios")]
type ContainerView = UIView;

const AUTORESIZING_FLEXIBLE: usize = 2 | 16;
const BRIDGE_HANDLER_NAME: &str = "nshMap";

fn ensure_webkit_loaded() -> bool {
    static LOADED: OnceLock<bool> = OnceLock::new();
    *LOADED.get_or_init(|| {
        let path = c"/System/Library/Frameworks/WebKit.framework/WebKit";
        // SAFETY: Loads the system WebKit framework on demand; the handle stays loaded for process lifetime.
        let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY) };
        !handle.is_null()
    })
}

struct SharedState {
    context: ComponentContext,
    pending_ops: RefCell<PendingBridgeQueue>,
    loaded: Cell<bool>,
    unavailable: Cell<bool>,
    alive: Cell<bool>,
    webview: RefCell<Option<Retained<AnyObject>>>,
}

impl SharedState {
    fn eval_js(&self, script: &str) {
        if !self.alive.get() {
            return;
        }
        if let Some(view) = self.webview.borrow().as_ref() {
            let js = NSString::from_str(script);
            // SAFETY: Valid main-thread WKWebView JavaScript evaluation.
            unsafe {
                let _: () =
                    msg_send![&**view, evaluateJavaScript: &*js, completionHandler: ptr::null::<AnyObject>()];
            }
        }
    }

    fn did_finish_navigation(&self) {
        if !self.alive.get() {
            return;
        }
        self.loaded.set(true);
        let scripts = self.pending_ops.borrow_mut().drain_scripts();
        for script in &scripts {
            self.eval_js(script);
        }
    }

    fn handle_script_message(&self, body: &AnyObject) {
        if !self.alive.get() {
            return;
        }
        // SAFETY: `NSString::class()` check before retaining `body` as `NSString`.
        let raw_json = if unsafe { msg_send![body, isKindOfClass: NSString::class()] } {
            // SAFETY: `body` passed `isKindOfClass: NSString`.
            let ns_str: Option<Retained<NSString>> =
                unsafe { Retained::retain(body as *const AnyObject as *mut NSString) };
            ns_str.map(|s| s.to_string())
        // SAFETY: `body` is a live `WKScriptMessage.body` Objective-C object.
        } else if unsafe { NSJSONSerialization::isValidJSONObject(body) } {
            // SAFETY: `body` passed `isValidJSONObject:` validation.
            match unsafe {
                NSJSONSerialization::dataWithJSONObject_options_error(body, NSJSONWritingOptions(0))
            } {
                Ok(data) => String::from_utf8(data.to_vec()).ok(),
                Err(_) => None,
            }
        } else {
            None
        };

        if let Some(raw) = raw_json
            && let Some((name, data)) = parse_bridge_message(&raw)
        {
            self.context.emit(&name, data);
        }
    }
}

struct DelegateIvars {
    state: Rc<SharedState>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateIvars]
    #[name = "NshMapWKDelegate"]
    struct MapDelegate;

    unsafe impl NSObjectProtocol for MapDelegate {}

    impl MapDelegate {
        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _web: &AnyObject, _navigation: Option<&AnyObject>) {
            self.ivars().state.did_finish_navigation();
        }

        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive_message(&self, _controller: &AnyObject, message: &AnyObject) {
            // SAFETY: WKScriptMessage exposes `-body`.
            let body: Option<Retained<AnyObject>> = unsafe { msg_send![message, body] };
            if let Some(body) = body {
                self.ivars().state.handle_script_message(&body);
            }
        }
    }
);

impl MapDelegate {
    fn new(mtm: MainThreadMarker, state: Rc<SharedState>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { state });
        // SAFETY: NSObject designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

pub(crate) struct AppleMapView {
    container: Retained<ContainerView>,
    state: Rc<SharedState>,
    delegate: Retained<MapDelegate>,
    content_controller: Option<Retained<AnyObject>>,
}

impl AppleMapView {
    pub(crate) fn new(context: ComponentContext) -> Self {
        let mtm = MainThreadMarker::new().expect("AppleMapView must be constructed on main thread");
        let frame = NSRect::default();
        // SAFETY: Valid main-thread AppKit/UIKit view allocation.
        let container: Retained<ContainerView> =
            unsafe { msg_send![ContainerView::alloc(mtm), initWithFrame: frame] };

        let state = Rc::new(SharedState {
            context,
            pending_ops: RefCell::new(PendingBridgeQueue::default()),
            loaded: Cell::new(false),
            unavailable: Cell::new(false),
            alive: Cell::new(true),
            webview: RefCell::new(None),
        });
        let delegate = MapDelegate::new(mtm, Rc::clone(&state));
        let mut content_controller: Option<Retained<AnyObject>> = None;

        let webkit_ready = ensure_webkit_loaded();
        if webkit_ready
            && let (Some(web_cls), Some(cfg_cls)) =
                (AnyClass::get(c"WKWebView"), AnyClass::get(c"WKWebViewConfiguration"))
        {
            // SAFETY: Main-thread WKWebViewConfiguration + WKWebView initialization and delegate registration.
            unsafe {
                let config: Retained<AnyObject> = msg_send![cfg_cls, new];
                let ucc: Option<Retained<AnyObject>> = msg_send![&*config, userContentController];
                if let Some(ref ucc) = ucc {
                    let handler_name = NSString::from_str(BRIDGE_HANDLER_NAME);
                    let _: () = msg_send![&**ucc, addScriptMessageHandler: &*delegate, name: &*handler_name];
                }
                content_controller = ucc;

                let allocated: Allocated<AnyObject> = msg_send![web_cls, alloc];
                let view: Retained<AnyObject> = msg_send![
                    allocated,
                    initWithFrame: frame,
                    configuration: &*config
                ];
                let _: () = msg_send![&*view, setAutoresizingMask: AUTORESIZING_FLEXIBLE];
                let _: () = msg_send![&*view, setNavigationDelegate: &*delegate];
                let _: () = msg_send![&*container, addSubview: &*view];
                let html = NSString::from_str(build_native_map_html());
                let _: Retained<AnyObject> =
                    msg_send![&*view, loadHTMLString: &*html, baseURL: ptr::null::<AnyObject>()];
                *state.webview.borrow_mut() = Some(view);
            }
        } else {
            state.unavailable.set(true);
            state.context.emit(
                TILE_ERROR_EVENT,
                serde_json::json!({
                    "url": "webkit",
                    "message": "WebKit framework or WKWebView class unavailable"
                }),
            );
        }

        Self {
            container,
            state,
            delegate,
            content_controller,
        }
    }
}

impl Drop for AppleMapView {
    fn drop(&mut self) {
        self.state.alive.set(false);
        self.state.loaded.set(false);
        self.state.pending_ops.borrow_mut().clear();
        if let Some(ref ucc) = self.content_controller {
            let handler_name = NSString::from_str(BRIDGE_HANDLER_NAME);
            // SAFETY: Removes script message handler retaining `delegate` on drop.
            unsafe {
                let _: () = msg_send![&**ucc, removeScriptMessageHandlerForName: &*handler_name];
            }
        }
        if let Some(view) = self.state.webview.borrow_mut().take() {
            // SAFETY: Clears navigation delegate referencing `delegate`.
            unsafe {
                let _: () = msg_send![&*view, setNavigationDelegate: ptr::null::<AnyObject>()];
            }
        }
        let _ = &self.delegate;
    }
}

impl NativeComponent for AppleMapView {
    #[cfg(target_os = "macos")]
    fn view(&self) -> Retained<NSView> {
        self.container.clone()
    }

    #[cfg(target_os = "ios")]
    fn view(&self) -> &UIView {
        &self.container
    }

    fn set_prop(&mut self, name: &str, value: Option<&JsonValue>) {
        if self.state.unavailable.get() {
            return;
        }
        if self.state.loaded.get() {
            self.state.eval_js(&format_set_prop_js(name, value));
        } else {
            self.state
                .pending_ops
                .borrow_mut()
                .push_prop(name, value.cloned());
        }
    }

    fn command(&mut self, name: &str, args: &JsonValue) {
        if self.state.unavailable.get() {
            return;
        }
        if self.state.loaded.get() {
            self.state.eval_js(&format_command_js(name, args));
        } else {
            self.state
                .pending_ops
                .borrow_mut()
                .push_command(name, args.clone());
        }
    }
}
