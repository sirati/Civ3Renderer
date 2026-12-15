# Features and controls

All renderer preferences live on extra tabs inside the game's Preferences dialog (Resolution, Layout, Zoom, Clean map, and Accessibility) alongside the original CivIII tab. Settings save to `$CIV3R_SETTINGS` (default `~/.config/civ3r/settings.toml` on Linux/macOS, `%APPDATA%\civ3r\settings.toml` on Windows) only when you click Accept. Cancel or Escape asks before discarding unsaved changes. See [settings transactions](settings-transactions.md) for draft and preview behavior.

## Resolution and scaling

Rendering resolution is decoupled from the game's logical screen size:

- **Pixel scale.** Integer 1x to 6x (`resolution.pixel_scale`). The whole frame renders at window size divided by `n` and enlarges by nearest pixel. The default is 1x so every physical pixel is rendered.
- **Base UI scale, frame scale, world scale, and menu scaling.** Scale the HUD frame, world map, and menus independently. With **Scale menus** enabled (default), **Menu size** sizes standard 1024x768 menus from 25% to 100% of canvas height (default 100%). Oversized menus can be panned by middle-dragging.
- **Sharp text.** Lucida Sans text in scaled menus and zoomed views renders directly from font outlines (`LSANS.TTF`) at the target size instead of scaling 1:1 bitmaps.
- **Background sampling.** Menu backgrounds support `Interpolate` (default), `Dither`, or `Nearest`.
- **Window mode and frame pacing.** Toggle windowed vs. borderless fullscreen, Vsync / Mailbox / Immediate presentation (`TILE_VIEWER_PRESENT`), optional FPS cap (`TILE_VIEWER_MAX_FPS`), FPS counter, detailed CPU/GPU timing, and custom cursor size.

## Layout, split views, and zoom boxes

- **Split views.** Single view (`Standard`), side-by-side (`Vertical1To1` or `Vertical2To1`), or stacked (`Horizontal1To1`), separated by a frosted glass divider (`glass_dividers`).
- **Roles.** `Free` lets you pan views A and B independently. `UnitMouse` keeps view A tracking game focus requests (active unit, AI moves, popups) while view B captures the mouse and follows the world cursor. Tapping `Ctrl` releases a captured mouse; clicking back into B recaptures it.
- **Zoom box.** Off, floating top box (`1:3:1` or `1:7:1`), pointer-following box (`1:1:1` or `1:3:1`), beside-pointer box, or a top strip. Magnification steps are 1.5x, 2x, 3x, and 4x (`Ctrl+Wheel` over a zoom view cycles magnification for the session). World magnifiers retain full-detail art even when `Z` zooms the map out.
- **Screen placement.** Place advisors, city screen, diplomacy, Civilopedia, and dialogs floating over the window or fitted into pane A or B. Context menus and right-click tile info boxes open at the click. With **Open menus in mouse view** on, floating menus open in the view holding the pointer.
- **Clean map.** Independent per-view detail masks for A, B, and Zoom (`Inherit`, `Normal`, or `Custom` across all 13 map categories) without hiding fog of war or visibility rules.

## Map movement, scrolling, and city queue

- **Map movement.** `EdgeScroll` (default) scrolls any view when the pointer approaches its edges or the divider wall. `Drag` lets left-drag pan the map 1:1 with momentum and right-drag preview unit go-to orders (confirm with left click; cancel with Escape or another click). Middle-drag, scroll wheel (`Shift+Wheel` horizontal), and trackpad two-finger scrolling pan the view under the pointer in both modes.
- **Smooth world movement.** Views following game focus glide smoothly by pixels (`smooth_world_movement`, on by default), and animated unit slides play at the viewer's frame rate.
- **Minimap in split mode.** Left-clicking the minimap moves view A (and the game camera); right-clicking or right-dragging the minimap moves view B independently.
- **Expanded scroll wheel support.** Wheel and trackpad scrolling work in Civilopedia articles and lists, Foreign Advisor, Hall of Fame, load/save lists, diplomacy trade trees, text boxes, and any vertical scrollbar under the pointer.
- **Smooth list scrolling.** Enabled by default (`smooth_menu_scrolling`): lists scroll pixel by pixel and snap to item edges after input rests (`snap_lists_to_items`). See [smooth lists](smooth-lists.md).
- **City build queue drag-and-drop.** Each queue row has a drag handle before its text. Drag a row to reorder the queue, or drop it onto the production box to start building it immediately (or click the handle to pick up and place). Disabled in multiplayer games.

## Button snapping (Alt mode)

Pressing `Alt` on its own toggles button snapping across buttons, tabs, checkboxes, sliders, and list rows anywhere in the window. Moving the mouse flies the pointer to the next interactable control in that direction; selecting a slider lets mouse motion adjust its value (left click accepts, right click or `Esc` restores). Press `Alt`, `Ctrl`, or `Esc` to exit Alt mode. Enabling **Alt mode in menus** activates it automatically whenever a menu opens.

## Accessibility

The Accessibility tab provides:

- An optional gilded arrow above the active unit (with optional bobbing and integer scale steps).
- Diplomacy rings around foreign units colored by relation (war, mutual defense, peace) with configurable ring width and per-relation color inversion (`CIV3R_UNIT_RINGS` overrides this setting).
- Unit HUD scaling (100%, 150%, 200%, 300%).
- Numeric stack counts with an optional dark translucent backdrop in place of stack lines.

## Keybindings

| Shortcut | Action |
| --- | --- |
| `Ctrl+Shift+Backspace` | Reset layout and resolution settings to defaults and save |
| `Ctrl+Shift+S` | Cycle split layout for the session |
| `Ctrl+Shift+I` / `Ctrl+Shift+X` | Add / remove a floating inset at the pointer |
| `Ctrl+Shift+M` | Cycle magnifier beside the pointer (world only / everything) |
| `Ctrl+Shift+F` | Cycle what the view under the pointer follows |
| `Ctrl+Shift+Space` | Release or recapture the mouse over a cursor-following view |
| `Ctrl+Shift+A` | Toggle the blinking arrow over the active unit |
| `Ctrl+Shift+U` | Toggle `ui=pane` vs. `ui=window` in split mode |
| `Ctrl+Shift+T` | Toggle sharp outline text vs. scaled pixel text in zoomed views |
| `Ctrl+Wheel` | Zoom the view under the pointer (or change zoom box magnification) |
| `Alt` (tap alone) | Toggle button snapping mode |
| `Ctrl` (tap alone) | Release a captured mouse |
