//! grid_reflow, with grid_reflow_move, _split and _join, as tmux 3.8a has them, and
//! grid_wrap_position and grid_unwrap_position for the cursor.

use alloc::{collections::VecDeque, vec::Vec};

use crate::row::Row;

/// A cell of a line being rewrapped, with its metadata and gc->data.width: a tab's
/// own width, 2 for a wide character, 0 for padding (grid_get_cell1), else 1.
struct Unit {
    cell: crate::Cell,
    meta: Option<crate::CellMetadata>,
    width: u16,
}

/// A line of the new grid, or one of the old taken apart.
struct Line {
    units: Vec<Unit>,
    wrapped: bool,
    flags: u8,
    time: u64,
    cellsize: u16,
}

impl Line {
    /// A row of a screen `sx` columns wide.
    fn new(row: &Row, sx: u16) -> Self {
        // a row that does not wrap has been trimmed; its line ends with the row
        let end = if row.wrapped() || row.has_tail() { row.used_len() } else { row.cols() };
        let mut units: Vec<Unit> = Vec::with_capacity(usize::from(end));
        let padding = |bg| {
            let mut cell = crate::Cell::new();
            cell.set_padding(bg);
            Unit { cell, meta: None, width: 0 }
        };
        let mut x = 0;
        while x < end {
            let Some(cell) = row.line_cell(x).cloned() else { break };
            let meta = row.cell_metadata(x).cloned();
            let tab = meta.as_ref().map_or(0, |m| m.tab_width);
            let covered = meta.as_ref().map_or(0, crate::CellMetadata::cells);
            let bg = cell.bgcolor();
            x += 1;
            if tab > 0 {
                units.push(Unit { cell, meta, width: tab });
                // the tab's own padding cells, unless they are on a later row
                let mut left = covered.saturating_sub(1);
                while x < end && left > 0 {
                    units.push(padding(bg));
                    x += 1;
                    left -= 1;
                }
            } else if cell.is_wide() {
                units.push(Unit { cell, meta, width: 2 });
                let next = row.line_cell(x);
                // padding right after it is its second half, joined back from the next row
                if next.is_some_and(|c| c.is_wide_continuation() || c.is_padding()) {
                    units.push(Unit { cell: next.unwrap().clone(), meta: row.cell_metadata(x).cloned(), width: 0 });
                    x += 1;
                } else if x == sx && !(row.wrapped() && x == 1) && units.iter().map(|u| usize::from(u.width)).sum::<usize>() > usize::from(sx) {
                    // a wide cell that does not fit its row has no second half (it was
                    // off the screen, screen_write_combine): it gets one here. One a
                    // rewrap put there fits, or has it on the next row
                    let mut half = crate::Cell::new();
                    half.set_wide_continuation(true);
                    units.push(Unit { cell: half, meta: None, width: 0 });
                }
            } else {
                let width = u16::from(!cell.is_wide_continuation() && !cell.is_padding());
                units.push(Unit { cell, meta, width });
            }
        }
        let flags = row.flags() | if row.extended() { crate::ROW_EXTENDED } else { 0 };
        Self { units, wrapped: row.wrapped(), flags, time: row.time(), cellsize: row.cellsize() }
    }

    /// The line's width and where it first passes `sx`, as grid_reflow finds them.
    fn measure(&self, sx: usize) -> (usize, usize) {
        // a line without GRID_LINE_EXTENDED counts its cells, padding included (the
        // row a split put the padding of a tab wider than the screen on)
        if self.flags & crate::ROW_EXTENDED == 0 {
            let n = self.units.len();
            return (n, n.min(sx));
        }
        // tmux looks on from a first cell wider than the row
        let (mut at, mut width) = (0, 0);
        for (i, u) in self.units.iter().enumerate() {
            if at == 0 && width + usize::from(u.width) > sx {
                at = i;
            }
            width += usize::from(u.width);
        }
        (width, at)
    }

    fn row(self, cols: u16) -> Row {
        let mut row = Row::new(cols);
        row.set_flags(self.flags);
        row.set_time(self.time);
        row.set_cellsize(self.cellsize);
        row.wrap(self.wrapped);
        let mut units = self.units.into_iter().peekable();
        // the next cell, and the tab cells still to come
        let (mut col, mut tab): (u16, Option<(u16, crate::Cell)>) = (0, None);
        let mut pads: VecDeque<Unit> = VecDeque::new();
        // whether the cell before is a wide character
        let mut wide = false;
        // the columns of a tab with no padding after it here
        let mut split = None;
        while let Some(Unit { mut cell, mut meta, .. }) = pads.pop_front().or_else(|| units.next()) {
            if wide && cell.is_padding() {
                cell.clear(*cell.attrs());
                cell.set_wide_continuation(true);
            }
            if let Some((left, own)) = &mut tab {
                cell = own.clone();
                *left -= 1;
                if *left == 0 { tab = None; }
            } else if (cell.is_wide_continuation() && !wide) || cell.is_padding() {
                cell.set_padding(cell.bgcolor());
            }
            wide = cell.is_wide();
            if let Some(m) = meta.as_mut().filter(|m| m.tab_width > 0) {
                // the tab has its cells again when all its padding follows it
                let n = usize::from(m.tab_width - 1);
                while pads.len() < n && units.peek().is_some_and(|u| u.cell.is_padding()) {
                    pads.extend(units.next());
                }
                m.split = pads.len() < n;
                if m.split {
                    split = Some((col, m.tab_width, cell.bgcolor()));
                } else if n > 0 {
                    let mut own = cell.clone();
                    own.set(' ', *cell.attrs());
                    tab = Some((m.tab_width - 1, own));
                }
            }
            row.put(col, cell);
            if let Some(m) = meta { row.set_metadata(col, m); }
            col = col.saturating_add(1);
        }
        // tty_draw_line draws a tab with its background as far as the row goes
        if let Some((at, width, bg)) = split {
            if bg != crate::Color::Default {
                let mut attrs = crate::attrs::Attrs::new();
                attrs.bgcolor = bg;
                for x in col..at.saturating_add(width).min(cols) {
                    if let Some(c) = row.get_mut_untracked(x) { c.clear(attrs); }
                }
            }
        }
        // grid_set_cell marks the line, which keeps the mark as cells move off it
        if row.extended() {
            row.set_flags(row.flags() | crate::ROW_EXTENDED);
        }
        row
    }
}

/// gl->cellsize once cells `from..to` are written to a line one at a time.
fn grown(cellsize: u16, from: usize, to: usize, sx: u16) -> u16 {
    let n = |v: usize| u16::try_from(v).unwrap_or(u16::MAX);
    crate::row::grown_cellsize(cellsize, n(from), n(to), sx)
}

/// The old rows: those a join looked at are taken apart.
struct Source<I> {
    /// The old width.
    sx: u16,
    ahead: VecDeque<Line>,
    rows: I,
}

impl<I: Iterator<Item = Row>> Source<I> {
    fn peek(&mut self, i: usize) -> Option<&mut Line> {
        while self.ahead.len() <= i {
            let mut row = self.rows.next()?;
            if !row.wrapped() { row.trim(); }
            self.ahead.push_back(Line::new(&row, self.sx));
        }
        self.ahead.get_mut(i)
    }
}

/// The new rows: the last is kept apart, for a join to add to.
struct Target<F> {
    last: Option<Line>,
    cols: u16,
    emit: F,
}

impl<F: FnMut(Row)> Target<F> {
    fn flush(&mut self) {
        if let Some(line) = self.last.take() {
            (self.emit)(line.row(self.cols));
        }
    }

    fn push(&mut self, line: Line) {
        self.flush();
        self.last = Some(line);
    }

    /// grid_reflow_join: the rows after the last one are added to it, from `width`
    /// columns, while they fit; a row taken only in part keeps the rest for later.
    fn join<I: Iterator<Item = Row>>(&mut self, source: &mut Source<I>, mut width: usize) {
        let sx = usize::from(self.cols);
        let Some(to) = self.last.as_mut() else { return };
        let at = to.units.len();
        let (mut lines, mut wrapped, mut from) = (0, true, None);
        loop {
            let Some(line) = source.peek(lines) else { break };
            if !line.wrapped {
                wrapped = false;
            }
            if line.units.is_empty() {
                if !wrapped {
                    break;
                }
                lines += 1;
                continue;
            }
            let mut want = 0;
            for u in &line.units {
                if width + usize::from(u.width) > sx {
                    break;
                }
                width += usize::from(u.width);
                want += 1;
            }
            if want == 0 {
                break;
            }
            let all = want == line.units.len();
            from = Some((lines, want));
            lines += 1;
            if !wrapped || !all || width == sx {
                break;
            }
        }
        let Some((last, want)) = from else { return };
        // take what was consumed, in order (the empty rows between give nothing)
        for i in 0..=last {
            let line = &mut source.ahead[i];
            let n = if i == last { want } else { line.units.len() };
            to.units.extend(line.units.drain(..n));
        }
        to.cellsize = grown(to.cellsize, at, to.units.len(), self.cols);
        let left = source.ahead[last].units.len();
        if left != 0 {
            source.ahead[last].cellsize = u16::try_from(left).unwrap_or(u16::MAX);
            lines -= 1;
        } else if !wrapped {
            to.wrapped = false;
        }
        source.ahead.drain(..lines);
    }
}

/// grid_reflow of `rows` from `old` to `cols` columns, giving `emit` the new rows in order. With
/// `fast`, whole lines that fit are moved without being taken apart.
pub(crate) fn rows(rows: impl Iterator<Item = Row>, old: u16, cols: u16, fast: bool, emit: impl FnMut(Row)) {
    let sx = usize::from(cols);
    let mut source = Source { sx: old, ahead: VecDeque::new(), rows };
    let mut target = Target { last: None, cols, emit };
    loop {
        let line = match source.ahead.pop_front() {
            Some(line) => line,
            None => {
                let Some(mut row) = source.rows.next() else { break };
                if !row.wrapped() {
                    row.trim();
                    // grid_reflow_move: a whole line that fits, with nothing that taking
                    // it apart would change (tabs, links, unpaired wide cells), is the
                    // row that would be built of it
                    if fast && row.cols() <= cols && !row.has_metadata() && !row.has_tail() && row.wide_pairs_ok() {
                        target.flush();
                        (target.emit)(row);
                        continue;
                    }
                }
                Line::new(&row, old)
            }
        };
        let (width, at) = line.measure(sx);
        if width > sx {
            // grid_reflow_split: a line without GRID_LINE_EXTENDED gets the rows its
            // cells would fill, and padding can leave some of them empty
            let counted = (line.flags & crate::ROW_EXTENDED == 0).then(|| 1 + (line.units.len() - 1) / sx);
            let Line { mut units, wrapped, flags, time, .. } = line;
            let rest = units.split_off(at);
            target.push(Line { units, wrapped: true, flags, time, cellsize: u16::try_from(at).unwrap_or(u16::MAX) });
            let new = || Line { units: Vec::new(), wrapped: false, flags: 0, time: 0, cellsize: 0 };
            let (mut part, mut width, mut parts) = (new(), 0, 2);
            for u in rest {
                if width + usize::from(u.width) > sx {
                    part.wrapped = true;
                    part.cellsize = grown(0, 0, part.units.len(), cols);
                    target.push(core::mem::replace(&mut part, new()));
                    width = 0;
                    parts += 1;
                }
                width += usize::from(u.width);
                part.units.push(u);
            }
            part.wrapped |= wrapped;
            part.cellsize = grown(0, 0, part.units.len(), cols);
            target.push(part);
            for _ in parts..counted.unwrap_or(0) {
                target.push(new());
            }
            if width < sx && wrapped {
                target.join(&mut source, width);
            }
        } else {
            let join = width < sx && line.wrapped;
            target.push(line);
            if join {
                target.join(&mut source, width);
            }
        }
    }
    target.flush();
}

/// A cursor position as an offset in its unwrapped line.
pub(crate) struct Position {
    /// The unwrapped line.
    line: usize,
    /// Cells into it, or past its end.
    offset: Option<usize>,
    /// The lines the new rows have ended, and where the position is among them.
    seen: usize,
    found: Option<(u16, usize)>,
}

impl Position {
    /// grid_wrap_position of cell `x` of row `y`. Past the used cells it is the end
    /// of the line when `end` (the cursor), else it keeps its distance (the saved
    /// cursor, which tmux leaves where it was).
    pub(crate) fn wrap<'a>(rows: impl Iterator<Item = &'a Row>, x: u16, y: usize, end: bool) -> Self {
        let (mut ax, mut line) = (0, 0);
        for (yy, row) in rows.enumerate() {
            if yy == y {
                let used = row.used_len();
                // after a wide cell without its second half, which the new row has, the
                // cursor keeps its offset, on that half (grid_unwrap_position)
                let hanging = x == used && x.checked_sub(1).and_then(|at| row.line_cell(at)).is_some_and(crate::Cell::is_wide);
                let offset = (!end || x < used || hanging).then(|| ax + usize::from(x));
                return Self { line, offset, seen: 0, found: None };
            }
            if row.wrapped() {
                ax += usize::from(row.used_len());
            } else {
                (ax, line) = (0, line + 1);
            }
        }
        Self { line, offset: None, seen: 0, found: None }
    }

    /// grid_unwrap_position, a new row at a time.
    pub(crate) fn row(&mut self, row: &Row, y: usize) {
        if self.found.is_none() && self.seen == self.line {
            let used = usize::from(row.used_len());
            match &mut self.offset {
                None if !row.wrapped() => self.found = Some((row.used_len(), y)),
                Some(x) if !row.wrapped() || *x < used => self.found = Some((u16::try_from(*x).unwrap_or(u16::MAX), y)),
                Some(x) => *x -= used,
                None => {}
            }
        }
        if !row.wrapped() {
            self.seen += 1;
        }
    }

    /// The cell and row, of `produced` new rows.
    pub(crate) fn found(&self, produced: usize) -> (u16, usize) {
        self.found.unwrap_or((0, produced.saturating_sub(1)))
    }
}
