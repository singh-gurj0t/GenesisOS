//! Lines: text and inline boxes, broken into lines that fit beside the
//! floats, as tall as their `line-height`s and what's in them, lined up on
//! a baseline.

use alloc::borrow::Cow;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[allow(unused_imports)]
use super::{Edges, Engine, Given, Id, Marks, Whole, capitalize};
use crate::css::{Align, Kind, LineHeight, Style, Transform, VAlign};
use crate::layout::{Decoration, Font, Piece, Role};
use crate::measure::FontSpec;

/// How text looks, beyond its font: what a piece keeps.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Look {
    role: Role,
    node: Option<usize>,
    color: Option<u32>,
    underline: bool,
    strike: bool,
    visible: bool,
    /// Above and below the baseline, its line-height takes.
    above: f32,
    below: f32,
    /// How far above the baseline it sits (`vertical-align`), and moved
    /// (`position: relative`).
    raise: f32,
    moved: (f32, f32),
}

/// Something in a line.
pub(super) enum Item<'s> {
    /// (Its text is the page's own where it can be, not a copy.)
    Word { text: Cow<'s, str>, space: f32, width: f32, wrap: bool, spec: FontSpec, font: Font, look: Look, kept: bool },
    /// The line ends here: a `<br>`, a line break kept, or around a block
    /// in the line.
    Break,
    /// An inline element starts or ends: its margin, border and padding
    /// at that side, and its frame.
    Start { id: Id, frame: Option<usize>, width: f32, style: &'s Style, edges: Edges, raise: f32 },
    End { id: Id, width: f32 },
    /// A box laid out already (its margin box at the origin), to move into
    /// place: its baseline from its top.
    Atom { space: f32, wrap: bool, width: f32, height: f32, baseline: f32, marks: Marks, end: Marks, valign: VAlign, raise: f32, moved: (f32, f32) },
    Float(Id),
    /// An absolutely positioned box's place in the text.
    Anchor(Id),
    /// A float placed already.
    Done,
    /// The line ends here if anything's in it (around a block in the
    /// line): no empty line, unlike a `<br>`.
    Cut,
}

impl Item<'_> {
    /// Whether it puts something in its line.
    fn content(&self) -> bool {
        match self {
            Item::Word { .. } | Item::Atom { .. } => true,
            Item::Start { width, .. } | Item::End { width, .. } => *width > 0.0,
            _ => false,
        }
    }
}

/// What collecting a line's items carries along.
#[derive(Clone, Copy, Default)]
struct Context {
    /// A space is waiting (spaces run together), as wide as the text it's
    /// in has it (not the next word: "The <code>x</code>" has the
    /// paragraph's space, not the code's).
    space: bool,
    space_width: f32,
    raise: f32,
    moved: (f32, f32),
}

/// A box in a right-to-left line, to move once the line's turned round:
/// what it added (from, to), where it starts across and how wide it is, and
/// how it's moved (across, and its top).
type TurnedAtom = (Marks, Marks, f32, f32, (f32, f32));

/// An inline element open in the line being placed: where its box began.
#[derive(Clone, Copy)]
struct Open<'s> {
    id: Id,
    frame: Option<usize>,
    style: &'s Style,
    edges: Edges,
    left: f32,
    first: bool,
    raise: f32,
    /// Nothing's in it yet (so the space before its first word goes
    /// before its box).
    bare: bool,
}

/// What a run of lines gives.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Lines {
    pub height: f32,
    pub first_baseline: Option<f32>,
    pub last_baseline: Option<f32>,
}

/// ASCII white space, which runs together (not the no-break space).
fn white(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C')
}

impl<'a> Engine<'a> {
    /// The line-height a style's text takes above and below its baseline.
    pub(super) fn line_box(&self, style: &Style) -> (f32, f32, f32, f32) {
        let spec = self.spec(style);
        let metrics = self.measure.metrics(&spec);
        let height = style.line_px().unwrap_or(metrics.line_height.max(metrics.ascent + metrics.descent));
        let half = (height - metrics.ascent - metrics.descent) / 2.0;
        (metrics.ascent + half, metrics.descent + half, metrics.ascent, metrics.descent)
    }

    /// Lays out inline content `run` (children of block `block`) in lines
    /// from (x, y), `width` wide, beside the floats; and the floats in
    /// `waiting` (met before the run) first. Returns how tall the lines
    /// are.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn lines(&mut self, block: Id, run: &[Id], x: f32, y: f32, width: f32, cb_height: Option<f32>, waiting: &mut Vec<Id>) -> Lines {
        let Some(style) = self.style(block) else { return Lines::default() };
        // (A list used before, if there is one: lines are laid out many
        // times over, and a list grown again each time is copied each time.)
        let mut items: Vec<Item<'a>> = self.spare_items.pop().unwrap_or_default();
        let mut context = Context::default();
        for &id in run {
            self.collect(id, width, cb_height, &mut items, &mut context);
        }
        for float in waiting.drain(..) {
            self.place_float(float, x, x + width, y, cb_height);
        }
        let lines = if items.iter().any(|i| i.content() || matches!(i, Item::Break | Item::Float(_) | Item::Anchor(_))) {
            self.place(&mut items, style, x, y, width, cb_height)
        } else {
            Lines::default()
        };
        items.clear();
        self.spare_items.push(items);
        lines
    }

    /// The things to put in lines from `id` and what's inside it.
    fn collect(&mut self, id: Id, width: f32, cb_height: Option<f32>, items: &mut Vec<Item<'a>>, context: &mut Context) {
        if self.gone(id) {
            return;
        }
        if let Some(text) = self.text(id) {
            let Some(style) = self.parent(id).and_then(|p| self.style(p)) else { return };
            self.words(id, text, style, items, context);
            return;
        }
        let Some(style) = self.style(id) else { return };
        let name = self.name(id);
        if name == "br" {
            items.push(Item::Break);
            context.space = false;
            return;
        }
        if name == "wbr" {
            return;
        }
        if self.out_of_flow(id) {
            items.push(Item::Anchor(id));
            return;
        }
        if self.floated(id) {
            items.push(Item::Float(id));
            return;
        }
        let space = if context.space { context.space_width } else { 0.0 };
        if self.replaced_block(id) {
            let edges = self.edges(style, width);
            let marks = self.marks();
            let laid = self.replaced_box(id, 0.0, 0.0, width.max(0.0) + edges.margins() * 0.0, cb_height);
            let end = self.marks();
            // (Laid out as a block: its border box starts after its left
            // margin; the atom's margin box starts at the origin.)
            let w = self.page.frames.get(laid.record.frame.unwrap_or(usize::MAX)).map_or(0.0, |f| f.width);
            let left_shift = self.page.frames.get(laid.record.frame.unwrap_or(usize::MAX)).map_or(0.0, |f| f.x);
            self.shift(marks, end, edges.margin[3] - left_shift, edges.margin[0]);
            let height = laid.height + edges.margin[0] + edges.margin[2];
            // (Its baseline: its bottom, but a button the page styled has
            // its words' baseline.)
            let baseline = self.button_baseline(id, style, &edges, laid.height).map_or(height - edges.margin[2], |b| b + edges.margin[0]);
            let moved = self.inline_offset(style, width, context);
            items.push(Item::Atom { space, wrap: self.wraps_here(id), width: w + edges.margins(), height, baseline, marks, end, valign: style.boxes.valign, raise: context.raise, moved });
            context.space = false;
            return;
        }
        if self.block_level(id) {
            // A block in the line: on a line of its own.
            let edges = self.edges(style, width);
            let marks = self.marks();
            let laid = self.block_box(id, 0.0, 0.0, width, Given { bfc: true, cb_height, ..Given::default() });
            let end = self.marks();
            self.shift(marks, end, 0.0, edges.margin[0]);
            items.push(Item::Cut);
            items.push(Item::Atom { space: 0.0, wrap: true, width, height: laid.height + edges.margin[0] + edges.margin[2], baseline: laid.height + edges.margin[0], marks, end, valign: VAlign::Baseline, raise: 0.0, moved: (0.0, 0.0) });
            items.push(Item::Cut);
            context.space = false;
            return;
        }
        if matches!(style.boxes.kind, Kind::InlineBlock | Kind::InlineFlex | Kind::InlineGrid | Kind::InlineTable) {
            // A box in the line: laid out at the origin, moved into place
            // later.
            let edges = self.edges(style, width);
            let w = self.shrink_width(id, style, &edges, width);
            let marks = self.marks();
            let laid = self.block_box(id, 0.0, 0.0, width, Given { width: Some(w), bfc: true, cb_height, ..Given::default() });
            let end = self.marks();
            self.shift(marks, end, edges.margin[3], edges.margin[0]);
            let height = laid.height + edges.margin[0] + edges.margin[2];
            // Its baseline: its last line's, unless it cuts off what's in
            // it (then its bottom margin edge).
            let baseline = match laid.last_baseline {
                Some(b) if !style.boxes.clips() && style.boxes.kind == Kind::InlineBlock => b + edges.margin[0],
                Some(b) if style.boxes.kind != Kind::InlineBlock => laid.first_baseline.unwrap_or(b) + edges.margin[0],
                _ => height - edges.margin[2] + if style.boxes.clips() { edges.margin[2] } else { 0.0 },
            };
            let moved = self.inline_offset(style, width, context);
            items.push(Item::Atom { space, wrap: self.wraps_here(id), width: w + edges.margins(), height, baseline, marks, end, valign: style.boxes.valign, raise: context.raise, moved });
            context.space = false;
            return;
        }
        // An inline element: what's in it, in the line (as a link, if it is
        // one), between its margins, borders and padding.
        let saved_link = self.link;
        if let Some(link) = self.links.get(&id) {
            self.link = Some(link);
        }
        let saved = *context;
        context.moved = self.inline_offset(style, width, context);
        context.raise = saved.raise + self.raise_of(style);
        let edges = self.edges(style, width);
        let frame = self.reserve_inline_frame(id);
        let before = edges.margin[3] + edges.border[3] + edges.padding[3];
        let after = edges.margin[1] + edges.border[1] + edges.padding[1];
        items.push(Item::Start { id, frame, width: before, style, edges, raise: context.raise });
        if before > 0.0 && context.space {
            // (The space goes before the box.)
        }
        for kid in self.kids(id) {
            self.collect(kid, width, cb_height, items, context);
        }
        items.push(Item::End { id, width: after });
        let (space, space_width) = (context.space, context.space_width);
        *context = Context { space, space_width, ..saved };
        self.link = saved_link;
    }

    /// A frame for an inline element (filled in from its lines' boxes).
    fn reserve_inline_frame(&mut self, id: Id) -> Option<usize> {
        let f = self.reserve_frame(id)?;
        self.page.frames[f].inline = true;
        Some(f)
    }

    /// Whether a line may break before this atom (not in `nowrap` text).
    fn wraps_here(&self, id: Id) -> bool {
        self.parent(id).and_then(|p| self.style(p)).is_none_or(|s| s.space.wraps())
    }

    /// How far `position: relative` moves an inline element (and what's in
    /// it), with what its parents move it.
    fn inline_offset(&self, style: &Style, width: f32, context: &Context) -> (f32, f32) {
        if style.boxes.position == crate::css::Position::Relative {
            let (dx, dy) = self.relative_offset(style, width, None);
            (context.moved.0 + dx, context.moved.1 + dy)
        } else {
            context.moved
        }
    }

    /// How far `vertical-align` raises an inline element.
    fn raise_of(&self, style: &Style) -> f32 {
        match style.boxes.valign {
            VAlign::Sub => -style.size * 0.2,
            VAlign::Super => style.size * 0.35,
            VAlign::Raise(px) => px,
            _ => 0.0,
        }
    }

    /// The width of a space in this style's text.
    fn space_width(&self, style: &Style) -> f32 {
        self.measure.width(" ", &self.spec(style)) + style.word_spacing + style.letter_spacing
    }

    /// A text node's words, as its style keeps spaces and breaks.
    fn words(&mut self, id: Id, text: &'a str, style: &'a Style, items: &mut Vec<Item<'a>>, context: &mut Context) {
        let spec = self.spec(style);
        let font = self.measure.face(&spec);
        let (above, below, _, _) = self.line_box(style);
        let role = match (self.link, style.mono) {
            (Some(link), _) => Role::Link(link),
            (None, true) => Role::Code,
            (None, false) => Role::Text,
        };
        let look = Look {
            role,
            node: Some(self.element(self.parent(id).unwrap_or(id))),
            color: style.color,
            underline: style.underline,
            strike: style.strike,
            visible: style.visible,
            above,
            below,
            raise: context.raise,
            moved: context.moved,
        };
        let transformed: Cow<'a, str> = match style.transform {
            Transform::Upper => Cow::Owned(text.to_uppercase()),
            Transform::Lower => Cow::Owned(text.to_lowercase()),
            _ => Cow::Borrowed(text),
        };
        // A word as the page has it (part of `text`, not a copy) when it is
        // that.
        let source: Option<&'a str> = match transformed {
            Cow::Borrowed(t) => Some(t),
            Cow::Owned(_) => None,
        };
        let keep = |part: &str| -> Cow<'a, str> {
            if let Some(t) = source {
                let at = (part.as_ptr() as usize).wrapping_sub(t.as_ptr() as usize);
                if at <= t.len() && at + part.len() <= t.len() && t.is_char_boundary(at) && t.is_char_boundary(at + part.len()) {
                    return Cow::Borrowed(&t[at..at + part.len()]);
                }
            }
            Cow::Owned(part.to_string())
        };
        let space_width = self.space_width(style);
        let wraps = style.space.wraps();
        let measure = |engine: &Engine, word: &str| {
            let width = engine.measure.width(word, &spec);
            if style.letter_spacing != 0.0 { width + style.letter_spacing * word.chars().count() as f32 } else { width }
        };
        let push = |engine: &mut Engine<'a>, items: &mut Vec<Item<'a>>, word: &str, space: f32| {
            // Words without spaces may still break (between ideographs).
            let breaks = if wraps { engine.measure.breaks(word) } else { Vec::new() };
            let mut start = 0;
            for (k, &at) in breaks.iter().chain(core::iter::once(&word.len())).enumerate() {
                let part = &word[start..at];
                start = at;
                if part.is_empty() {
                    continue;
                }
                let shown = if part.contains('\u{A0}') { Cow::Owned(part.replace('\u{A0}', " ")) } else { keep(part) };
                let shown = if style.transform == Transform::Capitalize && k == 0 { Cow::Owned(capitalize(&shown)) } else { shown };
                let width = measure(engine, &shown);
                // A word in taller fonts (Devanagari, Arabic) makes its
                // line taller where lines are as tall as their text
                // (`line-height: normal`), as in Chrome.
                let mut look = look;
                if style.line_height == LineHeight::Normal {
                    let m = engine.measure.text_metrics(&shown, &spec);
                    let half_gap = (m.line_height - m.ascent - m.descent) / 2.0;
                    look.above = look.above.max(m.ascent + half_gap);
                    look.below = look.below.max(m.descent + half_gap);
                }
                items.push(Item::Word { text: shown, space: if k == 0 { space } else { 0.0 }, width, wrap: wraps && (k > 0 || space > 0.0), spec, font, look, kept: style.space.keeps_spaces() });
            }
        };
        if style.space.keeps_spaces() {
            // Spaces kept: each line as it is, its spaces as wide as they
            // are; tabs to the next eighth space.
            for (i, line) in transformed.split('\n').enumerate() {
                if i > 0 {
                    items.push(Item::Break);
                }
                let line = line.trim_end_matches('\r');
                let line: Cow<str> = if line.contains('\t') { Cow::Owned(line.replace('\t', "        ")) } else { Cow::Borrowed(line) };
                let mut spaces = 0usize;
                let mut word = String::new();
                for c in line.chars() {
                    if c == ' ' {
                        if !word.is_empty() {
                            push(self, items, &word, spaces as f32 * space_width);
                            word.clear();
                            spaces = 0;
                        }
                        spaces += 1;
                    } else {
                        word.push(c);
                    }
                }
                if !word.is_empty() {
                    push(self, items, &word, spaces as f32 * space_width);
                } else if spaces > 0 {
                    // Spaces at the end of a line still take room.
                    items.push(Item::Word { text: Cow::Borrowed(""), space: spaces as f32 * space_width, width: 0.0, wrap: wraps, spec, font, look, kept: true });
                }
            }
            context.space = false;
            return;
        }
        let keep_breaks = style.space.keeps_breaks();
        let lines = transformed.split(move |c: char| keep_breaks && c == '\n');
        for (i, line) in lines.enumerate() {
            if i > 0 {
                items.push(Item::Break);
                context.space = false;
            }
            let mut first = true;
            for part in line.split(white) {
                if !first {
                    context.space = true;
                    context.space_width = space_width;
                }
                first = false;
                if part.is_empty() {
                    continue;
                }
                let space = if context.space { context.space_width } else { 0.0 };
                push(self, items, part, space);
                context.space = false;
            }
        }
    }

    /// Places items in lines `width` wide from (x, y) (beside floats), in
    /// `style`'s alignment. Returns how tall the lines are.
    fn place(&mut self, items: &mut Vec<Item<'a>>, style: &'a Style, x: f32, y: f32, width: f32, cb_height: Option<f32>) -> Lines {
        let (strut_above, strut_below, _, _) = self.line_box(style);
        let strut = strut_above + strut_below;
        let indent = style.indent.of(width).unwrap_or(0.0);
        let ellipsis = style.boxes.ellipsis && style.boxes.clips() && !style.space.wraps();
        let n = items.len();
        let mut top = y;
        let mut i = 0;
        let mut first_line = true;
        let mut result = Lines::default();
        let mut open: Vec<Open<'a>> = Vec::new();
        let mut tries = 0;
        while i < n {
            tries += 1;
            if tries > n * 4 + 400 {
                break;
            }
            let (mut left, mut right) = self.space(top, strut, x, x + width);
            if first_line {
                left += indent;
            }
            // Which items go on this line.
            let mut used = 0.0f32;
            let mut has = false;
            let mut j = i;
            let mut forced = false;
            let mut later_floats: Vec<Id> = Vec::new();
            // The width of open elements' starts with nothing after them
            // yet (they go with what follows).
            let mut pending_starts = 0.0f32;
            while j < n {
                match &items[j] {
                    Item::Float(f) => {
                        // On this line if it fits beside what's there (what's
                        // there moves over), or after it.
                        let f = *f;
                        let fits = !has || {
                            let (least, most) = self.measure(f);
                            let _ = least;
                            used + most <= right - left + 0.01
                        };
                        if fits {
                            self.place_float(f, x, x + width, top, cb_height);
                            items[j] = Item::Done;
                            (left, right) = self.space(top, strut, x, x + width);
                            if first_line {
                                left += indent;
                            }
                        } else {
                            later_floats.push(f);
                        }
                        j += 1;
                        continue;
                    }
                    Item::Done => {
                        j += 1;
                        continue;
                    }
                    Item::Cut => {
                        j += 1;
                        if has {
                            forced = true;
                            break;
                        }
                        continue;
                    }
                    Item::Anchor(_) => {
                        j += 1;
                        continue;
                    }
                    Item::Break => {
                        j += 1;
                        forced = true;
                        break;
                    }
                    Item::Start { width: w, .. } => {
                        pending_starts += *w;
                        j += 1;
                        continue;
                    }
                    Item::End { width: w, .. } => {
                        used += *w;
                        has |= *w > 0.0;
                        j += 1;
                        continue;
                    }
                    Item::Word { space, width: w, wrap, kept: true, .. } if !has && !*wrap => {
                        // (Spaces kept at the start of a line stay.)
                        used += *space + pending_starts + *w;
                        pending_starts = 0.0;
                        has = true;
                        j += 1;
                    }
                    Item::Word { space, width: w, wrap, .. } | Item::Atom { space, width: w, wrap, .. } => {
                        let space = if has { *space } else { 0.0 };
                        let advance = space + pending_starts + *w;
                        if has && *wrap && used + advance > right - left + 0.01 {
                            break;
                        }
                        used += advance;
                        pending_starts = 0.0;
                        has = true;
                        j += 1;
                    }
                }
            }
            used += pending_starts;
            // Too wide for the room beside floats: below them, if that
            // helps.
            // (Floats already placed for this line stay.)
            if has
                && used > right - left + 0.01
                && (left, right) != (x + if first_line { indent } else { 0.0 }, x + width)
                && let Some(next) = self.next_float_bottom(top)
            {
                top = next;
                continue;
            }
            // Don't end a line before what can't start one: the starts of
            // elements that have nothing in this line, back to the next.
            let mut end = j;
            if !forced {
                while end > i + 1 && matches!(items[end - 1], Item::Start { .. }) {
                    end -= 1;
                }
            }
            let last_line = end >= n;
            let height = self.place_line(items, i, end, &mut open, style, (left, right), top, (strut_above, strut_below), used, ellipsis, forced || last_line, &mut result);
            top += height;
            for float in later_floats {
                self.place_float(float, x, x + width, top, cb_height);
            }
            if has {
                first_line = false;
            }
            i = end;
        }
        result.height = top - y;
        result
    }

    /// Puts items `from..to` in a line at `top`, between `left` and
    /// `right`. Returns the line's height.
    #[allow(clippy::too_many_arguments)]
    fn place_line(
        &mut self,
        items: &mut [Item<'a>],
        from: usize,
        to: usize,
        open: &mut Vec<Open<'a>>,
        style: &'a Style,
        (left, right): (f32, f32),
        top: f32,
        strut: (f32, f32),
        used: f32,
        ellipsis: bool,
        last: bool,
        result: &mut Lines,
    ) -> f32 {
        let content = items[from..to].iter().any(|i| i.content()) || !open.is_empty() && items[from..to].iter().any(|i| matches!(i, Item::End { .. }));
        if !content {
            // Just floats, anchors or breaks: a line only if a `<br>` made it.
            let anchors: Vec<Id> = items[from..to].iter().filter_map(|i| if let Item::Anchor(a) = i { Some(*a) } else { None }).collect();
            for a in anchors {
                self.wait_absolute(a, left, top);
            }
            let broke = items[from..to].iter().any(|i| matches!(i, Item::Break)) && !items[from..to].iter().any(|i| matches!(i, Item::Atom { .. }));
            let only_break = broke && (from == 0 || !matches!(items[from - 1], Item::Atom { .. }));
            if only_break && to > from && matches!(items[to - 1], Item::Break) && !(from > 0 && matches!(items[from - 1], Item::Break) && false) {
                let h = strut.0 + strut.1;
                if result.first_baseline.is_none() {
                    result.first_baseline = Some(top + strut.0);
                }
                result.last_baseline = Some(top + strut.0);
                return h;
            }
            return 0.0;
        }
        // How far above and below the baseline the line reaches.
        let (mut above, mut below) = strut;
        let mut tall = 0.0f32;
        for item in &items[from..to] {
            match item {
                Item::Word { look, .. } => {
                    above = above.max(look.above + look.raise);
                    below = below.max(look.below - look.raise);
                }
                Item::Atom { height, baseline, valign, raise, .. } => match valign {
                    VAlign::Top | VAlign::Bottom => tall = tall.max(*height),
                    VAlign::Middle => {
                        let x_height = style.size * 0.25;
                        above = above.max(height / 2.0 + x_height);
                        below = below.max(height / 2.0 - x_height);
                    }
                    VAlign::TextTop => below = below.max(height - strut.0),
                    VAlign::TextBottom => above = above.max(height - strut.1),
                    _ => {
                        above = above.max(baseline + raise);
                        below = below.max(height - baseline - raise);
                    }
                },
                Item::Start { style: s, raise, .. } => {
                    let (a, b, _, _) = self.line_box(s);
                    above = above.max(a + raise);
                    below = below.max(b - raise);
                }
                _ => {}
            }
        }
        let height = (above + below).max(tall);
        let baseline = top + above;
        result.first_baseline.get_or_insert(baseline);
        result.last_baseline = Some(baseline);
        // Across: where the line starts, and extra room between words for
        // justified lines.
        let room = right - left;
        let ends_with_break = to > from && matches!(items[to - 1], Item::Break | Item::Cut);
        let gaps = items[from..to].iter().skip(1).filter(|i| matches!(i, Item::Word { space, .. } | Item::Atom { space, .. } if *space > 0.0)).count();
        // Right to left, the line is laid out left to right and turned
        // round at the end (`turn_line`): its alignment turned round too.
        let rtl = style.rtl;
        let align = match style.align {
            Align::Start if rtl && !style.align_logical => Align::End,
            Align::End if rtl && !style.align_logical => Align::Start,
            a => a,
        };
        let (offset, stretch) = match align {
            _ if used >= room => (0.0, 0.0),
            Align::Start => (0.0, 0.0),
            Align::Center => ((room - used) / 2.0, 0.0),
            Align::End => (room - used, 0.0),
            Align::Justify if !last && !ends_with_break && gaps > 0 => (0.0, (room - used) / gaps as f32),
            Align::Justify => (0.0, 0.0),
        };
        let mut pen = left + offset;
        // Elements open from the line before start again here.
        for o in open.iter_mut() {
            o.left = pen;
            o.first = false;
        }
        let mut has = false;
        let mut cut = false;
        let group = self.group as u32;
        // (Right to left: the words' and boxes' places, and whether
        // they're left-to-right text; the boxes to move and the inline
        // elements' parts to draw once the line's turned round.)
        let first_piece = self.page.pieces.len();
        let mut spans: Vec<(f32, f32, Option<bool>)> = Vec::new();
        let mut atoms: Vec<TurnedAtom> = Vec::new();
        let mut fragments: Vec<(Open<'a>, f32, f32, bool)> = Vec::new();
        for k in from..to {
            if cut {
                break;
            }
            match &mut items[k] {
                Item::Word { text, space, width, spec, font, look, kept, .. } => {
                    let space = if has || *kept && !style.space.wraps() { *space + if *space > 0.0 && has { stretch } else { 0.0 } } else { 0.0 };
                    starts_after(open, space);
                    pen += space;
                    let mut text = core::mem::take(text);
                    let mut w = *width;
                    if ellipsis && pen + w > right + 0.01 {
                        // Cut short, ending in "…".
                        let dots = self.measure.width("…", spec);
                        while !text.is_empty() && pen + self.measure.width(&text, spec) + dots > right {
                            text.to_mut().pop();
                        }
                        cut = true;
                        if text.is_empty() && has {
                            // Nothing of this word fits: the words before
                            // are cut short instead.
                            let right_edge = right.round() as i32;
                            if let Some(last) = self.page.pieces.last_mut() {
                                let measure = self.measure;
                                let dots = measure.width("…", &last.spec);
                                while !last.text.is_empty() && last.x as f32 + measure.width(last.text.trim_end(), &last.spec) + dots > right_edge as f32 {
                                    last.text.pop();
                                }
                                let kept = last.text.trim_end().len();
                                last.text.truncate(kept);
                                last.text.push('…');
                                last.width = measure.width(&last.text, &last.spec).round() as i32;
                            }
                            break;
                        }
                        text.to_mut().push('…');
                        w = self.measure.width(&text, spec);
                    }
                    has = true;
                    if text.is_empty() {
                        pen += w;
                        continue;
                    }
                    if rtl {
                        spans.push((pen, pen + w, ltr_text(&text)));
                    }
                    let metrics = self.measure.metrics(spec);
                    let piece_y = (baseline - look.raise - metrics.ascent + look.moved.1).round() as i32;
                    let px = (pen + look.moved.0).round() as i32;
                    let pw = w.round() as i32;
                    let ph = (metrics.ascent + metrics.descent).round() as i32 + 2;
                    let tag = self.tag(look.visible);
                    // Words run on into one piece when the gap between
                    // them is what spaces drawn between them would take.
                    let space_w = self.measure.width(" ", spec).max(1.0);
                    let last_tag = self.piece_groups.last().copied();
                    let node = look.node;
                    let merged = match self.page.pieces.last_mut() {
                        Some(last)
                            if !rtl
                                && last_tag == Some(tag)
                                && last.y == piece_y
                                && last.font == *font
                                && last.spec == *spec
                                && last.role == look.role
                                && last.node == node
                                && (last.color, last.underline, last.strike) == (look.color, look.underline, look.strike)
                                && px >= last.x + last.width - 1
                                && {
                                    let gap = (px - last.x - last.width) as f32;
                                    let spaces = (gap / space_w).round();
                                    spaces <= 16.0 && (gap - spaces * space_w).abs() <= 1.0
                                } =>
                        {
                            let spaces = ((px - last.x - last.width) as f32 / space_w).round() as usize;
                            for _ in 0..spaces {
                                last.text.push(' ');
                            }
                            last.text.push_str(&text);
                            last.width = px + pw - last.x;
                            true
                        }
                        _ => false,
                    };
                    if !merged {
                        let piece = Piece { x: px, y: piece_y, width: pw, height: ph, text: text.into_owned(), font: *font, role: look.role, node, color: look.color, underline: look.underline, strike: look.strike, spec: *spec };
                        self.push_piece(piece, look.visible);
                    }
                    let _ = group;
                    pen += w;
                }
                Item::Atom { space, width, height, baseline: atom_baseline, marks, end, valign, raise, moved, .. } => {
                    let space = if has { *space + if *space > 0.0 { stretch } else { 0.0 } } else { 0.0 };
                    starts_after(open, space);
                    pen += space;
                    let atom_top = match valign {
                        VAlign::Top => top,
                        VAlign::Bottom => top + height_of_line(above, below, tall) - *height,
                        VAlign::Middle => baseline - style.size * 0.25 - *height / 2.0,
                        VAlign::TextTop => baseline - strut.0,
                        VAlign::TextBottom => baseline + strut.1 - *height,
                        _ => baseline - *atom_baseline - *raise,
                    };
                    let (marks, end, moved) = (*marks, *end, *moved);
                    if rtl {
                        atoms.push((marks, end, pen, *width, (moved.0, atom_top + moved.1)));
                        spans.push((pen, pen + *width, None));
                    } else {
                        self.shift(marks, end, pen + moved.0, atom_top + moved.1);
                    }
                    pen += *width;
                    has = true;
                }
                Item::Start { id, frame, width, style: s, edges, raise } => {
                    let (id, frame, s, edges, raise) = (*id, *frame, *s, *edges, *raise);
                    let w = *width;
                    // Its box starts after its left margin.
                    open.push(Open { id, frame, style: s, edges, left: pen + edges.margin[3], first: true, raise, bare: true });
                    pen += w;
                    if w > 0.0 {
                        has = true;
                    }
                }
                Item::End { id, width } => {
                    let (id, w) = (*id, *width);
                    if let Some(at) = open.iter().rposition(|o| o.id == id) {
                        let o = open.remove(at);
                        let right_edge = pen + o.edges.border[1] + o.edges.padding[1];
                        if rtl {
                            fragments.push((o, o.left, right_edge, true));
                        } else {
                            self.fragment(&o, o.left, right_edge, baseline, true, false);
                        }
                    }
                    pen += w;
                }
                Item::Anchor(a) => {
                    let a = *a;
                    self.wait_absolute(a, if rtl { left + right - pen } else { pen }, top);
                }
                Item::Float(_) | Item::Break | Item::Done | Item::Cut => {}
            }
        }
        // Elements going on past the line: their part in it.
        let line_end = pen;
        for o in open.clone() {
            if rtl {
                fragments.push((o, o.left, line_end, false));
            } else {
                self.fragment(&o, o.left, line_end, baseline, false, false);
            }
        }
        if rtl {
            self.turn_line(first_piece, &spans, atoms, fragments, left + right, baseline);
        }
        height
    }

    /// Turns a line laid out left to right round, for right-to-left text:
    /// what's in it is mirrored about `mirror` (its left and right edges
    /// added), but runs of left-to-right words (and what's neither way
    /// between them: numbers, punctuation) keep their order, as the Unicode
    /// Bidirectional Algorithm has them.
    fn turn_line(&mut self, first_piece: usize, spans: &[(f32, f32, Option<bool>)], atoms: Vec<TurnedAtom>, fragments: Vec<(Open<'a>, f32, f32, bool)>, mirror: f32, baseline: f32) {
        let ltr: Vec<bool> = (0..spans.len())
            .map(|i| match spans[i].2 {
                Some(ltr) => ltr,
                None => spans[..i].iter().rev().find_map(|s| s.2) == Some(true) && spans[i + 1..].iter().find_map(|s| s.2) == Some(true),
            })
            .collect();
        let mut runs: Vec<(f32, f32)> = Vec::new();
        let mut i = 0;
        while i < spans.len() {
            if ltr[i] {
                let start = i;
                while i + 1 < spans.len() && ltr[i + 1] {
                    i += 1;
                }
                runs.push((spans[start].0, spans[i].1));
            }
            i += 1;
        }
        // Where something from `l` to `r` goes: its new left.
        let turn = |l: f32, r: f32| match runs.iter().find(|&&(a, b)| l >= a - 0.5 && r <= b + 0.5) {
            Some(&(a, b)) => mirror - b + (l - a),
            None => mirror - r,
        };
        for piece in &mut self.page.pieces[first_piece..] {
            let l = piece.x as f32;
            piece.x = turn(l, l + piece.width as f32).round() as i32;
        }
        for (marks, end, x, width, moved) in atoms {
            self.shift(marks, end, turn(x, x + width) + moved.0, moved.1);
        }
        for (o, l, r, last) in fragments {
            let left = turn(l, r);
            self.fragment(&o, left, left + (r - l), baseline, last, true);
        }
    }

    /// An inline element's box in one line, from `left` to `right` (its
    /// border box's sides): its background and borders, and its frame. Its
    /// first part has its start's border, and its last its end's: on the
    /// right and left if the line's been `turned` round.
    #[allow(clippy::too_many_arguments)]
    fn fragment(&mut self, open: &Open, left: f32, right: f32, baseline: f32, last: bool, turned: bool) {
        let style = open.style;
        let (_, _, ascent, descent) = self.line_box(style);
        let e = &open.edges;
        let top = baseline - open.raise - ascent - e.padding[0] - e.border[0];
        let bottom = baseline - open.raise + descent + e.padding[2] + e.border[2];
        let (on_left, on_right) = if turned { (last, open.first) } else { (open.first, last) };
        if right <= left && !(open.first && last) {
            return;
        }
        let (x, y, w, h) = (left.round() as i32, top.round() as i32, (right - left).round() as i32, (bottom - top).round() as i32);
        let group = if style.visible { self.group as u32 } else { super::HIDDEN };
        let sequence = self.next_sequence();
        if w > 0 && h > 0 {
            let radius = style.boxes.radius.of((right - left).min(bottom - top)).unwrap_or(0.0).min((bottom - top) / 2.0).round() as i32;
            if let Some((color, alpha)) = style.boxes.fill.filter(|_| !style.boxes.masked) {
                self.push_decoration(Decoration::Fill { x, y, width: w, height: h, color, radius, alpha }, group, sequence);
            }
            let colors: [u32; 4] = core::array::from_fn(|i| style.boxes.border_color[i].or(style.color).unwrap_or(0));
            let [bt, br, bb, bl] = e.border.map(|b| b.round() as i32);
            let sides = [(x, y, w, bt, 0), (x + w - br, y, if on_right { br } else { 0 }, h, 1), (x, y + h - bb, w, bb, 2), (x, y, if on_left { bl } else { 0 }, h, 3)];
            for (sx, sy, sw, sh, i) in sides {
                if sw > 0 && sh > 0 && !style.boxes.border_clear[i] {
                    self.push_decoration(Decoration::Fill { x: sx, y: sy, width: sw, height: sh, color: colors[i], radius: 0, alpha: 255 }, group, sequence);
                }
            }
        }
        if let Some(f) = open.frame {
            let frame = &mut self.page.frames[f];
            if frame.width == 0.0 && frame.height == 0.0 {
                (frame.x, frame.y, frame.width, frame.height) = (left, top, (right - left).max(0.0), bottom - top);
            } else {
                let (x0, y0) = (frame.x.min(left), frame.y.min(top));
                let (x1, y1) = ((frame.x + frame.width).max(right), (frame.y + frame.height).max(bottom));
                (frame.x, frame.y, frame.width, frame.height) = (x0, y0, x1 - x0, y1 - y0);
            }
            frame.border = e.border;
            frame.padding = e.padding;
        }
    }
}

/// Something goes in the open elements, after `space`: the space goes
/// before the boxes of those it's the first thing in, as in browsers.
fn starts_after(open: &mut [Open], space: f32) {
    for o in open.iter_mut().filter(|o| o.bare) {
        o.left += space;
        o.bare = false;
    }
}

/// Which way a word's letters run: left to right (`Some(true)`), right to
/// left (`Some(false)`), or neither (numbers, punctuation).
fn ltr_text(text: &str) -> Option<bool> {
    use genesis_text::unicode::{BidiClass, bidi_class};
    text.chars().find_map(|c| match bidi_class(c) {
        BidiClass::L => Some(true),
        BidiClass::R | BidiClass::AL => Some(false),
        _ => None,
    })
}

fn height_of_line(above: f32, below: f32, tall: f32) -> f32 {
    (above + below).max(tall)
}

