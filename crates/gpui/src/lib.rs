//! Native Shell's `nsh-map.mapview` native adapter for the GPUI backend.

#![cfg(any(target_os = "linux", target_os = "macos", windows))]

mod component;

use std::rc::Rc;

use nsh_platform_gpui::{AppOptions, ComponentContext, ComponentFactory, Components, NativeComponent};

/// The native component identifier registered by this adapter (`nsh-map.mapview`).
pub const COMPONENT_NAME: &str = nsh_map::COMPONENT_NAME;

/// Creates the component factory for `nsh-map.mapview`.
pub fn factory() -> ComponentFactory {
    Rc::new(|context: ComponentContext| {
        Box::new(component::GpuiMapView::new(context)) as Box<dyn NativeComponent>
    })
}

/// Registers `nsh-map.mapview` on `components`.
pub fn register(components: &Components) {
    components.register(COMPONENT_NAME, factory());
}

/// Registers `nsh-map.mapview` inside `options.components`.
pub fn install(options: AppOptions) -> AppOptions {
    register(&options.components);
    options
}
