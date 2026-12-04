//! The menu bar: a strip of frosted glass along the top of the screen, with
//! the Genesis mark (which opens Start) and the name of the app in front
//! on the left, and the network, the volume and the date on the right. The
//! time is in the island, in the middle.

use alloc::string::String;

use super::{BAR_HEIGHT, Desktop, Rect, inside, volume_symbol};
use crate::gui::icons::{self, Icon, Symbol};
use crate::gui::surface::{BLACK, BODY_STRONG, UI, corners};
use crate::gui::theme::palette;
use crate::net;

const LOGO: Rect = (8, 3, 30, 24);
const STATUS_ICON: i32 = 16;

/// Where the things on the right are.
struct Status {
    network: Rect,
    volume: Rect,
    date: Rect,
}

impl Desktop {
    pub(super) fn bar_rect(&self) -> Rect {
        (0, 0, self.width, BAR_HEIGHT)
    }

    fn bar_status(&self) -> Status {
        let date_w = UI.width(&self.date) as i32 + 16;
        let date = (self.width - 10 - date_w, 3, date_w, BAR_HEIGHT - 6);
        let volume = (date.0 - 4 - 30, 3, 30, BAR_HEIGHT - 6);
        let network = (volume.0 - 2 - 30, 3, 30, BAR_HEIGHT - 6);
        Status { network, volume, date }
    }

    /// Where the speaker is on the menu bar.
    pub(super) fn bar_volume_rect(&self) -> Rect {
        self.bar_status().volume
    }

    /// The mark is 951, the status icons and date 952 to 954.
    pub(super) fn bar_hover_key(&self, x: i32, y: i32) -> u64 {
        let status = self.bar_status();
        match () {
            _ if inside(LOGO, x, y) => 951,
            _ if inside(status.network, x, y) => 952,
            _ if inside(status.volume, x, y) => 953,
            _ if inside(status.date, x, y) => 954,
            _ => 950,
        }
    }

    /// A click on the menu bar. Returns whether it was on it.
    pub(super) fn bar_click(&mut self, x: i32, y: i32) -> bool {
        if !inside(self.bar_rect(), x, y) {
            return false;
        }
        let status = self.bar_status();
        if inside(LOGO, x, y) {
            self.open_start(!self.start.open);
        } else if inside(status.network, x, y) || inside(status.volume, x, y) {
            self.open_popup(super::popup::Kind2::Control);
        } else if inside(status.date, x, y) {
            self.open_popup(super::popup::Kind2::Notifications);
        }
        true
    }

    pub(super) fn draw_bar(&mut self) {
        let p = palette();
        let (width, hover, start_open) = (self.width, self.hover, self.start.open);
        let status = self.bar_status();
        let title = match self.focused() {
            Some(index) => UI.ellipsize(&self.windows[index].title, 360),
            None => String::from(crate::OS_NAME),
        };
        let connected = net::with(|net| net.ip() != [0; 4]).unwrap_or(false);
        let (bar, volume) = (self.bar_rect(), volume_symbol(self.settings.volume));
        let frame = &mut self.frame;
        frame.frost(bar, 0, p.glass, p.glass_amount);
        frame.blend_rect(0, BAR_HEIGHT - 1, width, 1, if p.dark { BLACK } else { p.stroke_strong }, if p.dark { 120 } else { 110 });

        let highlight = |frame: &mut crate::gui::surface::Surface, (x, y, w, h): Rect| {
            frame.round_rect(x, y, w, h, 6, p.hover, if p.dark { 34 } else { 22 }, corners::ALL);
        };
        if hover == 951 || start_open {
            highlight(frame, LOGO);
        }
        icons::draw(frame, Icon::Logo, LOGO.0 + 6, LOGO.1 + 3, 18);
        frame.draw_text(LOGO.0 + LOGO.2 + 10, BODY_STRONG.centered_top(0, BAR_HEIGHT), &title, BODY_STRONG, p.text, None);

        for (key, rect) in [(952, status.network), (953, status.volume), (954, status.date)] {
            if hover == key {
                highlight(frame, rect);
            }
        }
        let icon_y = (BAR_HEIGHT - STATUS_ICON) / 2;
        let network_color = if connected { p.text } else { p.text_tertiary };
        icons::symbol(frame, Symbol::Network, status.network.0 + 7, icon_y, STATUS_ICON, network_color);
        icons::symbol(frame, volume, status.volume.0 + 7, icon_y, STATUS_ICON, p.text);
        frame.draw_text(status.date.0 + 8, UI.centered_top(0, BAR_HEIGHT), &self.date, UI, p.text, None);
    }
}
