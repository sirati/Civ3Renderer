//! What the Civilization III viewer plugs into the generic viewer
//! (`tile_viewer::extension`): every host of the viewer (in the game's
//! process, natively under Wine, standalone) runs with these.

/// Application module: generic viewer shaders plus the selected glass effect.
pub const SHADERS: tile_render::Shaders = tile_render::Shaders::new(civ3_spirv::SPIRV, civ3_spirv::SPIRV_FALLBACK)
    .with_effect(glass::effect)
    .with_painter(civ3_spirv::PAINTER);

/// CPU oracle for the same application-selected renderer parts.
pub const ORACLE: tile_render::reference::Oracle<'static> = tile_render::reference::Oracle {
    effect: Some(&glass::ORACLE), painter: Some(&marker::PAINTER),
};

/// Defaults for a viewer hosted by this application, including its effect.
pub fn config() -> tile_viewer::ViewerConfig {
    tile_viewer::ViewerConfig { shaders: SHADERS, ..Default::default() }
}

/// The extensions the viewer runs with.
pub fn extensions() -> tile_viewer::extension::Extensions {
    tile_viewer::extension::Extensions::default().with(crate::production_queue::viewer_extension)
}

/// Where the renderer's settings are kept: `$CIV3R_SETTINGS`, else
/// `civ3r/settings.toml` in the user's configuration folder
/// (`viewer_settings::Settings::default_path_for`).
pub fn settings_path() -> std::path::PathBuf {
    viewer_settings::Settings::default_path_for("civ3r", "CIV3R_SETTINGS")
}

/// Default settings for a fresh Civ3Renderer installation.
pub fn default_settings() -> viewer_settings::Settings {
    use viewer_settings::{
        accessibility::{Accessibility, RingColor},
        clean_map::{CleanMap, Mode as CleanMapMode, View as CleanMapView},
        Animation, BackgroundSampling, Display, FirstRun, Input, Layout, MapMovement, Place,
        Present, Resolution, Roles, ScreenPlace, Settings, Split, UnitButtons, Zoom, ZoomContent,
    };
    Settings {
        resolution: Resolution {
            pixel_scale: 1,
            base_ui_scale: 1.0,
            scale_menus: true,
            menu_scale_percent: 100.0,
            frame_scale: 1.0,
            world_scale: 1.0,
            background_sampling: BackgroundSampling::Interpolate,
            menu_base_ui_scale: None,
        },
        layout: Layout {
            split: Split::Standard,
            separator_width: 16,
            zoom_rounded: true,
            zoom_glass: true,
            glass_dividers: true,
            zoom_place: Place::Floating,
            zoom: Zoom::Off,
            zoom_content: ZoomContent::World,
            zoom_strip: 0.3,
            zoom_box_top: 0.01,
            zoom_box_drop: 0.1,
            zoom_mouse_above: 0.1,
            zoom_mouse_below: 0.2,
            zoom_magnification: 2.0,
            zoom_box_height: 0.0,
            zoom_box_block_pointer: false,
            menu_follows_pointer: true,
            screen_place: ScreenPlace {
                vertical: Place::LeftOrBottom,
                horizontal: Place::Floating,
            },
            smooth_world_movement: true,
            roles: Roles::Free,
            unit_buttons: UnitButtons::ActiveView,
        },
        input: Input {
            snap_updates_per_second: 5.0,
            snap_ghost_fps: 30.0,
            capture_sensitivity: 3.0,
            map_movement: MapMovement::EdgeScroll,
            smooth_menu_scrolling: true,
            snap_lists_to_items: true,
            alt_in_menus: false,
            record_alt_mode: false,
            capture_function_keys: true,
            media_keys_as_function_keys: true,
        },
        animation: Animation { combat_speed: 1.0 },
        display: Display {
            show_fps: true,
            fps_detailed: true,
            present: Present::Vsync,
            max_fps: 0,
            fps_limit: 60,
            cursor_size: 192,
            windowed: true,
        },
        clean_map: CleanMap {
            a: CleanMapView { mode: CleanMapMode::Inherit, hidden: 0 },
            b: CleanMapView { mode: CleanMapMode::Inherit, hidden: 0 },
            zoom: CleanMapView { mode: CleanMapMode::Custom, hidden: 0 },
        },
        accessibility: Accessibility {
            active_unit_arrow: false,
            arrow_bobbing: true,
            arrow_size: 1,
            unit_rings: false,
            war: RingColor { color: [255, 0, 0], invert: false },
            allied: RingColor { color: [0, 64, 255], invert: false },
            peace: RingColor { color: [64, 240, 96], invert: false },
            ring_width: 6,
            hud_size: 0,
            stack_count: false,
            stack_backdrop: true,
        },
        first_run: FirstRun::default(),
    }
}

/// Loads saved settings from `path`, or [`default_settings`] when the file
/// does not exist yet.
pub fn load_settings(path: &std::path::Path) -> Result<viewer_settings::Settings, viewer_settings::SettingsError> {
    match std::fs::metadata(path) {
        Ok(_) => viewer_settings::Settings::load(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(default_settings()),
        Err(e) => Err(viewer_settings::SettingsError::Io(path.into(), e)),
    }
}

/// Where a host records the Alt mode: `CIV3R_ALTREC_DIR` if set, else
/// `default` (the folder of the game's log).
pub fn recording_dir(default: Option<std::path::PathBuf>) -> Option<std::path::PathBuf> {
    std::env::var_os("CIV3R_ALTREC_DIR").filter(|d| !d.is_empty()).map(Into::into).or(default)
}

/// The file the launcher waits for (`CIV3R_STARTUP_READY_FILE`), if any.
pub fn startup_ready_file() -> Option<std::path::PathBuf> {
    std::env::var_os("CIV3R_STARTUP_READY_FILE").map(Into::into)
}

/// The desktop scale a native viewer's launcher gave the game
/// (`CIV3R_SCALE`), if any.
pub fn launcher_scale() -> Option<f64> {
    std::env::var("CIV3R_SCALE").ok().and_then(|s| s.trim().parse::<f64>().ok())
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_settings_match_expected_profile() {
        let s = super::default_settings();
        assert_eq!(s.resolution.pixel_scale, 1);
        assert_eq!(s.resolution.base_ui_scale, 1.0);
        assert!(s.resolution.scale_menus);
        assert_eq!(s.resolution.menu_scale_percent, 100.0);
        assert_eq!(s.resolution.background_sampling, viewer_settings::BackgroundSampling::Interpolate);
        assert_eq!(s.layout.separator_width, 16);
        assert!(s.layout.glass_dividers);
        assert_eq!(s.layout.zoom_strip, 0.3);
        assert_eq!(s.layout.zoom_box_top, 0.01);
        assert_eq!(s.layout.zoom_box_drop, 0.1);
        assert!(s.layout.smooth_world_movement);
        assert_eq!(s.layout.unit_buttons, viewer_settings::UnitButtons::ActiveView);
        assert_eq!(s.layout.screen_place.vertical, viewer_settings::Place::LeftOrBottom);
        assert_eq!(s.input.snap_updates_per_second, 5.0);
        assert!(s.input.smooth_menu_scrolling);
        assert!(!s.input.alt_in_menus);
        assert!(!s.input.record_alt_mode);
        assert!(s.input.capture_function_keys);
        assert!(s.input.media_keys_as_function_keys);
        assert!(s.display.show_fps && s.display.fps_detailed && s.display.windowed);
        assert_eq!(s.display.fps_limit, 60);
        assert_eq!(s.display.cursor_size, 192);
        assert_eq!(s.clean_map.zoom.mode, viewer_settings::clean_map::Mode::Custom);
        assert_eq!(s.accessibility.arrow_size, 1);
        assert_eq!(s.accessibility.ring_width, 6);
        assert!(!s.first_run.preferences_shown);
    }

    #[test]
    #[ignore = "requires an AMD GPU; validates application-selected glass through the generic headless viewer"]
    fn application_effect_is_used_by_headless_viewer_and_changes_pixels() {
        struct NoFiles;
        impl render_desc::ImageLoader for NoFiles {
            fn load(&self, _: &str, _: &toml::Table) -> Result<Vec<tile_render::RgbaImage>, String> {
                Err("the fixture has no external art".into())
            }
        }
        let compiled = render_desc::Description::parse("grid = { layout = 'orthogonal', step = [8, 8] }")
            .unwrap().compile(&NoFiles, 16).unwrap();
        let gpu = tile_render::Headless::new().unwrap();
        let scene = scene::Scene {
            screen_size: (128, 96),
            shape: scene::WorldShape { cols: 16, rows: 12, wrap_x: false, wrap_y: false },
            views: vec![scene::ViewState {
                id: 0, view: scene::View { viewport: (128, 96), ..Default::default() }, overlay: vec![],
            }],
            ..Default::default()
        };
        let settings = viewer_settings::Layout {
            zoom: viewer_settings::Zoom::Floating131,
            zoom_content: viewer_settings::ZoomContent::World,
            ..Default::default()
        };
        let plain = tile_viewer::ViewerConfig { clear: [48, 80, 112, 255], ..Default::default() };
        let application = tile_viewer::ViewerConfig { shaders: super::SHADERS, ..plain.clone() };
        let draw = |config| tile_viewer::render_planned(&gpu, &compiled, &scene, (128, 96), &Default::default(), &settings, config);
        let baseline = draw(&plain);
        let decorated = draw(&application);
        assert_ne!(baseline, decorated, "the application-supplied effect must reach the renderer");
        assert!(plain.shaders.effect.is_none());
        assert!(application.shaders.effect.is_some());
    }
}
