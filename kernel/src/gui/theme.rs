//! The desktop's look, "Glass": neutral greys (or near-whites in light
//! mode), frosted translucent panels that show the wallpaper through them,
//! quietly (its colours aren't pushed up), soft deep shadows, and a single
//! flat accent colour for what has your attention. No glows, no gradients.
//!
//! The colours come from the user's settings, so they're looked up as the
//! desktop draws: `palette()` gives the current set.

use crate::sync::Mutex;
use super::surface::{Color, WHITE};

/// Cards and panels inside apps.
pub const RADIUS: i32 = 10;
/// Buttons and fields.
pub const SMALL_RADIUS: i32 = 7;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Appearance {
    Dark,
    Light,
}

/// The one colour that marks what has your attention.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Accent {
    Orange,
    Blue,
    Green,
    /// No colour at all: a mid grey on dark (light enough to stand out,
    /// dark enough for white on it: not a white glare), ink on light.
    Graphite,
}

impl Accent {
    pub const fn color(self, appearance: Appearance) -> Color {
        match (self, appearance) {
            (Accent::Orange, _) => Color(255, 140, 26),
            (Accent::Blue, _) => Color(10, 122, 255),
            (Accent::Green, _) => Color(40, 180, 84),
            (Accent::Graphite, Appearance::Dark) => Color(108, 108, 116),
            (Accent::Graphite, Appearance::Light) => Color(48, 48, 54),
        }
    }
}

/// Every colour the desktop draws with.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub accent: Color,
    /// Selected rows: a step lighter (or darker) than the card.
    pub selected: Color,
    /// Title bars of windows behind, and solid panels.
    pub chrome: Color,
    /// How much `chrome` covers the blurred wallpaper in the front
    /// window's title bar.
    pub mica_amount: u8,
    /// Frosted glass (the menu bar, the dock, the Start menu) is what's
    /// behind it, blurred, with this mixed in...
    pub glass: Color,
    /// ...by this much.
    pub glass_amount: u8,
    /// The thin bright rim along the edge of glass, and how strong it is.
    pub rim: Color,
    pub rim_amount: u8,
    /// Apps' sidebars: this exact colour is replaced by frosted glass (the
    /// wallpaper behind, blurred) in the window in front. Nothing else may
    /// use it.
    pub sidebar: Color,
    /// The background inside apps.
    pub layer: Color,
    pub card: Color,
    pub stroke: Color,
    pub stroke_strong: Color,
    /// The empty part of bars and meters.
    pub track: Color,
    pub text: Color,
    pub text_secondary: Color,
    pub text_tertiary: Color,
    /// Mixed in over things the mouse is over.
    pub hover: Color,
    pub close_red: Color,
}

impl Palette {
    pub const fn new(appearance: Appearance, accent: Accent) -> Palette {
        let accent = accent.color(appearance);
        match appearance {
            Appearance::Dark => Palette {
                dark: true,
                accent,
                selected: Color(60, 60, 68),
                chrome: Color(38, 38, 44),
                mica_amount: 196,
                glass: Color(30, 30, 33),
                glass_amount: 156,
                rim: WHITE,
                rim_amount: 40,
                sidebar: Color(33, 33, 39),
                layer: Color(28, 28, 32),
                card: Color(40, 40, 46),
                stroke: Color(56, 56, 64),
                stroke_strong: Color(78, 78, 88),
                track: Color(56, 56, 64),
                text: Color(242, 242, 247),
                text_secondary: Color(168, 168, 178),
                text_tertiary: Color(116, 116, 126),
                hover: WHITE,
                close_red: Color(255, 95, 87),
            },
            Appearance::Light => Palette {
                dark: false,
                accent,
                selected: Color(222, 222, 230),
                chrome: Color(236, 236, 241),
                mica_amount: 200,
                glass: Color(246, 246, 250),
                glass_amount: 160,
                rim: WHITE,
                rim_amount: 170,
                sidebar: Color(229, 229, 235),
                layer: Color(246, 246, 248),
                card: WHITE,
                stroke: Color(218, 218, 226),
                stroke_strong: Color(190, 190, 200),
                track: Color(224, 224, 232),
                text: Color(24, 24, 28),
                text_secondary: Color(98, 98, 108),
                text_tertiary: Color(148, 148, 158),
                hover: Color(0, 0, 0),
                close_red: Color(255, 95, 87),
            },
        }
    }
}

static PALETTE: Mutex<Palette> = Mutex::new(Palette::new(Appearance::Dark, Accent::Blue));

/// The colours to draw with now.
pub fn palette() -> Palette {
    *PALETTE.lock()
}

pub fn set(appearance: Appearance, accent: Accent) {
    *PALETTE.lock() = Palette::new(appearance, accent);
}
