//! Every colour and size of the shell in one place.
//!
//! Values come from `UI_REFERENCE.md` (measured on Spotify's web player). The
//! one deliberate departure is the accent: Rustify uses [`ACCENT`] (rust
//! orange) where Spotify uses green. Change the accent here and nowhere else.
//!
//! Colours are `0xRRGGBB` constants; turn them into a gpui colour with
//! `rgb(theme::PANEL)`. Sizes are `Pixels` constants.

use gpui::{Pixels, px};

// --- Colours ---------------------------------------------------------------

/// Rustify's accent colour: play buttons, the selected library row's title,
/// slider fills on hover. Rust orange, so it cannot be mistaken for Spotify.
pub const ACCENT: u32 = 0xF0_65_2A;
/// Accent while hovered or pressed.
#[allow(dead_code)]
pub const ACCENT_HOVER: u32 = 0xFF_7A_45;

/// Window background; the gaps between the panels show it.
pub const BACKGROUND: u32 = 0x00_00_00;
/// Library, main view and right panel.
pub const PANEL: u32 = 0x12_12_12;
/// A row or card under the pointer, and the selected library row.
pub const PANEL_HOVER: u32 = 0x1F_1F_1F;
/// Chips, the search field, menus, image placeholders.
pub const ELEVATED: u32 = 0x28_28_28;
/// `ELEVATED` while hovered.
pub const ELEVATED_HOVER: u32 = 0x33_33_33;

pub const TEXT: u32 = 0xFF_FF_FF;
/// Subtitles, inactive icons.
pub const TEXT_MUTED: u32 = 0xB3_B3_B3;
/// Hints and disabled controls.
pub const TEXT_FAINT: u32 = 0x6A_6A_6A;

/// Liked Songs tile gradient (top-left to bottom-right).
pub const LIKED_GRADIENT: (u32, u32) = (0x45_0A_F5, 0x8E_8E_E5);

// --- Sizes -----------------------------------------------------------------

/// Corner radius of the three panels.
pub const PANEL_RADIUS: Pixels = px(8.);
/// Space between panels and between a panel and the window edge.
pub const GAP: Pixels = px(8.);
/// Top bar height. It has no panel behind it.
pub const TOP_BAR_HEIGHT: Pixels = px(54.);
/// Player bar height. It has no panel behind it.
pub const PLAYER_BAR_HEIGHT: Pixels = px(72.);
/// Library panel and right panel width.
pub const SIDE_PANEL_WIDTH: Pixels = px(300.);
/// Width of the strip left when the right panel is closed.
pub const COLLAPSED_STRIP_WIDTH: Pixels = px(32.);
/// Square art in library rows.
pub const LIBRARY_ART: Pixels = px(LIBRARY_ART_PX);
/// [`LIBRARY_ART`] as a number, for picking an image size.
pub const LIBRARY_ART_PX: f32 = 48.;
/// Space reserved for the macOS traffic lights at the top left.
pub const TRAFFIC_LIGHTS_WIDTH: Pixels = px(84.);

// --- Player ------------------------------------------------------------------

/// Playback error text in the player bar.
pub const ERROR: u32 = 0xF1_5E_6C;

// --- Library -----------------------------------------------------------------

/// Width of the library panel when it is collapsed to an icon rail.
pub const LIBRARY_RAIL_WIDTH: Pixels = px(72.);
/// Width of the library panel when it is made wider.
pub const LIBRARY_WIDE_WIDTH: Pixels = px(520.);
