//! Presentation and rendering infrastructure: Direct3D 9 device primitives,
//! the separate drawing thread (presentation lock, crossings, deferred calls),
//! `Present`/`Reset` orchestration, hidden-window visibility control, virtual
//! input playback, GPU screenshot readback, and the Win32 `WndProc` hook.

#[macro_use]
extern crate eu4_harmony_core_base;
#[macro_use]
extern crate eu4_harmony_core_native;

pub mod d3d9;
pub mod drawing;
pub mod hd_textures;
pub mod hidden;
pub mod input;
pub mod present;
pub mod screenshot;
pub mod vsync;
pub mod window_input;

pub use drawing::DrawingHooks;
pub use present::FrameHooks;
pub use window_input::InputHooks;

/// Complete set of runtime callbacks `app` wires into `core/render` once at
/// bootstrap.
pub struct RenderHooks {
    pub frame: FrameHooks,
    pub drawing: DrawingHooks,
    pub input: InputHooks,
    pub early_sync: fn(),
}

/// Wires every runtime hook slot owned by `core/render` in one call.
pub fn wire(hooks: RenderHooks) {
    present::set_hooks(hooks.frame);
    drawing::set_hooks(hooks.drawing);
    window_input::set_hooks(hooks.input);
    hidden::set_early_sync(hooks.early_sync);
}

/// Whether every hook slot owned by `core/render` has been wired.
pub fn is_wired() -> bool {
    present::is_wired() && drawing::is_wired() && window_input::is_wired() && hidden::is_wired()
}

use eu4_harmony_core_native::points::Point;

pub fn points() -> Vec<Point> {
    let mut all = present::points();
    all.extend(vsync::points());
    all.extend(hd_textures::points());
    all.extend(input::points());
    all.extend(hidden::points());
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(miri))]
    fn declared_for_tests() -> Vec<Point> {
        let mut all = points();
        all.extend((drawing::SPEED_UP.points)());
        all.extend(eu4_harmony_core_native::game_string::points());
        all.extend(eu4_harmony_core_native::objects::points());
        all
    }

    #[cfg(not(miri))]
    extern "C" fn register_test_points_provider() {
        eu4_harmony_core_native::points::set_fallback_declared(declared_for_tests);
    }

    #[cfg(not(miri))]
    #[used]
    #[unsafe(link_section = ".CRT$XCU")]
    static REGISTER_TEST_POINTS: extern "C" fn() = register_test_points_provider;

    #[test]
    fn wire_populates_every_render_hook_slot() {
        wire(RenderHooks {
            frame: FrameHooks { grow_font_pages: || {}, main_frame_done: || {}, overlay_before_present: |_, _| {}, before_reset: || {} },
            drawing: DrawingHooks {
                poll_save_data: || {},
                prepare_scene: |_| Ok(()),
                prepare_scene_for_wheel: |_, _| Ok(()),
                hit_list_top_owner: |_| Ok(None),
                hit_list_any_owner_at: |_, _, _| Ok(false),
            },
            input: InputHooks { is_modal: || false, on_event: |_| false, on_wheel: |_| {} },
            early_sync: || {},
        });
        assert!(is_wired());
    }
}
