//! iOS, Mac Catalyst, and macOS `NativeView` adapter for [`nsh_map`](https://docs.rs/nsh-map).

use nsh_core::element::{Registry, native_components, native_module};

#[native_module("nsh-map-apple")]
fn native(_registry: &mut Registry) {}

#[native_components(ios)]
fn ios_components(components: &nsh_platform_ios::Components) {
    register_components(components);
}

#[native_components(macos)]
fn macos_components(components: &nsh_platform_macos::Components) {
    register_components(components);
}

#[cfg(any(target_os = "ios", target_os = "macos"))]
mod mapview;

#[cfg(any(target_os = "ios", target_os = "macos"))]
use std::rc::Rc;

#[cfg(target_os = "ios")]
pub use nsh_platform_ios as platform;
#[cfg(target_os = "macos")]
pub use nsh_platform_macos as platform;

/// Creates the `nsh-map.mapview` native component factory.
#[cfg(any(target_os = "ios", target_os = "macos"))]
pub fn factory() -> platform::ComponentFactory {
    Rc::new(|context| Box::new(mapview::AppleMapView::new(context)))
}

/// Registers `nsh-map.mapview` with an `AppView`.
#[cfg(any(target_os = "ios", target_os = "macos"))]
pub fn register(app: &platform::AppView) {
    app.register_component(nsh_map::COMPONENT_NAME, factory());
}

/// Registers `nsh-map.mapview` on a platform component registry.
#[cfg(any(target_os = "ios", target_os = "macos"))]
pub fn register_components(components: &platform::Components) {
    components.register(nsh_map::COMPONENT_NAME, factory());
}
