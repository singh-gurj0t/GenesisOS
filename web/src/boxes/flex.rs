//! Flexbox, grids and tables; and how wide boxes need to be (their least
//! and most widths, for shrinking to fit).

use alloc::vec;
use alloc::vec::Vec;

#[allow(unused_imports)]
use super::{Engine, Flowed, Given, Id, Laid, Record, Strut, Whole};
use crate::css::{Columns, Cross, Justify, Kind, Length, Side, Style};
use crate::html::Control;
use crate::layout::{self, Decoration, Font};

/// A flex item before its row's sizes are worked out.
#[derive(Clone, Copy, Debug)]
struct FlexItem {
    id: Id,
    basis: f32,
    least: f32,
    grow: f32,
    shrink: f32,
    margins: f32,
    auto_left: bool,
    auto_right: bool,
    cross: Cross,
    /// Its height is auto (so it may be stretched).
    auto_height: bool,
}

impl<'a> Engine<'a> {
    /// A container's flex or grid items: its children that have boxes and
    /// are in the flow (text as items too, if it isn't just spaces), in
    /// `order`. Absolutely positioned children wait for their containing
    /// block, from the container's top-left.
    fn items(&mut self, id: Id, x: f32, y: f32) -> Vec<Id> {
        let mut items = Vec::new();
        for kid in self.kids(id) {
            if self.gone(kid) {
                continue;
            }
            if self.out_of_flow(kid) {
                self.wait_absolute(kid, x, y);
                continue;
            }
            if let Some(text) = self.text(kid)
                && text.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C'))
            {
                continue;
            }
            items.push(kid);
        }
        items.sort_by_key(|&k| self.style(k).map_or(0, |s| s.boxes.order));
        items
    }

    /// Makes a laid-out box taller (or shorter), its background and
    /// borders with it: a stretched flex item, a grid item, a cell.
    fn stretch(&mut self, record: &Record, from_height: f32, to_height: f32) {
        let d = to_height - from_height;
        if d.abs() < 0.01 {
            return;
        }
        let Some(f) = record.frame else { return };
        let frame = self.page.frames[f];
        let top = frame.y.round() as i32;
        let bottom = (frame.y + frame.height).round() as i32;
        let (bt, bb) = (frame.border[0].round() as i32, frame.border[2].round() as i32);
        let di = (frame.y + to_height).round() as i32 - bottom;
        for k in record.decorations.0..record.decorations.1.min(self.page.decorations.len()) {
            if let Decoration::Fill { y, height, .. } = &mut self.page.decorations[k] {
                let reaches = (*y + *height - bottom).abs() <= bb + 1;
                let from_top = *y <= top + bt + 1;
                if reaches && from_top {
                    *height += di;
                } else if reaches {
                    *y += di;
                }
            }
        }
        self.page.frames[f].height = to_height;
        self.page.frames[f].content.1 += d;
        if let Some(c) = record.clip {
            self.page.clips[c].area.height += di;
        }
    }

    /// Flexbox: items in a row (wrapping into more rows), or a column.
    pub(super) fn flex(&mut self, id: Id, style: &Style, x: f32, y: f32, width: f32, cb_height: Option<f32>) -> Flowed {
        let b = &style.boxes;
        let mut items = self.items(id, x, y);
        if b.reverse {
            items.reverse();
        }
        let container_height = match b.height {
            Length::Auto => None,
            Length::Px(_) => b.height.of(0.0).map(|h| if b.border_box { h - self.edges(style, width).vertical() } else { h }),
            other => cb_height.and_then(|h| other.of(h)).map(|h| if b.border_box { h - self.edges(style, width).vertical() } else { h }),
        };
        if !b.row {
            // A column fills its height, or at least its min-height.
            let least = match b.min_height {
                Length::Auto => None,
                Length::Px(_) => b.min_height.of(0.0),
                other => cb_height.and_then(|h| other.of(h)),
            }
            .map(|h| if b.border_box { h - self.edges(style, width).vertical() } else { h });
            return self.flex_column(id, style, &items, x, y, width, container_height.or(least));
        }
        // Each item's size before growing or shrinking, and its least.
        let sizes: Vec<FlexItem> = items
            .iter()
            .map(|&item| {
                let (least, most) = self.measure(item);
                let Some(s) = self.style(item) else {
                    return FlexItem { id: item, basis: most, least, grow: 0.0, shrink: 1.0, margins: 0.0, auto_left: false, auto_right: false, cross: b.cross, auto_height: true };
                };
                let edges = self.edges(s, width);
                let margins = edges.margins();
                let basis = Self::border_width(s, &edges, s.boxes.basis, width).or_else(|| Self::border_width(s, &edges, s.boxes.width, width)).unwrap_or((most - margins).max(0.0));
                let basis = Self::clamp_width(s, &edges, basis, width);
                // An item shrinks no smaller than what's in it needs (or its
                // min-width, or its width if that's less), unless it cuts off
                // what's in it.
                let floor = match Self::border_width(s, &edges, s.boxes.min_width, width) {
                    Some(min) => min,
                    None if s.boxes.clips() => edges.horizontal(),
                    None => {
                        let content = self.content_least(item, s, &edges);
                        match Self::border_width(s, &edges, s.boxes.width, width) {
                            Some(set) => content.min(set),
                            None => content,
                        }
                    }
                };
                FlexItem {
                    id: item,
                    basis,
                    least: floor,
                    grow: s.boxes.grow,
                    shrink: s.boxes.shrink,
                    margins,
                    auto_left: edges.auto[3],
                    auto_right: edges.auto[1],
                    cross: s.boxes.align_self.unwrap_or(b.cross),
                    auto_height: s.boxes.height == Length::Auto,
                }
            })
            .collect();
        // Rows of items.
        let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
        let mut used = 0.0;
        for (i, item) in sizes.iter().enumerate() {
            let row = rows.last_mut().expect("a row");
            let gap = if row.is_empty() { 0.0 } else { b.gap.1 };
            if b.wrap && !row.is_empty() && used + gap + item.basis + item.margins > width + 0.01 {
                rows.push(vec![i]);
                used = item.basis + item.margins;
                continue;
            }
            row.push(i);
            used += gap + item.basis + item.margins;
        }
        let single = rows.len() == 1;
        let mut cursor = y;
        let mut first_baseline = None;
        for (r, row) in rows.iter().enumerate() {
            if r > 0 {
                cursor += b.gap.0;
            }
            let gaps = b.gap.1 * row.len().saturating_sub(1) as f32;
            let mut widths: Vec<f32> = row.iter().map(|&i| sizes[i].basis).collect();
            let outer = |widths: &[f32]| widths.iter().zip(row).map(|(w, &i)| w + sizes[i].margins).sum::<f32>() + gaps;
            let mut free = width - outer(&widths);
            // Growing (or shrinking), keeping each between its least and
            // most, sharing out again what that leaves.
            let mut frozen = vec![false; row.len()];
            for _ in 0..4 {
                if free.abs() < 0.01 {
                    break;
                }
                let growing = free > 0.0;
                let weight: f32 = row.iter().enumerate().filter(|(k, _)| !frozen[*k]).map(|(k, &i)| if growing { sizes[i].grow } else { sizes[i].shrink * widths[k].max(0.0) }).sum();
                if weight <= 0.0 {
                    break;
                }
                let mut changed = false;
                for (k, &i) in row.iter().enumerate() {
                    if frozen[k] {
                        continue;
                    }
                    let share = if growing { sizes[i].grow } else { sizes[i].shrink * widths[k].max(0.0) } / weight;
                    let wanted = widths[k] + free * share;
                    let s = self.style(sizes[i].id);
                    let most = s.and_then(|s| Self::border_width(s, &self.edges(s, width), s.boxes.max_width, width)).unwrap_or(f32::MAX);
                    let clamped = wanted.max(sizes[i].least).min(most);
                    if (clamped - wanted).abs() > 0.01 {
                        frozen[k] = true;
                    }
                    if (clamped - widths[k]).abs() > 0.001 {
                        changed = true;
                    }
                    widths[k] = clamped;
                }
                free = width - outer(&widths);
                if !changed {
                    break;
                }
            }
            let free = free.max(0.0);
            // Auto margins take what's free first.
            let autos = row.iter().map(|&i| sizes[i].auto_left as usize + sizes[i].auto_right as usize).sum::<usize>();
            let per_auto = if autos > 0 { free / autos as f32 } else { 0.0 };
            let n = row.len() as f32;
            // Backwards, the row starts at the right.
            let justify = match (b.reverse, b.justify) {
                (true, Justify::Start) => Justify::End,
                (true, Justify::End) => Justify::Start,
                (_, j) => j,
            };
            let (start, between) = if autos > 0 {
                (0.0, 0.0)
            } else {
                match justify {
                    Justify::Start => (0.0, 0.0),
                    Justify::Center => (free / 2.0, 0.0),
                    Justify::End => (free, 0.0),
                    Justify::Between if n > 1.0 => (0.0, free / (n - 1.0)),
                    Justify::Between => (0.0, 0.0),
                    Justify::Around => (free / n / 2.0, free / n),
                    Justify::Evenly => (free / (n + 1.0), free / (n + 1.0)),
                }
            };
            let mut left = x + start;
            let mut placed: Vec<(usize, super::Marks, super::Marks, Laid, f32)> = Vec::new();
            // (Each item's margin box, across.)
            let mut spans: Vec<(f32, f32)> = Vec::new();
            let mut line_height = 0.0f32;
            for (k, &i) in row.iter().enumerate() {
                let item = sizes[i].id;
                // (Right to left, the row's turned round after: its left
                // auto margins come after it here.)
                let (auto_before, auto_after) = if style.rtl { (sizes[i].auto_right, sizes[i].auto_left) } else { (sizes[i].auto_left, sizes[i].auto_right) };
                if auto_before {
                    left += per_auto;
                }
                let marks = self.marks();
                let (laid, top_margin, bottom_margin) = self.flex_item(item, left, cursor, widths[k], container_height.filter(|_| single));
                placed.push((i, marks, self.marks(), laid, top_margin));
                spans.push((left, widths[k] + sizes[i].margins));
                line_height = line_height.max(laid.height + top_margin + bottom_margin);
                left += widths[k] + sizes[i].margins + b.gap.1 + between;
                if auto_after {
                    left += per_auto;
                }
            }
            // Right to left, a row starts at the right: turned round within
            // the container.
            if style.rtl {
                for (&(_, marks, end, _, _), &(left, outer)) in placed.iter().zip(&spans) {
                    self.shift(marks, end, 2.0 * x + width - 2.0 * left - outer, 0.0);
                }
            }
            // A single row fills the container's height, if it has one.
            if single && let Some(h) = container_height {
                line_height = line_height.max(h);
            }
            // Across: stretched, or to the middle or the end of the row.
            for (i, marks, end, laid, top_margin) in placed {
                let item = &sizes[i];
                let outer_height = laid.height + top_margin + self.style(item.id).map_or(0.0, |s| self.edges(s, width).margin[2]);
                match item.cross {
                    Cross::Stretch if item.auto_height => {
                        let to = laid.height + (line_height - outer_height);
                        self.stretch(&laid.record, laid.height, to);
                    }
                    Cross::Center => self.shift(marks, end, 0.0, (line_height - outer_height) / 2.0),
                    Cross::End => self.shift(marks, end, 0.0, line_height - outer_height),
                    _ => {}
                }
                if first_baseline.is_none() {
                    first_baseline = laid.first_baseline.map(|b| b + cursor + top_margin);
                }
            }
            cursor += line_height;
        }
        Flowed { height: cursor - y, first_baseline, last_baseline: first_baseline, ..Flowed::default() }
    }

    /// A flex row's item at (x, y), its border box `width` wide. Returns
    /// how it was laid out, and its top and bottom margins.
    fn flex_item(&mut self, item: Id, x: f32, y: f32, width: f32, cb_height: Option<f32>) -> (Laid, f32, f32) {
        if self.text(item).is_some() {
            let parent = self.parent(item).unwrap_or(item);
            let mut none = Vec::new();
            let lines = self.lines(parent, &[item], x, y, width, cb_height, &mut none);
            let laid = Laid { height: lines.height, first_baseline: lines.first_baseline.map(|b| b - y), last_baseline: lines.last_baseline.map(|b| b - y), ..Laid::default() };
            return (laid, 0.0, 0.0);
        }
        let Some(style) = self.style(item) else { return (Laid::default(), 0.0, 0.0) };
        let edges = self.edges(style, width);
        let laid = if self.replaced_block(item) && !self.fields.contains_key(&item) {
            self.replaced_box(item, x, y + edges.margin[0], width + edges.margins(), cb_height)
        } else {
            self.block_box(item, x + edges.margin[3], y + edges.margin[0], width, Given { width: Some(width), bfc: true, cb_height, ..Given::default() })
        };
        (laid, edges.margin[0], edges.margin[2])
    }

    /// A flex column: items one under another, stretched across (or as
    /// wide as they need, placed as `align-items` says), growing to fill a
    /// container of a set height.
    #[allow(clippy::too_many_arguments)]
    fn flex_column(&mut self, _id: Id, style: &Style, items: &[Id], x: f32, y: f32, width: f32, container_height: Option<f32>) -> Flowed {
        let b = &style.boxes;
        let mut cursor = y;
        let mut placed: Vec<(Id, super::Marks, super::Marks, Laid, f32)> = Vec::new();
        let mut first_baseline = None;
        for (i, &item) in items.iter().enumerate() {
            if i > 0 {
                cursor += b.gap.0;
            }
            let marks = self.marks();
            let (laid, outer) = if self.text(item).is_some() {
                let parent = self.parent(item).unwrap_or(item);
                let mut none = Vec::new();
                let lines = self.lines(parent, &[item], x, cursor, width, container_height, &mut none);
                (Laid { height: lines.height, first_baseline: lines.first_baseline.map(|b| b - cursor), ..Laid::default() }, lines.height)
            } else if let Some(s) = self.style(item) {
                let edges = self.edges(s, width);
                let cross = s.boxes.align_self.unwrap_or(b.cross);
                let inner = (width - edges.margins()).max(0.0);
                let (w, left) = match Self::border_width(s, &edges, s.boxes.width, width) {
                    Some(w) => {
                        let w = Self::clamp_width(s, &edges, w, width);
                        let left = match cross {
                            Cross::Center => x + edges.margin[3] + (inner - w) / 2.0,
                            Cross::End => x + edges.margin[3] + inner - w,
                            _ => x + edges.margin[3],
                        };
                        (w, left)
                    }
                    None if cross != Cross::Stretch || edges.auto[1] || edges.auto[3] => {
                        let w = self.shrink_width(item, s, &edges, width);
                        let free = inner - w;
                        let left = if edges.auto[3] && edges.auto[1] {
                            x + edges.margin[3] + free / 2.0
                        } else if edges.auto[3] {
                            x + edges.margin[3] + free
                        } else {
                            match cross {
                                Cross::Center => x + edges.margin[3] + free / 2.0,
                                Cross::End => x + edges.margin[3] + free,
                                _ => x + edges.margin[3],
                            }
                        };
                        (w, left)
                    }
                    None => (Self::clamp_width(s, &edges, inner, width), x + edges.margin[3]),
                };
                let laid = if self.replaced_block(item) && !self.fields.contains_key(&item) {
                    self.replaced_box(item, left - edges.margin[3], cursor + edges.margin[0], w + edges.margins(), container_height)
                } else {
                    self.block_box(item, left, cursor + edges.margin[0], width, Given { width: Some(w), bfc: true, cb_height: container_height, ..Given::default() })
                };
                let outer = laid.height + edges.margin[0] + edges.margin[2];
                (laid, outer)
            } else {
                continue;
            };
            if first_baseline.is_none() {
                first_baseline = laid.first_baseline.map(|b| b + cursor);
            }
            placed.push((item, marks, self.marks(), laid, outer));
            cursor += outer;
        }
        let mut height = cursor - y;
        // In a column of a set height: growing into what's free, then
        // `justify-content`.
        if let Some(h) = container_height {
            let mut free = h - height;
            if free > 0.0 {
                let grow: f32 = placed.iter().map(|(id, ..)| self.style(*id).map_or(0.0, |s| s.boxes.grow)).sum();
                if grow > 0.0 {
                    let mut moved = 0.0;
                    for (id, marks, end, laid, _) in placed.iter_mut() {
                        self.shift(*marks, *end, 0.0, moved);
                        let g = self.style(*id).map_or(0.0, |s| s.boxes.grow);
                        if g > 0.0 {
                            let extra = free * g / grow;
                            let record = laid.record;
                            self.stretch(&record, laid.height, laid.height + extra);
                            moved += extra;
                        }
                    }
                    free = 0.0;
                }
                let n = placed.len() as f32;
                let (start, between) = match b.justify {
                    Justify::Center => (free / 2.0, 0.0),
                    Justify::End => (free, 0.0),
                    Justify::Between if n > 1.0 => (0.0, free / (n - 1.0)),
                    Justify::Around if n > 0.0 => (free / n / 2.0, free / n),
                    Justify::Evenly => (free / (n + 1.0), free / (n + 1.0)),
                    _ => (0.0, 0.0),
                };
                if start > 0.0 || between > 0.0 {
                    for (k, (_, marks, end, ..)) in placed.iter().enumerate() {
                        self.shift(*marks, *end, 0.0, start + between * k as f32);
                    }
                }
            }
            height = height.max(h);
        }
        Flowed { height, first_baseline, last_baseline: first_baseline, ..Flowed::default() }
    }

    /// A grid: items placed in its rows and columns (in a named area, at
    /// set lines, or in the next free cells), rows as tall as their items
    /// (or as set), items stretched or aligned in their cells.
    pub(super) fn grid(&mut self, id: Id, style: &Style, x: f32, y: f32, width: f32, cb_height: Option<f32>) -> Flowed {
        let b = &style.boxes;
        let (gap_row, gap_column) = b.gap;
        let items = self.items(id, x, y);
        let mut tracks: Vec<f32> = match &b.columns {
            Columns::Tracks(tracks) => tracks.clone(),
            Columns::Fill(least) => {
                let n = ((width + gap_column) / (least + gap_column)).floor().max(1.0) as usize;
                vec![-1.0; n.min(24)]
            }
            Columns::None => Vec::new(),
        };
        let areas = b.areas.clone();
        if let Some(areas) = &areas {
            while tracks.len() < areas.columns {
                tracks.push(-1.0);
            }
        }
        if tracks.is_empty() {
            tracks.push(-1.0);
        }
        // Columns: set ones, then shares (`fr`, and auto) of what's left.
        let fixed: f32 = tracks.iter().filter(|t| **t >= 0.0).sum();
        let shares: f32 = tracks.iter().filter(|t| **t < 0.0).map(|t| -t).sum();
        let left_over = (width - fixed - gap_column * (tracks.len().saturating_sub(1)) as f32).max(0.0);
        let widths: Vec<f32> = tracks.iter().map(|&t| if t >= 0.0 { t } else { left_over * -t / shares.max(1.0) }).collect();
        let n = widths.len();
        // Where each item goes: first row and column, rows and columns.
        let mut taken: Vec<Vec<bool>> = Vec::new();
        let mut cells: Vec<(Id, usize, usize, usize, usize)> = Vec::new();
        let (mut row, mut column) = (0usize, 0usize);
        let line = |l: i16, count: usize| -> usize { if l > 0 { (l as usize - 1).min(count) } else { (count as i16 + 1 + l).max(0) as usize } };
        let explicit_rows = areas.as_ref().map_or(0, |a| a.rows).max(match &b.rows {
            Columns::Tracks(t) => t.len(),
            _ => 0,
        });
        for &item in &items {
            let s = self.style(item).map(|s| &s.boxes);
            let named = s.and_then(|s| s.area.as_ref()).zip(areas.as_ref()).and_then(|(name, areas)| areas.find(name));
            let (r0, c0, rows, cols) = match named {
                Some(area) => area,
                None => {
                    let (cs, ce, cspan) = s.map_or((0, 0, 0), |s| (s.column_start, s.column_end, s.column_span));
                    let (rs, re, rspan) = s.map_or((0, 0, 0), |s| (s.row_start, s.row_end, s.row_span));
                    // A span set by its lines, or by `span`.
                    let place = |start: i16, end: i16, span: u16, count: usize| -> (Option<usize>, usize) {
                        let span = span.max(1) as usize;
                        match (start != 0, end != 0) {
                            (true, true) => {
                                let (a, z) = (line(start, count), line(end, count));
                                (Some(a.min(z)), a.abs_diff(z).max(1))
                            }
                            (true, false) => (Some(line(start, count)), span),
                            (false, true) => (Some(line(end, count).saturating_sub(span)), span),
                            (false, false) => (None, span),
                        }
                    };
                    let (cfirst, cols) = place(cs, ce, cspan, n);
                    let cols = cols.min(n);
                    let (rfirst, rows) = place(rs, re, rspan, explicit_rows.max(1));
                    let cfirst = cfirst.map(|c| c.min(n - cols));
                    // The next free cells (after the last item placed).
                    let free = |taken: &Vec<Vec<bool>>, r: usize, c: usize| (r..r + rows).all(|rr| (c..c + cols).all(|cc| !taken.get(rr).and_then(|t| t.get(cc)).copied().unwrap_or(false)));
                    match (rfirst, cfirst) {
                        (Some(r), Some(c)) => (r, c, rows, cols),
                        (Some(r), None) => {
                            let c = (0..=n - cols).find(|&c| free(&taken, r, c)).unwrap_or(0);
                            (r, c, rows, cols)
                        }
                        (None, c) => {
                            let mut guard = 0;
                            loop {
                                let at = c.unwrap_or(column);
                                if c.is_some() && at < column {
                                    row += 1;
                                }
                                if at + cols <= n && free(&taken, row, at) {
                                    column = at;
                                    break;
                                }
                                if c.is_some() {
                                    row += 1;
                                } else if column + 1 + cols <= n {
                                    column += 1;
                                } else {
                                    row += 1;
                                    column = 0;
                                }
                                guard += 1;
                                if guard > 10_000 {
                                    break;
                                }
                            }
                            let placed = (row, column, rows, cols);
                            column += cols;
                            if column >= n {
                                column = 0;
                                row += 1;
                            }
                            placed
                        }
                    }
                }
            };
            let cols = cols.max(1).min(n.saturating_sub(c0).max(1));
            if taken.len() < r0 + rows {
                taken.resize(r0 + rows, vec![false; n]);
            }
            for rr in r0..r0 + rows {
                for cc in c0..(c0 + cols).min(n) {
                    taken[rr][cc] = true;
                }
            }
            cells.push((item, r0, c0.min(n - 1), rows.max(1), cols));
        }
        let count = cells.iter().map(|c| c.1 + c.3).max().unwrap_or(0).max(explicit_rows);
        let set_rows: Vec<f32> = match &b.rows {
            Columns::Tracks(t) => t.clone(),
            _ => Vec::new(),
        };
        // Rows down: each as tall as the items starting in it that span
        // only it (or as set); items spanning more add to their last.
        let mut tops = vec![0.0f32; count + 1];
        let mut heights = vec![0.0f32; count];
        let mut needs = vec![0.0f32; count];
        let mut laid_out: Vec<(Id, usize, usize, super::Marks, super::Marks, Laid, f32)> = Vec::new();
        let mut first_baseline = None;
        let mut cursor = y;
        for r in 0..count {
            if r > 0 {
                cursor += gap_row;
            }
            tops[r] = cursor;
            let mut height = set_rows.get(r).copied().filter(|h| *h >= 0.0).unwrap_or(b.auto_rows);
            let set = set_rows.get(r).is_some_and(|h| *h >= 0.0);
            for &(item, _, c, rows, cols) in cells.iter().filter(|c| c.1 == r) {
                let offset = widths[..c].iter().sum::<f32>() + gap_column * c as f32;
                let w = widths[c..(c + cols).min(n)].iter().sum::<f32>() + gap_column * (cols - 1) as f32;
                // (Right to left, the columns start at the right.)
                let left = if style.rtl { x + width - offset - w } else { x + offset };
                let marks = self.marks();
                let (laid, outer) = self.grid_item(item, left, cursor, w, cb_height);
                if first_baseline.is_none() {
                    first_baseline = laid.first_baseline.map(|b| b + cursor);
                }
                if rows == 1 {
                    if !set {
                        height = height.max(outer);
                    }
                } else {
                    let last = (r + rows - 1).min(count - 1);
                    needs[last] = needs[last].max(cursor + outer);
                }
                laid_out.push((item, r, rows, marks, self.marks(), laid, outer));
            }
            if !set && needs[r] > 0.0 {
                height = height.max(needs[r] - cursor);
            }
            heights[r] = height;
            cursor += height;
        }
        tops[count] = cursor;
        // Across each item's rows: stretched, or to the middle or the end.
        for (item, r, rows, marks, end, laid, outer) in laid_out {
            let last = (r + rows - 1).min(count.saturating_sub(1));
            let room = if count == 0 { 0.0 } else { tops[last] + heights[last] - tops[r] };
            let cross = self.style(item).map_or(b.cross, |s| s.boxes.align_self.unwrap_or(b.cross));
            let auto = self.style(item).is_some_and(|s| s.boxes.height == Length::Auto);
            match cross {
                Cross::Stretch if auto && room > outer => {
                    let record = laid.record;
                    self.stretch(&record, laid.height, laid.height + room - outer);
                }
                Cross::Center => self.shift(marks, end, 0.0, (room - outer) / 2.0),
                Cross::End => self.shift(marks, end, 0.0, room - outer),
                _ => {}
            }
        }
        Flowed { height: (cursor - y).max(0.0), first_baseline, last_baseline: first_baseline, ..Flowed::default() }
    }

    /// A grid item in a cell `width` wide (with its margins); returns how
    /// it was laid out and its height with margins.
    fn grid_item(&mut self, item: Id, x: f32, y: f32, width: f32, cb_height: Option<f32>) -> (Laid, f32) {
        if self.text(item).is_some() {
            let parent = self.parent(item).unwrap_or(item);
            let mut none = Vec::new();
            let lines = self.lines(parent, &[item], x, y, width, cb_height, &mut none);
            return (Laid { height: lines.height, first_baseline: lines.first_baseline.map(|b| b - y), ..Laid::default() }, lines.height);
        }
        let Some(style) = self.style(item) else { return (Laid::default(), 0.0) };
        let edges = self.edges(style, width);
        let inner = (width - edges.margins()).max(0.0);
        let w = match Self::border_width(style, &edges, style.boxes.width, width) {
            Some(w) => Self::clamp_width(style, &edges, w, width).min(inner.max(w.min(inner))),
            None => Self::clamp_width(style, &edges, inner, width),
        };
        let laid = if self.replaced_block(item) && !self.fields.contains_key(&item) {
            self.replaced_box(item, x, y + edges.margin[0], width, cb_height)
        } else {
            self.block_box(item, x + edges.margin[3], y + edges.margin[0], width, Given { width: Some(w), bfc: true, cb_height, ..Given::default() })
        };
        let outer = laid.height + edges.margin[0] + edges.margin[2];
        (laid, outer)
    }

    // Tables.

    /// A table's rows, inside it or its row groups (cells straight inside
    /// it make a row), and its captions.
    pub(super) fn table_rows(&self, table: Id) -> (Vec<Id>, Vec<Id>) {
        let mut rows = Vec::new();
        let mut captions = Vec::new();
        let mut head = Vec::new();
        let mut foot = Vec::new();
        for child in self.kids(table) {
            if self.gone(child) || self.text(child).is_some() {
                continue;
            }
            let kind = self.style(child).map(|s| s.boxes.kind);
            match self.name(child) {
                "caption" => captions.push(child),
                "thead" => head.extend(self.kids(child).into_iter().filter(|&r| !self.gone(r) && self.text(r).is_none())),
                "tfoot" => foot.extend(self.kids(child).into_iter().filter(|&r| !self.gone(r) && self.text(r).is_none())),
                "tbody" => rows.extend(self.kids(child).into_iter().filter(|&r| !self.gone(r) && self.text(r).is_none())),
                _ if kind == Some(Kind::Cell) => {
                    // Cells straight in a table: a row of their own (the
                    // table stands for it).
                    if !rows.contains(&table) {
                        rows.push(table);
                    }
                }
                _ if kind == Some(Kind::Block) && self.kids(child).iter().any(|&r| self.style(r).is_some_and(|s| s.boxes.kind == Kind::Row)) => {
                    rows.extend(self.kids(child).into_iter().filter(|&r| !self.gone(r) && self.text(r).is_none()));
                }
                _ => rows.push(child),
            }
        }
        head.extend(rows);
        head.extend(foot);
        (head, captions)
    }

    pub(super) fn cells(&self, row: Id) -> Vec<Id> {
        self.kids(row).into_iter().filter(|&c| !self.gone(c) && self.text(c).is_none() && !self.out_of_flow(c) && !(self.name(c) == "caption")).filter(|&c| row != c).collect::<Vec<_>>().into_iter().filter(|&c| self.style(c).is_none_or(|s| s.boxes.kind != Kind::Row || self.name(row) != "table")).collect()
    }

    fn span(&self, cell: Id) -> usize {
        if cell >= self.parts {
            return 1;
        }
        self.tree.attribute(cell, "colspan").and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(1).clamp(1, 50)
    }

    /// The space between a table's cells.
    fn spacing(style: &Style) -> f32 {
        style.boxes.spacing.unwrap_or(0.0)
    }

    /// The least width what's in a box needs (not counting a width it's
    /// set to): its border box's.
    fn content_least(&mut self, id: Id, style: &Style, edges: &super::Edges) -> f32 {
        if self.replaced_block(id) || self.text(id).is_some() {
            return (self.measure(id).0 - edges.margins()).max(0.0);
        }
        let mut least = 0.0f32;
        for kid in self.kids(id) {
            if self.gone(kid) || self.out_of_flow(kid) {
                continue;
            }
            least = least.max(self.measure(kid).0);
        }
        let _ = style;
        least + edges.horizontal()
    }

    /// Column widths for these rows, as their contents need in `width`:
    /// shrunk toward their least if they don't fit, and (if `fill`)
    /// stretched to fill it.
    pub(super) fn column_widths(&mut self, rows: &[Id], width: f32, fill: bool, table: &Style) -> Vec<f32> {
        let spacing = Self::spacing(table);
        let mut most: Vec<f32> = Vec::new();
        let mut least: Vec<f32> = Vec::new();
        let mut set: Vec<Option<f32>> = Vec::new();
        for &row in rows {
            let mut column = 0;
            for cell in self.cells(row) {
                let span = self.span(cell);
                let (l, m) = self.measure(cell);
                if most.len() < column + span {
                    most.resize(column + span, 0.0);
                    least.resize(column + span, 0.0);
                    set.resize(column + span, None);
                }
                // A cell's own width counts (pixels, or of the table).
                let own = self.style(cell).and_then(|s| {
                    let edges = self.edges(s, width);
                    Self::border_width(s, &edges, s.boxes.width, width)
                });
                for k in column..column + span {
                    most[k] = most[k].max(m / span as f32);
                    least[k] = least[k].max(l / span as f32);
                    if let Some(own) = own
                        && span == 1
                    {
                        set[k] = Some(set[k].unwrap_or(0.0).max(own));
                        most[k] = most[k].max(own);
                    }
                }
                column += span;
            }
        }
        if most.is_empty() {
            return most;
        }
        let gaps = spacing * (most.len() + 1) as f32;
        let room = (width - gaps).max(0.0);
        let total: f32 = most.iter().sum();
        if total <= room {
            if fill {
                // What's left goes to columns without a set width first
                // (in proportion to what they need, or evenly).
                let free = room - total;
                let unset = set.iter().filter(|s| s.is_none()).count();
                let flexible: f32 = most.iter().zip(&set).filter(|(_, s)| s.is_none()).map(|(m, _)| *m).sum();
                if flexible > 0.0 {
                    return most.iter().zip(&set).map(|(m, s)| if s.is_none() { m + free * m / flexible } else { *m }).collect();
                }
                if unset > 0 {
                    return most.iter().zip(&set).map(|(m, s)| if s.is_none() { m + free / unset as f32 } else { *m }).collect();
                }
                if total > 0.0 {
                    return most.iter().map(|m| m * room / total).collect();
                }
            }
            return most;
        }
        // Shrink toward each column's least, in proportion.
        let floor: f32 = least.iter().sum();
        if floor >= room {
            return least.iter().map(|l| l * room / floor.max(1.0)).collect();
        }
        most.iter().zip(&least).map(|(m, l)| l + (m - l) * (room - floor) / (total - floor).max(1.0)).collect()
    }

    pub(super) fn table(&mut self, id: Id, style: &Style, x: f32, y: f32, width: f32) -> Flowed {
        let (rows, captions) = self.table_rows(id);
        let spacing = Self::spacing(style);
        let mut cursor = y;
        for caption in captions {
            let laid = self.block_box(caption, x, cursor, width, Given { bfc: true, ..Given::default() });
            cursor += laid.height;
        }
        let widths = self.column_widths(&rows, width, style.boxes.width != Length::Auto || true, style);
        let used: f32 = widths.iter().sum::<f32>() + spacing * (widths.len() + 1) as f32;
        let mut first_baseline = None;
        for row in rows {
            let cells = self.cells(row);
            let row_style = if row == id { None } else { self.style(row) };
            let sequence = self.next_sequence();
            let behind = self.page.decorations.len();
            let row_frame = if row != id { self.reserve_frame(row) } else { None };
            let height = self.row(&cells, x, cursor + spacing, &widths, spacing);
            if let Some(f) = row_frame {
                let frame = &mut self.page.frames[f];
                (frame.x, frame.y, frame.width, frame.height) = (x + spacing, cursor + spacing, used - 2.0 * spacing, height);
            }
            if first_baseline.is_none() {
                first_baseline = Some(cursor + spacing + height / 2.0);
            }
            if let Some(style) = row_style
                && let Some((color, alpha)) = style.boxes.fill
            {
                // The row's background, under its cells'.
                let group = if style.visible { self.group as u32 } else { super::HIDDEN };
                self.push_decoration(Decoration::Fill { x: (x + spacing).round() as i32, y: (cursor + spacing).round() as i32, width: (used - 2.0 * spacing).round() as i32, height: height.round() as i32, color, radius: 0, alpha }, group, sequence);
                let _ = behind;
            }
            cursor += height + spacing;
        }
        if !widths.is_empty() {
            cursor += spacing;
        }
        Flowed { height: cursor - y, first_baseline, last_baseline: first_baseline, ..Flowed::default() }
    }

    /// A table row's cells, side by side in the columns, all as tall as
    /// the tallest (what's in them in the middle, unless they say
    /// otherwise). Returns its height.
    pub(super) fn row(&mut self, cells: &[Id], x: f32, y: f32, widths: &[f32], spacing: f32) -> f32 {
        let mut left = x + spacing;
        let mut column = 0;
        let mut height = 0.0f32;
        let mut placed: Vec<(Id, Laid)> = Vec::new();
        // (Right to left, the columns start at the right: turned round
        // within the table.)
        let rtl = cells.first().and_then(|&c| self.style(c)).is_some_and(|s| s.rtl);
        let whole = widths.iter().sum::<f32>() + spacing * (widths.len() + 1) as f32;
        for &cell in cells {
            let span = self.span(cell).min(widths.len().saturating_sub(column)).max(1);
            let Some(w) = widths.get(column..column + span).map(|w| w.iter().sum::<f32>() + spacing * (span - 1) as f32) else { break };
            let at = if rtl { 2.0 * x + whole - left - w } else { left };
            let laid = self.block_box(cell, at, y, w, Given { width: Some(w), bfc: true, ..Given::default() });
            height = height.max(laid.height);
            placed.push((cell, laid));
            left += w + spacing;
            column += span;
        }
        for (cell, laid) in placed {
            let record = laid.record;
            // What's in it goes to the middle (or the bottom) of the row.
            let valign = self.style(cell).map(|s| s.boxes.valign);
            let attribute = if cell < self.parts { self.tree.attribute(cell, "valign").map(|v| v.to_ascii_lowercase()) } else { None };
            let free = height - laid.height;
            let dy = match (valign, attribute.as_deref()) {
                (_, Some("top")) | (Some(crate::css::VAlign::Top), _) => 0.0,
                (_, Some("bottom")) | (Some(crate::css::VAlign::Bottom), _) => free,
                (Some(crate::css::VAlign::Baseline), None) if false => 0.0,
                _ => free / 2.0,
            };
            if dy > 0.0 {
                self.shift(record.inside.0, record.inside.1, 0.0, dy);
            }
            self.stretch(&record, laid.height, height);
        }
        height
    }

    // How wide boxes need to be.

    /// The least and most width a box's margin box needs: its longest word
    /// (or widest picture), and everything on one line.
    pub(super) fn measure(&mut self, id: Id) -> (f32, f32) {
        if let Some(&known) = self.measured.get(&id) {
            return known;
        }
        if self.depth >= super::MAX_DEPTH {
            return (0.0, 0.0);
        }
        self.depth += 1;
        let result = self.measure_inner(id);
        self.depth -= 1;
        self.measured.insert(id, result);
        result
    }

    fn measure_inner(&mut self, id: Id) -> (f32, f32) {
        if self.gone(id) {
            return (0.0, 0.0);
        }
        if let Some(text) = self.text(id) {
            let Some(style) = self.parent(id).and_then(|p| self.style(p)) else { return (0.0, 0.0) };
            let spec = self.spec(style);
            let measure = |word: &str| {
                let width = self.measure.width(word, &spec);
                if style.letter_spacing != 0.0 { width + style.letter_spacing * word.chars().count() as f32 } else { width }
            };
            let space = self.measure.width(" ", &spec) + style.word_spacing + style.letter_spacing;
            if style.space.keeps_spaces() {
                let widest = text.split('\n').map(|line| if line.contains('\t') { measure(&line.replace('\t', "        ")) } else { measure(line) }).fold(0.0, f32::max);
                let least = if style.space.wraps() { text.split([' ', '\n']).map(measure).fold(0.0, f32::max) } else { widest };
                return (least, widest);
            }
            let words = text.split([' ', '\t', '\n', '\r', '\x0C']).filter(|w| !w.is_empty());
            let mut least = 0.0f32;
            let mut most = 0.0f32;
            let mut any = false;
            for word in words {
                any = true;
                let w = measure(word);
                let breaks = self.measure.breaks(word);
                let part = if breaks.is_empty() || !style.space.wraps() {
                    w
                } else {
                    let mut start = 0;
                    let mut widest = 0.0f32;
                    for &at in breaks.iter().chain(core::iter::once(&word.len())) {
                        widest = widest.max(measure(&word[start..at]));
                        start = at;
                    }
                    widest
                };
                least = least.max(part);
                most += w + space;
            }
            let most = (most - space).max(0.0);
            // A space before or after joins the words around it.
            let edges_space = if text.starts_with(|c: char| c.is_ascii_whitespace()) { space } else { 0.0 } + if text.ends_with(|c: char| c.is_ascii_whitespace()) && any { space } else { 0.0 };
            if !style.space.wraps() {
                return (most, most + edges_space);
            }
            return (least, most + edges_space);
        }
        let Some(style) = self.style(id) else { return (0.0, 0.0) };
        let edges = self.edges(style, 0.0);
        let outside = edges.horizontal() + edges.margins();
        if style.boxes.width.fixed()
            && let Some(w) = Self::border_width(style, &edges, style.boxes.width, 0.0)
        {
            let w = Self::clamp_width(style, &edges, w, 0.0);
            return (w + edges.margins(), w + edges.margins());
        }
        if self.replaced_block(id) {
            let marks = self.marks();
            let w = match self.images.get(&id) {
                Some(index) => {
                    let intrinsic = match (self.shown)(index) {
                        Shown::Loaded(w, h) => Some((w as f32, h as f32)),
                        _ => self.document.images[index].width.zip(self.document.images[index].height).map(|(w, h)| (w as f32, h as f32)),
                    };
                    let b = &style.boxes;
                    let css_h = match b.height {
                        Length::Px(h) => Some(h),
                        _ => None,
                    };
                    match (intrinsic, css_h) {
                        (Some((iw, ih)), Some(h)) if ih > 0.0 => h * iw / ih,
                        (Some((iw, _)), _) => iw,
                        _ => self.document.images[index].width.map_or(0.0, |w| w as f32),
                    }
                }
                None => match self.fields.get(&id) {
                    Some(index) => {
                        let field = &self.document.fields[index];
                        match field.control {
                            Control::Submit | Control::Button if layout::button_label(field).is_empty() => 0.0,
                            Control::Submit | Control::Button => Font::Bold.face().width(layout::button_label(field)) as f32 + 36.0 - edges.horizontal(),
                            Control::Text { .. } => 220.0 - edges.horizontal(),
                            _ => 0.0,
                        }
                    }
                    None => {
                        let attr = |key: &str| if id < self.parts { self.tree.attribute(id, key).and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok()) } else { None };
                        attr("width").unwrap_or(if self.name(id) == "svg" { 0.0 } else { 300.0 })
                    }
                },
            };
            let _ = marks;
            let mut w = w.max(0.0);
            if let Some(most) = style.boxes.max_width.of(0.0).filter(|_| style.boxes.max_width.fixed()) {
                w = w.min(most);
            }
            let w = w + outside;
            // (A picture with a percentage width shrinks to nothing.)
            let least = if matches!(style.boxes.max_width, Length::Percent(_)) || matches!(style.boxes.width, Length::Percent(_)) { 0.0 } else { w };
            return (least, w);
        }
        let kids: Vec<Id> = self.kids(id).to_vec();
        let (mut least, mut most) = (0.0f32, 0.0f32);
        match style.boxes.kind {
            Kind::Flex | Kind::InlineFlex if style.boxes.row => {
                let mut count = 0usize;
                for &child in &kids {
                    if self.out_of_flow(child) {
                        continue;
                    }
                    let (l, m) = self.measure(child);
                    if l > 0.0 || m > 0.0 {
                        count += 1;
                    }
                    least = if style.boxes.wrap { least.max(l) } else { least + l };
                    most += m;
                }
                most += style.boxes.gap.1 * count.saturating_sub(1) as f32;
            }
            Kind::Flex | Kind::InlineFlex => {
                for &child in &kids {
                    if self.out_of_flow(child) {
                        continue;
                    }
                    let (l, m) = self.measure(child);
                    least = least.max(l);
                    most = most.max(m);
                }
            }
            Kind::Grid | Kind::InlineGrid => {
                let tracks = match &style.boxes.columns {
                    Columns::Tracks(t) => t.clone(),
                    _ => vec![-1.0],
                };
                let columns = tracks.len().max(1);
                for &child in &kids {
                    if self.out_of_flow(child) {
                        continue;
                    }
                    let (l, m) = self.measure(child);
                    least = least.max(l);
                    most = most.max(m);
                }
                let fixed: f32 = tracks.iter().filter(|t| **t >= 0.0).sum();
                let flexible = tracks.iter().filter(|t| **t < 0.0).count();
                most = fixed + most * flexible as f32 + style.boxes.gap.1 * (columns - 1) as f32;
                least = least.min(most);
            }
            Kind::Table | Kind::InlineTable => {
                let (rows, _) = self.table_rows(id);
                let widths = self.column_widths(&rows, f32::MAX, false, style);
                let spacing = Self::spacing(style);
                most = widths.iter().sum::<f32>() + spacing * (widths.len() + 1) as f32;
                least = most.min(widths.iter().copied().fold(0.0, f32::max) * 2.0);
            }
            Kind::Row => {
                for &child in &kids {
                    let (l, m) = self.measure(child);
                    least += l;
                    most += m;
                }
            }
            _ => {
                // Lines of inline things side by side (floats beside them);
                // blocks one above another.
                let mut line = 0.0f32;
                let mut line_least = 0.0f32;
                for &child in &kids {
                    if self.gone(child) || self.out_of_flow(child) {
                        continue;
                    }
                    let (l, m) = self.measure(child);
                    let nowrap = !style.space.wraps();
                    if self.floated(child) {
                        line += m;
                        least = least.max(l);
                        continue;
                    }
                    if self.block_level(child) {
                        most = most.max(line).max(m);
                        least = least.max(line_least).max(l);
                        line = 0.0;
                        line_least = 0.0;
                    } else if self.name(child) == "br" {
                        most = most.max(line);
                        least = least.max(line_least);
                        line = 0.0;
                        line_least = 0.0;
                    } else {
                        line += m;
                        if nowrap {
                            line_least += m;
                        } else {
                            least = least.max(l);
                        }
                    }
                }
                most = most.max(line);
                least = least.max(line_least);
                let indent = style.indent.of(0.0).unwrap_or(0.0).max(0.0);
                most += indent;
            }
        }
        if style.boxes.max_width.fixed()
            && let Some(cap) = Self::border_width(style, &edges, style.boxes.max_width, 0.0)
        {
            most = most.min(cap - edges.horizontal());
            least = least.min(cap - edges.horizontal());
        }
        if style.boxes.min_width.fixed()
            && let Some(floor) = Self::border_width(style, &edges, style.boxes.min_width, 0.0)
        {
            most = most.max(floor - edges.horizontal());
            least = least.max(floor - edges.horizontal());
        }
        let _ = (Side::None, Strut::default());
        (least + outside, most + outside)
    }
}

use crate::layout::Shown;
