//! The mirrored interface (`ui`) as a list of things to draw, and the
//! frame cut where the menus start. How our renderer draws them (art,
//! fonts, sprites) is the bridge's `ui_screen`.

use std::path::PathBuf;

use menu::screen::Element;

use crate::text::TextRun;
use crate::ui::Frame;

/// One thing to draw, in order; `true`: part of an underlay (drawn under
/// the fog of war, see the bridge's `ui_screen::sprites`).
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Element(Element, bool),
    Text(TextRun, [i32; 4], bool),
}

/// A path the game opened, relative to the art root it lies in (the
/// loader searches the same roots), else as it is.
pub fn relative_path(path: &str, roots: &[PathBuf]) -> String {
    let norm = |s: &str| s.replace('/', "\\").to_ascii_lowercase();
    let p = norm(path);
    for root in roots {
        let mut r = norm(&root.to_string_lossy());
        if !r.ends_with('\\') {
            r.push('\\');
        }
        if p.starts_with(&r) {
            return path[r.len()..].replace('\\', "/");
        }
    }
    // Relative to the game's working folder (the install's `Conquests`,
    // the first root after any scenario's own): as it is, so a scenario's
    // folder (`Conquests\WWII in the Pacific\Art\...`) stays part of it.
    let rooted = p.starts_with('\\') || p.as_bytes().get(1) == Some(&b':');
    let p_rel = p.trim_start_matches(".\\");
    if !rooted && !p_rel.starts_with("..") {
        return path[p.len() - p_rel.len()..].replace('\\', "/");
    }
    // Under no known root (e.g. a trace read elsewhere, or the install
    // seen under another drive or prefix): from its `Art` folder on, which
    // the art search resolves the same way; for a scenario's own art from
    // its `Conquests` or `civ3PTW` folder on, resolved in the install root,
    // whatever art folders are in use.
    let Some(i) = p.find("\\art\\") else { return path.replace('\\', "/") };
    let parts: Vec<&str> = p[..i].split('\\').collect();
    let anchor = parts.iter().rposition(|c| *c == "conquests" || *c == "civ3ptw").filter(|&k| k + 1 < parts.len());
    match anchor {
        Some(k) => {
            let start: usize = parts[..k].iter().map(|c| c.len() + 1).sum();
            path[start..].replace('\\', "/")
        }
        None => path[i + 1..].replace('\\', "/"),
    }
}

/// What an opaque screen starting at draw `first` leaves of `frame`: the
/// underlays (map labels; they go with the map, which is shown in its own
/// view) and the draws from `first` on.
pub fn from_draw(frame: &Frame, first: usize) -> Frame {
    let under: Vec<usize> = frame.underlay_draws.iter().flat_map(|r| r.clone()).filter(|&i| i < first).collect();
    let mut draws: Vec<_> = under.iter().map(|&i| frame.draws[i].clone()).collect();
    let n = draws.len();
    draws.extend(frame.draws[first.min(frame.draws.len())..].iter().cloned());
    let mut underlay_draws = vec![0..n];
    underlay_draws.extend(frame.underlay_draws.iter().filter(|r| r.start >= first).map(|r| r.start - first + n..r.end - first + n));
    Frame { overlay_draws: 0..0, draws, forms: frame.forms.clone(), form_draws: Vec::new(), underlay_draws }
}

/// Where the menus start in `frame`'s draws, over the game's main screen
/// (`frame.draws.len()`: no menu). The main screen is composed first: its
/// forms filling the screen (the map, the frame around it), then its
/// buttons (small forms); the first other form starts the menus (an
/// advisor, a popup, a full-screen menu). A frame cut by [`from_draw`]
/// (an opaque screen) is all menu but its underlays.
pub fn menus_from(frame: &Frame) -> usize {
    if frame.form_draws.is_empty() {
        return frame.underlay_draws.first().filter(|r| r.start == 0).map_or(0, |r| r.end).min(frame.draws.len());
    }
    // A button: no larger than this each way.
    const BUTTON: i32 = 64;
    // Main screen and map HUD shell forms (`Main_Screen_Form`, `Main_GUI` in
    // PCGames/GOG and Steam builds): always stay in `frame_ui`, never menus.
    const MAIN_SCREEN_VTABLES: [u32; 4] = [0x66_B3D8, 0x66_B570, 0x68_84D0, 0x68_8668];
    // Popups and context menus must never be mistaken for bottom HUD panels.
    const POPUP_OR_MENU_VTABLES: [u32; 6] = [0x66_6408, 0x66_8A40, 0x67_1AC0, 0x66_B240, 0x68_EDCC, 0x68_8340];
    let screen = frame.forms.first().map(|f| (f.2, f.3));
    let mut buttons = false;
    let first_menu = frame.forms.iter().position(|&(vtable, _, origin, size)| {
        if MAIN_SCREEN_VTABLES.contains(&vtable) || vtable == crate::loading_cursor::FORM {
            return false;
        }
        let full = !buttons && Some((origin, size)) == screen;
        let button = size.0 <= BUTTON && size.1 <= BUTTON;
        buttons |= button;
        let map_hud_panel = !POPUP_OR_MENU_VTABLES.contains(&vtable)
            && screen.is_some_and(|((sx, sy), (sw, sh))| {
                sw >= 640
                    && sh >= 480
                    && size.0 > 0
                    && size.1 > 0
                    && size.0 <= 360
                    && size.1 <= 200
                    && origin.1 >= sy + sh - 260
                    && origin.1 + size.1 >= sy + sh - 200
                    && (origin.0 <= sx + 360 || origin.0 + size.0 >= sx + sw - 360)
            });
        !full && !button && !map_hud_panel
    });
    let Some(first_menu) = first_menu else { return frame.draws.len() };
    let canvases: Vec<u32> = frame.forms[first_menu..].iter().map(|f| f.1).collect();
    frame
        .form_draws
        .iter()
        .filter(|(canvas, _)| canvases.contains(canvas))
        .map(|(_, r)| r.start)
        .min()
        .unwrap_or(frame.draws.len())
        .min(frame.draws.len())
}

/// `frame` cut at draw `at`: the draws before (with the underlays among
/// them), and those from `at` on.
pub fn split(frame: &Frame, at: usize) -> (Frame, Frame) {
    let at = at.min(frame.draws.len());
    let part = |range: std::ops::Range<usize>| {
        let clip = |r: &std::ops::Range<usize>| r.start.max(range.start)..r.end.min(range.end);
        Frame {
            overlay_draws: 0..0,
            draws: frame.draws[range.clone()].to_vec(),
            forms: frame.forms.clone(),
            form_draws: frame.form_draws.iter().map(|(c, r)| (*c, clip(r))).filter(|(_, r)| !r.is_empty()).map(|(c, r)| (c, r.start - range.start..r.end - range.start)).collect(),
            underlay_draws: frame.underlay_draws.iter().map(clip).filter(|r| !r.is_empty()).map(|r| r.start - range.start..r.end - range.start).collect(),
        }
    };
    (part(0..at), part(at..frame.draws.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::ScreenDraw;

    #[test]
    fn paths_become_relative_to_their_root() {
        let roots = [PathBuf::from("C:\\Games\\Civ3\\Conquests"), PathBuf::from("C:\\Games\\Civ3")];
        assert_eq!(relative_path("C:\\Games\\Civ3\\Conquests\\Art\\Advisors\\a.pcx", &roots), "Art/Advisors/a.pcx");
        assert_eq!(relative_path("c:\\games\\civ3\\Art\\x.PCX", &roots), "Art/x.PCX");
        assert_eq!(relative_path("D:\\other\\y.pcx", &roots), "D:/other/y.pcx");
        assert_eq!(relative_path("D:\\x\\Conquests\\Art\\Civilopedia\\a.pcx", &[]), "Art/Civilopedia/a.pcx");
    }

    #[test]
    fn a_scenarios_own_art_keeps_its_folder_whatever_the_art_folders() {
        let roots = [PathBuf::from("C:\\Games\\Civ3\\Conquests"), PathBuf::from("C:\\Games\\Civ3")];
        let scenario = [PathBuf::from("C:\\Games\\Civ3\\Conquests\\Conquests\\WWII in the Pacific"), roots[0].clone(), roots[1].clone()];
        let opened = "C:\\Games\\Civ3\\Conquests\\Conquests\\WWII in the Pacific\\Art\\Leaderheads\\american_large.pcx";
        assert_eq!(relative_path(opened, &scenario), "Art/Leaderheads/american_large.pcx");
        assert_eq!(relative_path(opened, &roots), "Conquests/WWII in the Pacific/Art/Leaderheads/american_large.pcx");
        // Relative to the game's working folder (`Conquests`).
        assert_eq!(relative_path("Conquests\\WWII in the Pacific\\Art\\Advisors\\china_all.pcx", &roots), "Conquests/WWII in the Pacific/Art/Advisors/china_all.pcx");
        assert_eq!(relative_path(".\\Art\\x.pcx", &roots), "Art/x.pcx");
        assert_eq!(relative_path("..\\Art\\x.pcx", &roots), "Art/x.pcx");
        // The install seen under another prefix.
        assert_eq!(relative_path("E:\\Civ3\\Conquests\\Conquests\\WWII in the Pacific\\Art\\Flics\\japan_T.flc", &roots), "Conquests/WWII in the Pacific/Art/Flics/japan_T.flc");
        assert_eq!(relative_path("E:\\Civ3\\Conquests\\Scenarios\\Mod\\Art\\a.pcx", &roots), "Conquests/Scenarios/Mod/Art/a.pcx");
        assert_eq!(relative_path("E:\\Civ3\\civ3PTW\\Art\\a.pcx", &roots), "Art/a.pcx");
    }

    #[test]
    fn menus_start_at_the_first_form_beyond_the_main_screen() {
        // As traced at 1920x1080 with the domestic advisor open: the map,
        // the frame, its buttons, then the advisor (and its own buttons).
        let fill = |i| ScreenDraw::Fill { rect: [i, 0, 1, 1], rgb: [0; 3], alpha: 255, clip: [0; 4] };
        let full = (1920, 1080);
        let frame = Frame {
            overlay_draws: 0..0,
            draws: (0..10).map(fill).collect(),
            forms: vec![
                (0x66b3d8, 1, (0, 0), full),
                (0x66b570, 2, (0, 0), full),
                (0x6656c0, 3, (57, 12), (36, 30)),
                (0x6688b8, 4, (448, 156), (1024, 768)),
                (0x6656c0, 5, (1183, 267), (12, 12)),
            ],
            form_draws: vec![(1, 0..4), (2, 4..6), (3, 6..7), (4, 7..9), (5, 9..10)],
            underlay_draws: vec![0..4],
        };
        assert_eq!(menus_from(&frame), 7);
        let (main, menus) = split(&frame, 7);
        assert_eq!((main.draws.len(), menus.draws.len()), (7, 3));
        assert_eq!(main.underlay_draws, [0..4]);
        assert!(menus.underlay_draws.is_empty());
        assert_eq!(menus.form_draws, [(4, 0..2), (5, 2..3)]);
        // The main screen alone: no menus. A full-screen form after the
        // buttons is a menu (e.g. diplomacy).
        let main_only = Frame { forms: frame.forms[..3].to_vec(), form_draws: frame.form_draws[..3].to_vec(), ..frame.clone() };
        assert_eq!(menus_from(&main_only), 10);
        let mut over = main_only.clone();
        over.forms.push((0x123, 9, (0, 0), full));
        over.form_draws.push((9, 7..10));
        assert_eq!(menus_from(&over), 7);
        // An opaque screen (cut from its first draw): all menu but the
        // underlays carried along.
        assert_eq!(menus_from(&from_draw(&frame, 7)), 4);
    }

    #[test]
    fn map_hud_minimap_and_main_gui_after_buttons_stay_out_of_menus_from() {
        let fill = |i| ScreenDraw::Fill { rect: [i, 0, 1, 1], rgb: [0; 3], alpha: 255, clip: [0; 4] };
        let full = (1920, 1080);
        // Main_Screen_Form, corner button, then Main_GUI after buttons, plus
        // bottom-left minimap (230x108) and bottom-right info box (299x137):
        // none of these may split into MENU_VIEW.
        let hud_only = Frame {
            overlay_draws: 0..0,
            draws: (0..10).map(fill).collect(),
            forms: vec![
                (0x66_B3D8, 1, (0, 0), full),
                (0x66_56C0, 2, (10, 10), (36, 30)),
                (0x66_B570, 3, (0, 0), full),
                (0x66_9999, 4, (0, 972), (230, 108)),
                (0x66_999A, 5, (1621, 943), (299, 137)),
            ],
            form_draws: vec![(1, 0..2), (2, 2..4), (3, 4..6), (4, 6..8), (5, 8..10)],
            underlay_draws: vec![],
        };
        assert_eq!(menus_from(&hud_only), 10, "Main_GUI and docked HUD panels stay in frame_ui");

        // Steam Main_GUI vtable after buttons also stays in frame_ui.
        let mut steam_hud = hud_only.clone();
        steam_hud.forms[2].0 = 0x68_8668;
        assert_eq!(menus_from(&steam_hud), 10);

        // Popups (0x66_6408 and 0x66_8A40) near the bottom corners MUST still split into menus!
        for popup_vt in [0x66_6408u32, 0x66_8A40u32] {
            let mut with_popup = hud_only.clone();
            with_popup.draws.push(fill(10));
            with_popup.forms.push((popup_vt, 9, (1650, 920), (240, 120)));
            with_popup.form_draws.push((9, 10..11));
            assert_eq!(menus_from(&with_popup), 10, "popup {popup_vt:#x} must still split into MENU_VIEW");
        }
    }

    #[test]
    fn scenario_load_bar_before_main_gui_keeps_hud_out_of_menus_and_splits_popups() {
        let full = (1920, 1200);
        let fill = |rect: [i32; 4]| ScreenDraw::Fill { rect, rgb: [100, 100, 100], alpha: 255, clip: [0, 0, full.0, full.1] };
        let visible = |d: &ScreenDraw| matches!(d, ScreenDraw::Fill { clip, .. } if clip[2] > clip[0] && clip[3] > clip[1]);

        let bar_origin = (780, 588);
        let bar_size = (360, 24);
        let mut forms = vec![
            (0x66_B3D8, 0x9F_8934, (0, 0), full),
            (0x67_1218, 0x9F_D80C, (0, 0), full),
            (crate::loading_cursor::FORM, 0xA1_1674, bar_origin, bar_size),
            (0x66_B570, 0x9F_DD84, (0, 0), full),
        ];
        let mut draws = vec![
            // Main_Screen_Form full-screen draw (index 0)
            fill([0, 0, full.0, full.1]),
            // Loading bar draws (indices 1..3)
            fill([bar_origin.0, bar_origin.1, bar_size.0, bar_size.1]),
            fill([bar_origin.0, bar_origin.1, 120, bar_size.1]),
            // Main_GUI minimap and bottom-right info box (indices 3..5)
            fill([5, 1092, 230, 108]),
            fill([1621, 1063, 299, 137]),
        ];
        let mut form_draws = vec![
            (0x9F_8934, 0..1),
            (0xA1_1674, 1..3),
            (0x9F_DD84, 3..5),
        ];
        // 15 HUD buttons (0x66_56C0) after Main_GUI.
        for i in 0..15 {
            let canvas = 0xA0_68B4 + i as u32 * 0x100;
            let origin = (21 + i * 38, 12);
            forms.push((0x66_56C0, canvas, origin, (36, 30)));
            let start = draws.len();
            draws.push(fill([origin.0, origin.1, 36, 30]));
            form_draws.push((canvas, start..start + 1));
        }
        let frame = Frame { overlay_draws: 0..0, draws, forms, form_draws, underlay_draws: vec![] };
        let total = frame.draws.len();

        // (a) split_bar followed by menus_from: empty menu_ui, full Main_GUI + buttons
        // in frame_ui, bar + hourglass in loading_bar.
        let (rest, bar, rect) = crate::loading_cursor::split_bar(&frame).expect("loading bar splits off");
        assert_eq!(rect, [bar_origin.0 - 36, bar_origin.1, bar_size.0 + 36, bar_size.1]);
        assert_eq!(menus_from(&rest), rest.draws.len());
        let (frame_ui, menu_ui) = split(&rest, menus_from(&rest));
        assert!(menu_ui.draws.is_empty(), "no HUD draws may spill into MENU_VIEW");
        let frame_visible: Vec<usize> = frame_ui.draws.iter().enumerate().filter(|(_, d)| visible(d)).map(|(i, _)| i).collect();
        let expected_frame: Vec<usize> = std::iter::once(0).chain(3..total).collect();
        assert_eq!(frame_visible, expected_frame, "Main_GUI and all 15 buttons remain in frame_ui");
        assert!((0..frame_ui.draws.len()).all(|i| crate::loading_cursor::at_draw(&frame_ui, i).is_none()), "no hourglass left in frame_ui");
        let bar_visible: Vec<usize> = bar.draws.iter().enumerate().filter(|(_, d)| visible(d)).map(|(i, _)| i).collect();
        assert_eq!(bar_visible, vec![1, 2], "loading_bar holds only the bar draws");
        assert!(crate::loading_cursor::at_draw(&bar, 1).is_some(), "hourglass attaches to loading_bar");

        // (b) Direct menus_from on the unsplit frame skips 0x67_24F8 and keeps Main_GUI + buttons.
        assert_eq!(menus_from(&frame), total, "unsplit menus_from must skip loading bar 0x67_24F8");

        // (c) Real popups after Main_GUI + buttons still split cleanly into menu_ui.
        for popup_vt in [0x66_6408u32, 0x66_8A40u32] {
            let mut with_popup = frame.clone();
            let popup_start = with_popup.draws.len();
            with_popup.forms.push((popup_vt, 0xB0_0000, (700, 420), (520, 300)));
            with_popup.draws.push(fill([700, 420, 520, 300]));
            with_popup.form_draws.push((0xB0_0000, popup_start..popup_start + 1));

            assert_eq!(menus_from(&with_popup), popup_start, "unsplit popup {popup_vt:#x} splits cleanly");
            let (rest_p, bar_p, _) = crate::loading_cursor::split_bar(&with_popup).expect("bar splits with popup");
            assert_eq!(menus_from(&rest_p), popup_start, "post-split_bar popup {popup_vt:#x} splits cleanly");
            let (hud_p, menus_p) = split(&rest_p, menus_from(&rest_p));
            assert_eq!(hud_p.draws.len(), popup_start);
            assert_eq!(menus_p.draws.len(), 1);
            assert!(visible(&menus_p.draws[0]));
            assert!(crate::loading_cursor::at_draw(&bar_p, 1).is_some());
        }

        // Non-full-screen Base_Form (0x67_1218) panels after Main_GUI (e.g. advisor head) still split.
        let mut with_panel = frame.clone();
        let panel_start = with_panel.draws.len();
        with_panel.forms.push((0x67_1218, 0xB1_0000, (850, 200), (148, 109)));
        with_panel.draws.push(fill([850, 200, 148, 109]));
        with_panel.form_draws.push((0xB1_0000, panel_start..panel_start + 1));
        assert_eq!(menus_from(&with_panel), panel_start);
    }
}
