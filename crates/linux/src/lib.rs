//! Linux GTK 4 / WebKitGTK 6 `NativeView` adapter for [`nsh_map`](https://docs.rs/nsh-map).

use nsh_core::element::{Registry, native_components, native_module};

#[native_module("nsh-map-linux")]
fn native(_registry: &mut Registry) {}

#[cfg(target_os = "linux")]
mod adapter;
#[cfg(target_os = "linux")]
pub use adapter::register;

#[native_components(linux)]
fn components(components: &nsh_platform_linux::Components) {
    register(components);
}
