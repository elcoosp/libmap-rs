use std::cell::{Cell, RefCell};
use std::rc::Rc;

use nsh_core::JsonValue;
use nsh_map::COMPONENT_NAME;
use nsh_map::bridge::{
    PendingBridgeQueue, build_native_map_html, format_command_js, format_set_prop_js, parse_bridge_message,
};
use nsh_platform_linux::{ComponentContext, Components, NativeComponent, gtk4 as gtk};
use webkit6::prelude::*;
use webkit6::{UserContentManager, WebView};

/// Registers the `nsh-map.mapview` native component on `components`.
pub fn register(components: &Components) {
    components.register(COMPONENT_NAME, Rc::new(|context| Box::new(MapViewComponent::new(context))));
}

struct MapViewComponent {
    root: gtk::Box,
    web: WebView,
    pending_ops: Rc<RefCell<PendingBridgeQueue>>,
    loaded: Rc<Cell<bool>>,
    alive: Rc<Cell<bool>>,
}

impl MapViewComponent {
    fn new(context: ComponentContext) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);

        let alive = Rc::new(Cell::new(true));
        let manager = UserContentManager::new();
        let ctx_clone = context.clone();
        let alive_msg = Rc::clone(&alive);
        manager.register_script_message_handler("nshMap", None);
        manager.connect_script_message_received(Some("nshMap"), move |_, value| {
            if !alive_msg.get() {
                return;
            }
            let json = value.to_json(0);
            if let Some(raw) = json.as_deref()
                && let Some((name, data)) = parse_bridge_message(raw)
            {
                ctx_clone.emit(&name, data);
            }
        });

        let web = WebView::builder().user_content_manager(&manager).build();
        web.set_hexpand(true);
        web.set_vexpand(true);
        root.append(&web);

        let pending_ops = Rc::new(RefCell::new(PendingBridgeQueue::default()));
        let loaded = Rc::new(Cell::new(false));
        let pending_ref = Rc::clone(&pending_ops);
        let loaded_ref = Rc::clone(&loaded);
        let alive_load = Rc::clone(&alive);
        web.connect_load_changed(move |view, event| {
            if !alive_load.get() {
                return;
            }
            if matches!(event, webkit6::LoadEvent::Finished) {
                loaded_ref.set(true);
                let scripts = pending_ref.borrow_mut().drain_scripts();
                for js in &scripts {
                    view.evaluate_javascript(js, None, None, None::<&gtk::gio::Cancellable>, |_| {});
                }
            }
        });

        web.load_html(build_native_map_html(), None);

        Self {
            root,
            web,
            pending_ops,
            loaded,
            alive,
        }
    }

    fn eval_js(&self, script: &str) {
        self.web
            .evaluate_javascript(script, None, None, None::<&gtk::gio::Cancellable>, |_| {});
    }
}

impl Drop for MapViewComponent {
    fn drop(&mut self) {
        self.alive.set(false);
        self.loaded.set(false);
        self.pending_ops.borrow_mut().clear();
    }
}

impl NativeComponent for MapViewComponent {
    fn widget(&self) -> gtk::Widget {
        self.root.clone().upcast()
    }

    fn set_prop(&mut self, name: &str, value: Option<&JsonValue>) {
        if self.loaded.get() {
            self.eval_js(&format_set_prop_js(name, value));
        } else {
            self.pending_ops.borrow_mut().push_prop(name, value.cloned());
        }
    }

    fn command(&mut self, name: &str, args: &JsonValue) {
        if self.loaded.get() {
            self.eval_js(&format_command_js(name, args));
        } else {
            self.pending_ops.borrow_mut().push_command(name, args.clone());
        }
    }
}
