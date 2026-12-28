// Synmux's native window on GPUI. It holds no conversion logic: that lives in the library
// (the `synmux-core` crate); this crate only lists the sources, picks the options and shows progress.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;

fn main() {
    // test-only (drive builds): SYNMUX_HIDDEN=1 opens the window off the desktop, without focus
    #[cfg(feature = "drive")]
    let hidden = std::env::var_os("SYNMUX_HIDDEN").is_some();
    #[cfg(not(feature = "drive"))]
    let hidden = false;
    #[cfg(target_os = "linux")]
    avoid_black_window();
    app::window::run(hidden);
}

/// Without a graphics card, Mesa before 24 shows nothing in GPUI's X11 windows: its software Vulkan sends the picture
/// with a depth of 24 bits, whatever the window's (32). The variables leave GPUI with OpenGL, which works there.
/// Called before any other thread starts; the programs Synmux starts get them too, and have no Vulkan card to lose.
#[cfg(target_os = "linux")]
fn avoid_black_window() {
    use ash::vk;
    use std::env::{set_var, var_os};
    let drivers = ["VK_DRIVER_FILES", "VK_ICD_FILENAMES"]; // the second is the name for loaders before 1.3.207
    if var_os("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty()) || drivers.iter().any(|d| var_os(d).is_some()) {
        return;
    }
    // software Mesa gives 1 as its version up to 25.0, but its API version is that of its Vulkan headers: 274 in 24.0
    let old_software = |p: &vk::PhysicalDeviceProperties| {
        p.device_type == vk::PhysicalDeviceType::CPU && p.api_version < vk::make_api_version(0, 1, 3, 274)
    };
    // SAFETY: the instance is used only here, and destroyed once.
    let affected = unsafe {
        let Ok(entry) = ash::Entry::load() else { return };
        let Ok(instance) = entry.create_instance(&vk::InstanceCreateInfo::default(), None) else { return };
        let cards = instance.enumerate_physical_devices().unwrap_or_default();
        let affected =
            !cards.is_empty() && cards.iter().all(|c| old_software(&instance.get_physical_device_properties(*c)));
        instance.destroy_instance(None);
        affected
    };
    if affected {
        drivers.iter().for_each(|d| set_var(d, "/none"));
    }
}
