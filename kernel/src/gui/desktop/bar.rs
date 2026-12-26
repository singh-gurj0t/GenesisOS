//! Along the top there's no bar: two capsules of frosted glass float either
//! side of the island, with the wallpaper between them. The one on the left
//! has the Genesis mark (which opens the launcher) and the name of the app
//! in front (which opens a menu for its window); the one on the right has
//! the battery (on a laptop), the network, the volume and the date. The
//! time is in the island.

use alloc::format;
use alloc::string::String;

use super::{BAR_HEIGHT, CAPSULE_HEIGHT, CAPSULE_TOP, Desktop, Rect, inside, volume_symbol};
use crate::gui::icons::{self, Icon, Symbol};
use crate::gui::surface::{BLACK, BODY_STRONG, Surface, UI, corners};
use crate::gui::theme::{Palette, palette};
use crate::{keyboard, net};

/// How far the capsules are from the sides of the screen.
const EDGE: i32 = 10;
const MARK: i32 = 18;
const STATUS_ICON: i32 = 16;
const BATTERY_ICON: i32 = 24;
const NAME_WIDTH: usize = 300;

/// Where the parts of the capsule on the left are.
struct Title {
    capsule: Rect,
    mark: Rect,
    name: Rect,
}

/// Where the parts of the capsule on the right are.
struct Status {
    capsule: Rect,
    /// On a laptop: the battery and how full it is.
    battery: Option<Rect>,
    network: Rect,
    volume: Rect,
    date: Rect,
    /// The keyboard layout, when it isn't English: "HI" or "PA".
    layout: Option<Rect>,
}

/// A pane of frosted glass with round ends, floating: a soft shadow, the
/// blurred wallpaper, a dark edge and a thin bright rim.
pub(super) fn glass_capsule(frame: &mut Surface, rect @ (x, y, w, h): Rect, radius: i32, p: &Palette) {
    frame.drop_shadow((x, y + 4, w, h), radius, 14, if p.dark { 100 } else { 44 }, (x, y, w, h - radius));
    frame.frost(rect, radius, p.glass, p.glass_amount);
    frame.round_outline(x - 1, y - 1, w + 2, h + 2, radius + 1, BLACK, if p.dark { 110 } else { 24 });
    frame.round_outline(x, y, w, h, radius, p.rim, p.rim_amount);
}

impl Desktop {
    /// The band along the top that the capsules and the island float in.
    /// Windows stay below it.
    pub(super) fn bar_rect(&self) -> Rect {
        (0, 0, self.width, BAR_HEIGHT)
    }

    fn bar_name(&self) -> String {
        match self.focused() {
            Some(index) => BODY_STRONG.ellipsize(&self.windows[index].title, NAME_WIDTH),
            None => String::from(crate::OS_NAME),
        }
    }

    fn bar_title(&self) -> Title {
        let name_w = BODY_STRONG.width(&self.bar_name()) as i32 + 20;
        let (y, h) = (CAPSULE_TOP, CAPSULE_HEIGHT);
        let mark = (EDGE + 3, y + 3, MARK + 16, h - 6);
        let name = (mark.0 + mark.2 + 1, y + 3, name_w, h - 6);
        let capsule = (EDGE, y, name.0 + name.2 + 3 - EDGE, h);
        Title { capsule, mark, name }
    }

    fn bar_status(&self) -> Status {
        let (y, h) = (CAPSULE_TOP + 3, CAPSULE_HEIGHT - 6);
        let date_w = UI.width(&self.date) as i32 + 20;
        let battery_w = self.battery.map(|b| 7 + BATTERY_ICON + 5 + UI.width(&format!("{}%", b.percent)) as i32 + 9);
        let layout = keyboard::layout();
        let layout_w = (layout != keyboard::Layout::English).then(|| UI.width(layout.short()) as i32 + 18);
        let width = 3 + layout_w.map_or(0, |w| w + 2) + battery_w.map_or(0, |w| w + 2) + 30 + 2 + 30 + 9 + date_w + 3;
        let left = self.width - EDGE - width;
        let layout = layout_w.map(|w| (left + 3, y, w, h));
        let after_layout = layout.map_or(left + 3, |l| l.0 + l.2 + 2);
        let battery = battery_w.map(|w| (after_layout, y, w, h));
        let network = (battery.map_or(after_layout, |b| b.0 + b.2 + 2), y, 30, h);
        let volume = (network.0 + 32, y, 30, h);
        let date = (volume.0 + 30 + 9, y, date_w, h);
        Status { capsule: (left, CAPSULE_TOP, width, CAPSULE_HEIGHT), battery, network, volume, date, layout }
    }

    /// Everything drawing along the top touches: the band, and the
    /// capsules' shadows, which reach 18 px below them (past the band).
    pub(super) fn bar_reach(&self) -> Rect {
        (0, 0, self.width, CAPSULE_TOP + CAPSULE_HEIGHT + 20)
    }

    /// The two capsules, which are glass.
    pub(super) fn bar_capsules(&self) -> [Rect; 2] {
        [self.bar_title().capsule, self.bar_status().capsule]
    }

    /// Where the speaker is.
    pub(super) fn bar_volume_rect(&self) -> Rect {
        self.bar_status().volume
    }

    /// The mark is 951, the status icons and date 952 to 954, the app's
    /// name 955, the battery 956.
    pub(super) fn bar_hover_key(&self, x: i32, y: i32) -> u64 {
        let (title, status) = (self.bar_title(), self.bar_status());
        match () {
            _ if inside(title.mark, x, y) => 951,
            _ if status.battery.is_some_and(|b| inside(b, x, y)) => 956,
            _ if status.layout.is_some_and(|l| inside(l, x, y)) => 957,
            _ if inside(status.network, x, y) => 952,
            _ if inside(status.volume, x, y) => 953,
            _ if inside(status.date, x, y) => 954,
            _ if inside(title.name, x, y) && self.focused().is_some() => 955,
            _ => 950,
        }
    }

    /// A click along the top. Returns whether it was there.
    pub(super) fn bar_click(&mut self, x: i32, y: i32) -> bool {
        if !inside(self.bar_rect(), x, y) {
            return false;
        }
        let (title, status) = (self.bar_title(), self.bar_status());
        if inside(title.mark, x, y) {
            self.open_start(!self.start.open);
        } else if inside(title.name, x, y)
            && let Some(index) = self.focused()
        {
            let id = self.windows[index].id;
            let items = self.window_menu(id);
            let at = (title.name.0, CAPSULE_TOP + CAPSULE_HEIGHT + 6);
            self.open_popup(super::popup::Kind2::Menu(super::popup::Menu { at, items }));
        } else if status.battery.is_some_and(|b| inside(b, x, y)) {
            self.show_battery();
        } else if status.layout.is_some_and(|l| inside(l, x, y)) {
            self.switch_layout();
        } else if inside(status.network, x, y) || inside(status.volume, x, y) {
            self.open_popup(super::popup::Kind2::Control);
        } else if inside(status.date, x, y) {
            self.open_popup(super::popup::Kind2::Notifications);
        }
        true
    }

    pub(super) fn draw_bar(&mut self) {
        let p = palette();
        let (title, status) = (self.bar_title(), self.bar_status());
        let clip = self.frame.clip_area();
        let (hover, start_open) = (self.hover, self.start.open);
        let name = self.bar_name();
        let (connected, over_wifi) = net::with(|net| (net.ip() != [0; 4], net.through_wifi())).unwrap_or((false, false));
        let volume = volume_symbol(self.settings.volume);
        let battery = self.battery;
        let frame = &mut self.frame;
        let highlight = |frame: &mut Surface, (x, y, w, h): Rect| {
            frame.round_rect(x, y, w, h, h / 2, p.hover, if p.dark { 34 } else { 22 }, corners::ALL);
        };

        if super::overlap(super::grow(title.capsule, 20), clip) {
            glass_capsule(frame, title.capsule, CAPSULE_HEIGHT / 2, &p);
            if hover == 951 || start_open {
                highlight(frame, title.mark);
            }
            if hover == 955 {
                highlight(frame, title.name);
            }
            icons::draw(frame, Icon::Logo, title.mark.0 + 8, CAPSULE_TOP + (CAPSULE_HEIGHT - MARK) / 2, MARK);
            frame.draw_text(title.name.0 + 10, BODY_STRONG.centered_top(CAPSULE_TOP, CAPSULE_HEIGHT), &name, BODY_STRONG, p.text, None);
        }

        if super::overlap(super::grow(status.capsule, 20), clip) {
            glass_capsule(frame, status.capsule, CAPSULE_HEIGHT / 2, &p);
            for (key, rect) in [(952, status.network), (953, status.volume), (954, status.date)] {
                if hover == key {
                    highlight(frame, rect);
                }
            }
            if let (Some(rect), Some(battery)) = (status.battery, battery) {
                if hover == 956 {
                    highlight(frame, rect);
                }
                let symbol = Symbol::Battery { percent: battery.percent, charging: battery.charging };
                icons::symbol(frame, symbol, rect.0 + 7, CAPSULE_TOP + (CAPSULE_HEIGHT - BATTERY_ICON) / 2, BATTERY_ICON, p.text);
                let text = format!("{}%", battery.percent);
                frame.draw_text(rect.0 + 7 + BATTERY_ICON + 5, UI.centered_top(CAPSULE_TOP, CAPSULE_HEIGHT), &text, UI, p.text, None);
            }
            if let Some(rect) = status.layout {
                if hover == 957 {
                    highlight(frame, rect);
                }
                frame.draw_text(rect.0 + 9, UI.centered_top(CAPSULE_TOP, CAPSULE_HEIGHT), keyboard::layout().short(), UI, p.text, None);
            }
            let icon_y = CAPSULE_TOP + (CAPSULE_HEIGHT - STATUS_ICON) / 2;
            let network_color = if connected { p.text } else { p.text_tertiary };
            let network_symbol = if over_wifi { Symbol::Wifi } else { Symbol::Network };
            icons::symbol(frame, network_symbol, status.network.0 + 7, icon_y, STATUS_ICON, network_color);
            icons::symbol(frame, volume, status.volume.0 + 7, icon_y, STATUS_ICON, p.text);
            // A hairline between the icons and the date.
            frame.blend_rect(status.date.0 - 5, CAPSULE_TOP + 8, 1, CAPSULE_HEIGHT - 16, p.text, 60);
            frame.draw_text(status.date.0 + 10, UI.centered_top(CAPSULE_TOP, CAPSULE_HEIGHT), &self.date, UI, p.text, None);
        }
    }
}
