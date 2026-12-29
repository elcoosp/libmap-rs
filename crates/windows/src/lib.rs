//! Windows (WebView2) `NativeView` adapter for [`nsh_map`](https://docs.rs/nsh-map).

use nsh_core::element::{Registry, native_components, native_module};

#[native_module("nsh-map-windows")]
fn native(_registry: &mut Registry) {}

#[native_components(windows)]
fn components(components: &nsh_platform_windows::Components) {
    register(components);
}

#[cfg(windows)]
mod host;

#[cfg(windows)]
use std::rc::Rc;

#[cfg(windows)]
use nsh_core::JsonValue;
#[cfg(windows)]
use nsh_map::COMPONENT_NAME;
#[cfg(windows)]
use nsh_platform_windows::{
    ComponentContext, ComponentFactory, Components, NativeComponent, WindowPlacement,
    windows::Win32::Foundation::HWND,
};

/// Registers `nsh-map.mapview` on `components`.
#[cfg(windows)]
pub fn register(components: &Components) {
    components.register(COMPONENT_NAME, component_factory());
}

/// Creates the `nsh-map.mapview` native component factory.
#[cfg(windows)]
pub fn component_factory() -> ComponentFactory {
    Rc::new(|context: ComponentContext| -> Box<dyn NativeComponent> {
        Box::new(MapViewComponent {
            host: host::MapHost::new(context),
        })
    })
}

#[cfg(windows)]
struct MapViewComponent {
    host: host::MapHost,
}

#[cfg(windows)]
impl NativeComponent for MapViewComponent {
    fn window(&self) -> Option<HWND> {
        let hwnd = self.host.window();
        (!hwnd.is_invalid()).then_some(hwnd)
    }

    fn window_placed(&mut self, at: Option<WindowPlacement>) {
        if at.is_some() {
            self.host.sync_bounds_to_client();
        }
    }

    fn set_prop(&mut self, name: &str, value: Option<&JsonValue>) {
        self.host.set_prop(name, value);
    }

    fn command(&mut self, name: &str, args: &JsonValue) {
        self.host.command(name, args);
    }
}
