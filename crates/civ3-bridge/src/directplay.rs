//! Missing DirectPlay 8 guard for `WineWoW64onWindows`.
//!
//! Civilization III calls `CoCreateInstance(CLSID_DirectPlay8Peer)` (`0x499d90`)
//! after the Multiplayer mode dialog (`MP_CHOOSE_GAMETYPE`) for all four modes
//! (Internet, LAN, Hotseat, and Play by E-mail) and does not check for failure
//! before dereferencing `g_pDP8Peer` (`0x49aa1a`, crashing Hotseat/PBEM and
//! leaving LAN/Internet unusable).
//!
//! On `WineWoW64onWindows`, if DirectPlay 8 is not registered in the 32-bit
//! registry view (for example after a non-admin install without Windows'
//! DirectPlay feature), intercept clicks on the title menu's Multiplayer row
//! and show a native panel explaining how to enable it.

use std::collections::BTreeSet;

use civ3_sys::directplay::DirectPlayStatus;
use menu::panel::{Draw, PanelEvent, PanelState, Panels};
use scene::{Button, Input};

use crate::text::Fonts;

/// The panel definition (`menu::panel` format).
pub const PANELS: &str = include_str!("../../../assets/civ3/directplay.toml");
const PANEL: &str = "directplay_missing";
const ACTION: &str = "dialog.action";
const PANEL_SIZE: (i32, i32) = (704, 380);
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;

fn contains([x, y, w, h]: [i32; 4], (px, py): (i32, i32)) -> bool {
    px >= x && px < x + w && py >= y && py < y + h
}

/// Centered dialog area inside `viewport` (in game pixels).
fn dialog_area(viewport: (u32, u32)) -> [i32; 4] {
    let vw = viewport.0.max(PANEL_SIZE.0 as u32) as i32;
    let vh = viewport.1.max(PANEL_SIZE.1 as u32) as i32;
    [(vw - PANEL_SIZE.0) / 2, (vh - PANEL_SIZE.1) / 2, PANEL_SIZE.0, PANEL_SIZE.1]
}

/// Intercepts the title menu's Multiplayer row when DirectPlay 8 is missing on
/// `WineWoW64onWindows` and drives the modal notice panel.
pub struct DirectPlayGuard {
    panels: Option<Panels>,
    state: PanelState,
    open: bool,
    viewport: (u32, u32),
    multiplayer_rect: Option<[i32; 4]>,
    swallowing_click: bool,
    dialog_keys: BTreeSet<u32>,
    probe: Box<dyn FnMut() -> DirectPlayStatus>,
}

impl DirectPlayGuard {
    pub fn new() -> Self {
        Self::with_probe(civ3_sys::directplay::status)
    }

    pub fn with_probe(probe: impl FnMut() -> DirectPlayStatus + 'static) -> Self {
        let panels = Panels::parse(PANELS)
            .inspect_err(|e| log::error!("directplay panel: {e}"))
            .ok();
        Self {
            panels,
            state: PanelState::default(),
            open: false,
            viewport: (1024, 768),
            multiplayer_rect: None,
            swallowing_click: false,
            dialog_keys: BTreeSet::new(),
            probe: Box::new(probe),
        }
    }

    /// Whether the missing-DirectPlay notice dialog is currently open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Updates the title menu's Multiplayer row rectangle (in game pixels).
    /// Pass `None` whenever the title screen is not active or is covered by a
    /// game modal / Preferences.
    pub fn set_multiplayer_target(&mut self, rect: Option<[i32; 4]>) {
        self.multiplayer_rect = rect;
    }

    /// Routes viewer inputs before they are forwarded to the game.
    pub fn route(&mut self, inputs: Vec<Input>, viewport: (u32, u32)) -> Vec<Input> {
        if viewport != (0, 0) {
            self.viewport = viewport;
        }
        let mut out = Vec::with_capacity(inputs.len());
        for input in inputs {
            if let Input::Key { vk, down, .. } | Input::WorldKey { vk, down, .. } = input {
                if (!down && self.dialog_keys.remove(&vk)) || (down && self.dialog_keys.contains(&vk)) {
                    continue;
                }
            }
            if self.swallowing_click {
                if let Input::MouseButton { button: Button::Left, down: false, .. } = input {
                    self.swallowing_click = false;
                    continue;
                }
            }
            if !self.open {
                if let Input::MouseButton { button: Button::Left, down: true, x, y } = input {
                    if self.multiplayer_rect.is_some_and(|r| contains(r, (x, y)))
                        && (self.probe)() == DirectPlayStatus::Missing
                    {
                        log::warn!(
                            "directplay: DirectPlay 8 is not registered under WineWoW64; blocking Multiplayer menu and showing notice"
                        );
                        self.open = true;
                        self.swallowing_click = true;
                        self.state = PanelState::default();
                        continue;
                    }
                }
                out.push(input);
                continue;
            }
            // Dialog is open: keep non-interactive events (Quit, Resize, etc.)
            // flowing to the driver; consume interactive inputs here.
            if !crate::prefs::interactive(&input) {
                out.push(input);
                continue;
            }
            if let Input::Key { vk, down, .. } | Input::WorldKey { vk, down, .. } = input {
                if matches!(vk, VK_ESCAPE | VK_RETURN) {
                    if down {
                        self.dialog_keys.insert(vk);
                        self.open = false;
                    }
                    continue;
                }
                continue;
            }
            let area = dialog_area(self.viewport);
            if let Some((panels, panel)) = self.panels.as_ref().and_then(|p| p.panel(PANEL).map(|panel| (p, panel))) {
                let routed = panels.input(panel, &mut self.state, area, &input);
                for event in routed.events {
                    if let PanelEvent::Chose { control, value } = event {
                        if control == ACTION && value == "close" {
                            self.open = false;
                        }
                    }
                }
            }
        }
        out
    }

    /// What the dialog draws now (empty while closed).
    pub fn draws(&self, fonts: &Fonts) -> Vec<Draw> {
        if !self.open {
            return Vec::new();
        }
        let Some((panels, panel)) = self.panels.as_ref().and_then(|p| p.panel(PANEL).map(|panel| (p, panel))) else {
            return Vec::new();
        };
        let vw = self.viewport.0.max(PANEL_SIZE.0 as u32) as i32;
        let vh = self.viewport.1.max(PANEL_SIZE.1 as u32) as i32;
        let mut draws = vec![Draw::Element(menu::screen::Element::Fill {
            rect: [0, 0, vw, vh],
            rgb: [0, 0, 0],
            alpha: 128,
            clip: [0, 0, vw, vh],
        })];
        draws.extend(panels.draw(panel, &self.state, dialog_area(self.viewport), &crate::prefs::measurer(fonts)));
        draws
    }

    /// Hover/pressed looks and snap targets for the dialog's Close button.
    pub fn looks(&self, fonts: &Fonts) -> Vec<menu::panel::ControlLooks> {
        if !self.open {
            return Vec::new();
        }
        let Some((panels, panel)) = self.panels.as_ref().and_then(|p| p.panel(PANEL).map(|panel| (p, panel))) else {
            return Vec::new();
        };
        let mut looks = panels.looks(panel, &self.state, dialog_area(self.viewport), &crate::prefs::measurer(fonts));
        for look in &mut looks {
            if matches!(look.select, scene::Select::Pick { .. } | scene::Select::Toggle) {
                look.select = scene::Select::None;
            }
        }
        looks
    }
}

impl Default for DirectPlayGuard {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MP_ROW: [i32; 4] = [648, 746, 120, 38];

    fn click(x: i32, y: i32) -> Vec<Input> {
        vec![
            Input::MouseButton { button: Button::Left, down: true, x, y },
            Input::MouseButton { button: Button::Left, down: false, x, y },
        ]
    }

    #[test]
    fn missing_directplay_intercepts_multiplayer_click_and_shows_dialog() {
        let mut guard = DirectPlayGuard::with_probe(|| DirectPlayStatus::Missing);
        guard.set_multiplayer_target(Some(MP_ROW));
        let forwarded = guard.route(click(700, 760), (1920, 1080));
        assert!(forwarded.is_empty(), "Multiplayer click must not reach the game");
        assert!(guard.is_open());

        let fonts = Fonts::default();
        let draws = guard.draws(&fonts);
        assert!(!draws.is_empty());
        let looks = guard.looks(&fonts);
        assert_eq!(looks.len(), 1, "Close button should expose one look/target");

        // Non-interactive inputs still pass through while open; interactive clicks are swallowed.
        let mut outside = click(10, 10);
        outside.push(Input::Quit);
        let forwarded = guard.route(outside, (1920, 1080));
        assert_eq!(forwarded, vec![Input::Quit]);
        assert!(guard.is_open());

        // Clicking the Close button dismisses the dialog.
        let close = looks[0].rect;
        let forwarded = guard.route(click(close[0] + close[2] / 2, close[1] + close[3] / 2), (1920, 1080));
        assert!(forwarded.is_empty());
        assert!(!guard.is_open());
        assert!(guard.draws(&fonts).is_empty());
    }

    #[test]
    fn available_or_not_applicable_passes_multiplayer_click_through() {
        for status in [DirectPlayStatus::Available, DirectPlayStatus::NotApplicable] {
            let mut guard = DirectPlayGuard::with_probe(move || status);
            guard.set_multiplayer_target(Some(MP_ROW));
            let inputs = click(700, 760);
            let forwarded = guard.route(inputs.clone(), (1024, 768));
            assert_eq!(forwarded, inputs, "{status:?} should forward click");
            assert!(!guard.is_open());
        }
    }

    #[test]
    fn clicks_outside_multiplayer_row_always_pass_through() {
        let mut guard = DirectPlayGuard::with_probe(|| DirectPlayStatus::Missing);
        guard.set_multiplayer_target(Some(MP_ROW));
        let inputs = click(700, 720); // Preferences row above Multiplayer
        let forwarded = guard.route(inputs.clone(), (1024, 768));
        assert_eq!(forwarded, inputs);
        assert!(!guard.is_open());
    }

    #[test]
    fn escape_and_enter_close_dialog_and_swallow_matching_key_up() {
        for vk in [VK_ESCAPE, VK_RETURN] {
            let mut guard = DirectPlayGuard::with_probe(|| DirectPlayStatus::Missing);
            guard.set_multiplayer_target(Some(MP_ROW));
            guard.route(click(700, 760), (1024, 768));
            assert!(guard.is_open());

            let forwarded = guard.route(
                vec![
                    Input::Key { vk, down: true, text: None },
                    Input::Key { vk, down: false, text: None },
                ],
                (1024, 768),
            );
            assert!(forwarded.is_empty());
            assert!(!guard.is_open());
        }
    }
}
