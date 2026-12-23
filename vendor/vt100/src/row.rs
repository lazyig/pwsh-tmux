use crate::term::BufWrite as _;
use alloc::string::String;

#[derive(Clone, Debug)]
pub struct Row {
    cells: crate::row_cells::RowCells,
    wrapped: bool,
    /// When the row entered the history (seconds since the epoch), 0 if it
    /// has not or the time was not set (tmux's grid_line time).
    time: u64,
    /// ROW_* (tmux's GRID_LINE_* flags).
    flags: u8,
    /// Hyperlinks and tabs by column, only for rows that have any.
    metadata: Option<alloc::boxed::Box<alloc::collections::BTreeMap<u16, crate::CellMetadata>>>,
    /// The cells tmux would have allocated for the line (gl->cellsize): none until a
    /// cell is written, then a quarter, half or all of the width (grid_expand_line),
    /// never fewer until the whole line is cleared (`expand`, `clear`, `reset`).
    cellsize: u16,
    /// The cells past the screen's width: a rewrap leaves them behind the padding of
    /// a tab wider than the screen, where they are not drawn or captured until the
    /// line is rewrapped onto a wider row. Only a row as wide as the screen has any.
    tail: Option<alloc::boxed::Box<alloc::vec::Vec<crate::Cell>>>,
}

/// The line has the start of a shell prompt (OSC 133;A, N or P).
pub const ROW_START_PROMPT: u8 = 1;
/// The line has the start of command output (OSC 133;C).
pub const ROW_START_OUTPUT: u8 = 2;
/// The line has had a hyperlink cell (GRID_LINE_HYPERLINK, kept until the
/// line is cleared).
pub const ROW_HYPERLINK: u8 = 4;
/// The line has had a hyperlink or tab cell (part of GRID_LINE_EXTENDED).
pub const ROW_EXTENDED: u8 = 8;
/// OSC 133 B/I command start.
pub const ROW_START_COMMAND: u8 = 16;
/// OSC 133 D output end.
pub const ROW_END_OUTPUT: u8 = 32;
/// OSC 133 P;k=s continuation prompt.
pub const ROW_SECOND_PROMPT: u8 = 64;

/// grid_expand_line's size for a line of a `cols` wide grid that needs `sx` cells.
pub fn expanded_cellsize(sx: u16, cols: u16) -> u16 {
    if sx < cols / 4 {
        cols / 4
    } else if sx < cols / 2 {
        cols / 2
    } else {
        sx.max(cols)
    }
}

/// The size of a line of size `cellsize` once cells `from..to` are written one at a time
/// (grid_set_cell expands the line for each cell, so a line written up to a quarter or
/// half of the width stays there, where one grid_expand_line to it takes the next size).
pub fn grown_cellsize(mut cellsize: u16, from: u16, to: u16, cols: u16) -> u16 {
    while from < to && cellsize < to {
        cellsize = expanded_cellsize((cellsize + 1).max(from + 1), cols);
    }
    cellsize
}

impl Row {
    pub fn new(cols: u16) -> Self {
        Self {
            cells: crate::row_cells::RowCells::new(cols),
            wrapped: false,
            time: 0,
            flags: 0,
            metadata: None,
            cellsize: 0,
            tail: None,
        }
    }

    /// Cell `col` of the line, past the screen's width too.
    pub(crate) fn line_cell(&self, col: u16) -> Option<&crate::Cell> {
        let col = usize::from(col);
        self.cells.get(col).or_else(|| self.tail.as_ref()?.get(col.checked_sub(self.cells.len())?))
    }

    /// Writes cell `col` of a row being built, whose cells are written in order.
    pub(crate) fn put(&mut self, col: u16, cell: crate::Cell) {
        match self.cells.get_mut(usize::from(col)) {
            Some(c) => *c = cell,
            None => self.tail.get_or_insert_with(Default::default).push(cell),
        }
    }

    pub(crate) fn has_tail(&self) -> bool {
        self.tail.is_some()
    }

    /// screen_write_overwrite and screen_write_collect_end, for padding left without
    /// its character: writing over it clears the padding before and the cell it
    /// followed, and the padding after what is written (`width` cells from `col`)
    /// goes too, each keeping its background.
    pub(crate) fn overwrite_padding(&mut self, col: u16, width: u16) {
        let padding = |row: &Self, x: u16| row.get(x).is_some_and(crate::Cell::is_padding);
        let clear = |row: &mut Self, x: u16| {
            if let Some(c) = row.get_mut(x) {
                let mut attrs = crate::attrs::Attrs::new();
                attrs.bgcolor = c.bgcolor();
                c.clear(attrs);
            }
        };
        if padding(self, col) {
            let mut x = col;
            while x > 0 && padding(self, x) {
                clear(self, x);
                x -= 1;
            }
            // the cell before goes if it is what the padding belonged to
            if padding(self, x) || self.get(x).is_some_and(crate::Cell::is_wide) || self.cell_metadata(x).is_some_and(|m| m.tab_width > 1) {
                clear(self, x);
            }
        }
        let mut x = col.saturating_add(width);
        while padding(self, x) {
            clear(self, x);
            x += 1;
        }
    }

    /// tmux's gl->cellsize (see the field).
    pub fn cellsize(&self) -> u16 {
        self.cellsize
    }

    pub(crate) fn set_cellsize(&mut self, cellsize: u16) {
        self.cellsize = cellsize;
    }

    /// grid_expand_line: the line has room for at least `sx` cells, rounded up to a
    /// quarter, half or all of the row's width.
    pub fn expand(&mut self, sx: u16) {
        if sx > self.cellsize {
            self.cellsize = expanded_cellsize(sx, self.cols());
        }
    }

    /// grid_set_cell for each of cells `from..to` in turn (see `grown_cellsize`).
    pub fn expand_cells(&mut self, from: u16, to: u16) {
        self.cellsize = grown_cellsize(self.cellsize, from, to, self.cols());
    }

    pub fn flags(&self) -> u8 {
        self.flags
    }

    pub fn set_flags(&mut self, flags: u8) {
        self.flags = flags;
    }

    /// Whether a cell needs more than tmux's compact cell entry (multi-byte or
    /// wide characters, RGB colours, hyperlinks and tabs: GRID_LINE_EXTENDED).
    pub fn extended(&self) -> bool {
        self.flags & ROW_EXTENDED != 0 || self.cells().chain(self.tail.iter().flat_map(|t| t.iter())).any(|c| {
            c.contents().len() > 1
                || c.is_wide()
                || matches!(c.fgcolor(), crate::Color::Rgb(..))
                || matches!(c.bgcolor(), crate::Color::Rgb(..))
        })
    }

    pub fn time(&self) -> u64 {
        self.time
    }

    pub fn set_time(&mut self, time: u64) {
        self.time = time;
    }

    pub(crate) fn cols(&self) -> u16 {
        self.cells
            .len()
            .try_into()
            // we limit the number of cols to a u16 (see Size)
            .unwrap()
    }

    pub fn clear(&mut self, attrs: crate::attrs::Attrs) {
        if attrs == crate::attrs::Attrs::new() {
            self.cells.clear_default();
        } else {
            for cell in self.cells.dense_mut() {
                cell.clear(attrs);
            }
        }
        self.wrapped = false;
        self.flags = 0;
        self.metadata = None;
        self.tail = None;
        // grid_empty_line: a line cleared with a background colour has all its cells
        self.cellsize = if attrs.bgcolor == crate::Color::Default { 0 } else { self.cols() };
    }

    pub fn reset(&mut self) {
        self.cells.clear_default();
        self.wrapped = false;
        self.time = 0;
        self.flags = 0;
        self.metadata = None;
        self.cellsize = 0;
        self.tail = None;
    }

    fn cells(&self) -> impl Iterator<Item = &crate::Cell> {
        self.cells.iter()
    }

    pub fn get(&self, col: u16) -> Option<&crate::Cell> {
        self.cells.get(usize::from(col))
    }

    pub fn metadata(&self) -> impl Iterator<Item = (u16, &crate::CellMetadata)> {
        self.metadata.iter().flat_map(|m| m.iter().map(|(&x, m)| (x, m)))
    }

    pub fn set_metadata(&mut self, col: u16, value: crate::CellMetadata) {
        if value != crate::CellMetadata::default() {
            self.flags |= ROW_EXTENDED;
            if value.hyperlink.is_some() { self.flags |= ROW_HYPERLINK; }
            self.metadata.get_or_insert_with(Default::default).insert(col, value);
        }
    }

    /// The metadata of the cell at `col`.
    pub fn cell_metadata(&self, col: u16) -> Option<&crate::CellMetadata> {
        self.metadata.as_ref()?.get(&col)
    }

    /// The link of the cell at `col` or of the tab covering it.
    pub fn hyperlink_at(&self, col: u16) -> Option<alloc::sync::Arc<crate::Hyperlink>> {
        let (&x, m) = self.metadata.as_ref()?.range(..=col).next_back()?;
        (x == col || col < x.saturating_add(m.cells())).then(|| m.link()).flatten()
    }

    /// Drops the hyperlinks of every cell (screen_reset_hyperlinks leaves the
    /// cells' links unresolvable); tabs and the line's flags stay.
    pub fn clear_hyperlinks(&mut self) {
        if let Some(m) = &mut self.metadata {
            m.retain(|_, v| { v.hyperlink = None; v.tab_width != 0 });
            if m.is_empty() { self.metadata = None; }
        }
    }

    /// Cell `col` is rewritten: its own metadata goes and a tab covering it
    /// becomes plain spaces.
    fn invalidate(&mut self, col: u16) {
        let Some(m) = &mut self.metadata else { return };
        m.remove(&col);
        if let Some((&x, v)) = m.range_mut(..col).next_back() {
            if col < x.saturating_add(v.cells()) {
                v.tab_width = 0;
                if v.hyperlink.is_none() { m.remove(&x); }
            }
        }
        if m.is_empty() { self.metadata = None; }
    }

    pub fn get_mut_untracked(&mut self, col: u16) -> Option<&mut crate::Cell> { self.cells.get_mut(usize::from(col)) }

    pub fn get_mut(&mut self, col: u16) -> Option<&mut crate::Cell> {
        self.invalidate(col);
        self.cells.get_mut(usize::from(col))
    }

    /// Inserts empty cells without changing the size of the row.
    ///
    /// Cells at the end are dropped.
    pub fn insert(&mut self, i: u16, count: u16) {
        let count = usize::from(count).min(self.cells.len() - usize::from(i));
        // grid_view_insert_cells moves the cells after the inserted ones up to the end
        // of the row (grid_move_cells expands the line to all of it)
        if usize::from(i) + count < self.cells.len() {
            self.expand(self.cols());
        }
        if count == 0 {
            // Always "truncate", even when `count` is 0. However, because we
            // didn't actually insert any cells, we don't need to follow the
            // whole truncation procedure in `Self::set_truncated`; we can just
            // clear the `wrapped` flag.
            self.wrapped = false;
            return;
        }

        let is_wide_continuation = self.get(i).is_some_and(crate::Cell::is_wide_continuation);
        if is_wide_continuation {
            self.get_mut(i).unwrap().set_wide_continuation(false);
        }

        if let Some(m) = self.metadata.take() {
            for (x, mut v) in *m {
                if x >= self.cols() {
                    self.set_metadata(x, v);
                    continue;
                }
                // a tab cut by the insert keeps the cells before it (the rest of its
                // padding moves on as blanks, as tmux's moved padding cells print nothing)
                if x < i && x.saturating_add(v.cells()) > i { v.tab_width = i - x; }
                let x = if x >= i { x.saturating_add(count as u16) } else { x };
                if x < self.cols() { self.set_metadata(x, v); }
            }
        }
        // only the stored cells (and the empty ones they move over) shift
        let stored = self.cells.stored_len();
        if usize::from(i) < stored {
            let n = (stored + count).min(self.cells.len());
            let slice = &mut self.cells.stored_mut(n)[usize::from(i)..n];
            slice.rotate_right(count);
            slice[..count].fill(crate::Cell::new());
        }
        if is_wide_continuation {
            self.get_mut(i).unwrap().set_wide_continuation(true);
        }
        self.set_truncated();
    }

    /// Removes cells without changing the size of the row.
    ///
    /// Empty cells are added to the end.
    pub fn remove(&mut self, range: core::ops::Range<u16>) {
        self.wrapped = false;
        if range.start >= range.end {
            return;
        }
        // grid_view_delete_cells moves the cells after the deleted ones (grid_move_cells
        // expands the line to the end of the row)
        if range.end < self.cols() {
            self.expand(self.cols());
        }

        self.clear_wide(range.start);
        let last = range.end - 1;
        if last != range.start {
            self.clear_wide(last);
        }

        if let Some(m) = self.metadata.take() {
            for (x, mut v) in *m {
                if x >= self.cols() {
                    self.set_metadata(x, v);
                    continue;
                }
                if x < range.start && x.saturating_add(v.cells()) > range.start { v.tab_width = range.start - x; }
                if range.contains(&x) { continue; }
                let x = if x >= range.end { x - (range.end - range.start) } else { x };
                self.set_metadata(x, v);
            }
        }
        let count = usize::from(range.end - range.start);
        let stored = self.cells.stored_len();
        if usize::from(range.start) < stored {
            let n = stored.max(usize::from(range.end));
            let slice = &mut self.cells.stored_mut(n)[usize::from(range.start)..n];
            slice[..count].fill(crate::Cell::new());
            slice.rotate_left(count);
        }
    }

    /// grid_clear of cells `range`: with the default background only the cells the
    /// line has are cleared, with another the line grows to the cells cleared, in one
    /// grid_expand_line.
    pub fn erase_range(&mut self, range: core::ops::Range<u16>, attrs: crate::attrs::Attrs) {
        if attrs.bgcolor != crate::Color::Default && !range.is_empty() {
            self.expand(range.end);
        }
        for i in range {
            self.erase(i, attrs);
        }
    }

    /// Clears cell `i` (the line's size is `erase_range`'s).
    pub fn erase(&mut self, i: u16, attrs: crate::attrs::Attrs) {
        self.invalidate(i);
        let wide = self.cells[usize::from(i)].is_wide();
        self.clear_wide(i);
        self.cells[usize::from(i)].clear(attrs);
        // `wide` is captured pre-erase on purpose: a 2-wide char occupies the
        // logical last column at cols() - 2. saturating_sub guards the
        // degenerate case of an orphaned wide cell in a one-column row, where
        // cols() - 2 would underflow.
        if i == self.cols().saturating_sub(if wide { 2 } else { 1 }) {
            self.wrapped = false;
        }
    }

    pub fn truncate(&mut self, len: u16) {
        if let Some(m) = &mut self.metadata { m.retain(|&x, v| { if x.saturating_add(v.cells()) > len { v.tab_width = 0; } x < len }); }
        self.tail = None;
        self.cells.truncate(usize::from(len));
        self.set_truncated();
    }

    fn set_truncated(&mut self) {
        self.wrapped = false;
        let Some(last) = self.cells.len().checked_sub(1) else { return };
        if self.cells[last].is_wide() {
            let attrs = *self.cells[last].attrs();
            self.cells[last].clear(attrs);
        }
    }

    fn grow_unchecked(&mut self, len: u16, cell: crate::Cell) {
        debug_assert!(self.cells.len() < usize::from(len));
        // a wide cell in the last column had its second half off the screen; a wider row
        // shows it (tmux keeps that padding cell in the line)
        let old = self.cells.len();
        let hanging = old.checked_sub(1).and_then(|last| self.cells.get(last)).is_some_and(crate::Cell::is_wide);
        self.cells.resize(len.into(), cell);
        if hanging {
            if let Some(next) = self.cells.get_mut(old) {
                next.clear(crate::attrs::Attrs::default());
                next.set_wide_continuation(true);
            }
        }
        self.wrapped = false;
    }

    /// Like [`Self::resize`], but never decreases the size of the row.
    pub fn grow(&mut self, len: u16, cell: crate::Cell) {
        if self.cells.len() < usize::from(len) {
            self.grow_unchecked(len, cell);
        }
    }

    pub fn resize(&mut self, len: u16, cell: crate::Cell) {
        match usize::from(len).cmp(&self.cells.len()) {
            core::cmp::Ordering::Equal => {}
            core::cmp::Ordering::Less => {
                self.truncate(len);
            }
            core::cmp::Ordering::Greater => {
                self.grow_unchecked(len, cell);
            }
        }
    }

    /// Cells up to the last written one or the end of the last tab (tmux's cellused:
    /// a row wrapped early, before a wide character or tab that did not fit, ends there).
    /// Blanks a clear or a scroll left, with a background colour or not, are not used.
    pub fn used_len(&self) -> u16 {
        if let Some(tail) = &self.tail {
            return self.cols().saturating_add(tail.len() as u16);
        }
        let cells = self.cells.iter().rposition(|c| !c.is_blank()).map_or(0, |i| i + 1);
        let tabs = self.metadata().map(|(x, m)| x.saturating_add(m.cells())).max().unwrap_or(0);
        (cells as u16).max(tabs.min(self.cols()))
    }

    /// Trims trailing blank cells from the row.
    pub fn trim(&mut self) {
        self.trim_cells();
        self.cells.shrink_to_fit();
    }

    fn trim_cells(&mut self) {
        // the cells past the width follow these
        if self.tail.is_some() {
            return;
        }
        let excess = self.cells.trailing_default();
        if excess > 0 {
            let len = self.cells.len() - excess;
            self.cells.truncate(len);
        }
    }

    pub(crate) fn compact(&mut self) {
        self.cells.compact();
    }

    /// `trim` then `compact`, with the same row; a row that becomes compact hands back
    /// the storage its cells were in.
    pub(crate) fn trim_compact_take(&mut self) -> Option<alloc::vec::Vec<crate::Cell>> {
        self.trim_cells();
        let storage = self.cells.compact_take();
        if storage.is_none() {
            self.cells.shrink_to_fit();
        }
        storage
    }

    /// Lets a new row write its cells into `storage` (see `RowCells::give_storage`).
    pub(crate) fn give_storage(&mut self, storage: alloc::vec::Vec<crate::Cell>) {
        self.cells.give_storage(storage);
    }

    pub(crate) fn has_metadata(&self) -> bool {
        self.metadata.is_some()
    }

    pub(crate) fn wide_pairs_ok(&self) -> bool {
        self.cells.wide_pairs_ok()
    }

    /// Widens a row no wider than `cols` whose last cell is not wide to `cols` with
    /// default cells, stored as a new row the same cells were written into.
    pub(crate) fn widen_sparse(&mut self, cols: u16) {
        self.cells.widen_sparse(usize::from(cols));
    }

    pub fn wrap(&mut self, wrap: bool) {
        self.wrapped = wrap;
    }

    pub fn wrapped(&self) -> bool {
        self.wrapped
    }

    pub fn clear_wide(&mut self, col: u16) {
        let col_idx = usize::from(col);
        let cell = &self.cells[col_idx];
        let other_col = if cell.is_wide() { col.saturating_add(1) } else if cell.is_wide_continuation() { col.saturating_sub(1) } else { return };
        self.invalidate(other_col);
        let cell = &self.cells[col_idx];
        let other = if cell.is_wide() {
            let next = col_idx + 1;
            if next >= self.cells.len() {
                // Wide char at the last column with no continuation
                // (e.g. a shrinking resize that split the pair).
                // Clear the cell in place instead of indexing past
                // the end.
                let attrs = *self.cells[col_idx].attrs();
                self.cells[col_idx].clear(attrs);
                return;
            }
            &mut self.cells[next]
        } else if cell.is_wide_continuation() {
            &mut self.cells[usize::from(col - 1)]
        } else {
            return;
        };
        other.clear(*other.attrs());
    }

    pub fn write_contents(
        &self,
        contents: &mut String,
        start: u16,
        width: u16,
        wrapping: bool,
    ) {
        let mut prev_was_wide = false;

        let mut prev_col = start;
        for (col, cell) in self
            .cells()
            .enumerate()
            .skip(usize::from(start))
            .take(usize::from(width))
        {
            if prev_was_wide {
                prev_was_wide = false;
                continue;
            }
            prev_was_wide = cell.is_wide();

            // we limit the number of cols to a u16 (see Size)
            let col: u16 = col.try_into().unwrap();
            // padding gives nothing, not even a blank (grid_string_cells)
            if cell.has_contents() || cell.is_padding() {
                for _ in 0..(col - prev_col) {
                    contents.push(' ');
                }
                prev_col += col - prev_col;

                contents.push_str(cell.contents());
                prev_col += if cell.is_wide() { 2 } else { 1 };
            }
        }
        if prev_col == start && wrapping {
            contents.push('\n');
        }
    }

    pub fn write_contents_formatted(
        &self,
        contents: &mut String,
        start: u16,
        width: u16,
        row: u16,
        wrapping: bool,
        prev_pos: Option<crate::grid::Pos>,
        prev_attrs: Option<crate::attrs::Attrs>,
    ) -> (crate::grid::Pos, crate::attrs::Attrs) {
        let mut prev_was_wide = false;

        let mut prev_pos = prev_pos.unwrap_or_else(|| {
            if wrapping {
                crate::grid::Pos {
                    row: row - 1,
                    col: self.cols(),
                }
            } else {
                crate::grid::Pos { row, col: start }
            }
        });
        let mut prev_attrs = prev_attrs.unwrap_or_default();

        let first_cell = &self.cells[usize::from(start)];
        if wrapping && first_cell == &crate::cell::Cell::DEFAULT {
            let default_attrs = crate::cell::Cell::DEFAULT.attrs();
            if prev_attrs != *default_attrs {
                default_attrs.write_escape_code_diff(contents, &prev_attrs);
                prev_attrs = *default_attrs;
            }
            contents.push(' ');
            crate::term::Backspace.write_buf(contents);
            crate::term::EraseChar::new(1).write_buf(contents);
            prev_pos = crate::grid::Pos { row, col: 0 };
        }

        let mut erase: Option<(u16, &crate::attrs::Attrs)> = None;
        for (col, cell) in self
            .cells()
            .enumerate()
            .skip(usize::from(start))
            .take(usize::from(width))
        {
            if prev_was_wide {
                prev_was_wide = false;
                continue;
            }
            prev_was_wide = cell.is_wide();

            // we limit the number of cols to a u16 (see Size)
            let col: u16 = col.try_into().unwrap();
            let pos = crate::grid::Pos { row, col };

            if let Some((prev_col, attrs)) = erase {
                if cell.has_contents() || cell.attrs() != attrs {
                    let new_pos = crate::grid::Pos { row, col: prev_col };
                    if wrapping
                        && prev_pos.row + 1 == new_pos.row
                        && prev_pos.col >= self.cols()
                    {
                        if new_pos.col > 0 {
                            contents.push_str(
                                &" ".repeat(usize::from(new_pos.col)),
                            );
                        } else {
                            contents.push(' ');
                            crate::term::Backspace.write_buf(contents);
                        }
                    } else {
                        crate::term::MoveFromTo::new(prev_pos, new_pos)
                            .write_buf(contents);
                    }
                    prev_pos = new_pos;
                    if &prev_attrs != attrs {
                        attrs.write_escape_code_diff(contents, &prev_attrs);
                        prev_attrs = *attrs;
                    }
                    crate::term::EraseChar::new(pos.col - prev_col)
                        .write_buf(contents);
                    erase = None;
                }
            }

            if *cell != crate::cell::Cell::DEFAULT {
                let attrs = cell.attrs();
                if cell.has_contents() {
                    if pos != prev_pos {
                        if !wrapping
                            || prev_pos.row + 1 != pos.row
                            || prev_pos.col
                                < self.cols() - u16::from(cell.is_wide())
                            || pos.col != 0
                        {
                            crate::term::MoveFromTo::new(prev_pos, pos)
                                .write_buf(contents);
                        }
                        prev_pos = pos;
                    }

                    if &prev_attrs != attrs {
                        attrs.write_escape_code_diff(contents, &prev_attrs);
                        prev_attrs = *attrs;
                    }

                    prev_pos.col += if cell.is_wide() { 2 } else { 1 };
                    let cell_contents = cell.contents();
                    contents.push_str(cell_contents);
                } else if erase.is_none() {
                    erase = Some((pos.col, attrs));
                }
            }
        }
        if let Some((prev_col, attrs)) = erase {
            let new_pos = crate::grid::Pos { row, col: prev_col };
            if wrapping
                && prev_pos.row + 1 == new_pos.row
                && prev_pos.col >= self.cols()
            {
                if new_pos.col > 0 {
                    contents.push_str(&" ".repeat(usize::from(new_pos.col)));
                } else {
                    contents.push(' ');
                    crate::term::Backspace.write_buf(contents);
                }
            } else {
                crate::term::MoveFromTo::new(prev_pos, new_pos)
                    .write_buf(contents);
            }
            prev_pos = new_pos;
            if &prev_attrs != attrs {
                attrs.write_escape_code_diff(contents, &prev_attrs);
                prev_attrs = *attrs;
            }
            crate::term::ClearRowForward.write_buf(contents);
        }

        (prev_pos, prev_attrs)
    }

    pub fn write_contents_formatted_basic(
        &self,
        writer: &mut impl alloc::fmt::Write,
        current_attrs: &mut crate::attrs::Attrs,
    ) -> alloc::fmt::Result {
        let mut prev_was_wide = false;
        let mut num_empty = 0;

        for cell in self.cells() {
            if core::mem::take(&mut prev_was_wide) {
                continue;
            }
            prev_was_wide = cell.is_wide();

            if *cell == crate::cell::Cell::DEFAULT {
                num_empty += 1;
                continue;
            }

            for _ in 0..core::mem::take(&mut num_empty) {
                writer.write_char(' ')?;
            }

            let new_attrs = *cell.attrs();
            new_attrs.write_escape_code_diff_fmt(writer, current_attrs)?;
            *current_attrs = new_attrs;
            if cell.has_contents() {
                writer.write_str(cell.contents())?;
            } else {
                writer.write_char(' ')?;
            }
        }
        Ok(())
    }

    // while it's true that most of the logic in this is identical to
    // write_contents_formatted, i can't figure out how to break out the
    // common parts without making things noticeably slower.
    pub fn write_contents_diff(
        &self,
        contents: &mut String,
        prev: &Self,
        start: u16,
        width: u16,
        row: u16,
        wrapping: bool,
        prev_wrapping: bool,
        mut prev_pos: crate::grid::Pos,
        mut prev_attrs: crate::attrs::Attrs,
    ) -> (crate::grid::Pos, crate::attrs::Attrs) {
        let mut prev_was_wide = false;

        let first_cell = &self.cells[usize::from(start)];
        let prev_first_cell = &prev.cells[usize::from(start)];
        if wrapping
            && !prev_wrapping
            && first_cell == prev_first_cell
            && prev_pos.row + 1 == row
            && prev_pos.col
                >= self.cols() - u16::from(prev_first_cell.is_wide())
        {
            let first_cell_attrs = first_cell.attrs();
            if &prev_attrs != first_cell_attrs {
                first_cell_attrs
                    .write_escape_code_diff(contents, &prev_attrs);
                prev_attrs = *first_cell_attrs;
            }
            let mut cell_contents = prev_first_cell.contents();
            let need_erase = if cell_contents.is_empty() {
                cell_contents = " ";
                true
            } else {
                false
            };
            contents.push_str(cell_contents);
            crate::term::Backspace.write_buf(contents);
            if prev_first_cell.is_wide() {
                crate::term::Backspace.write_buf(contents);
            }
            if need_erase {
                crate::term::EraseChar::new(1).write_buf(contents);
            }
            prev_pos = crate::grid::Pos { row, col: 0 };
        }

        let mut erase: Option<(u16, &crate::attrs::Attrs)> = None;
        for (col, (cell, prev_cell)) in self
            .cells()
            .zip(prev.cells())
            .enumerate()
            .skip(usize::from(start))
            .take(usize::from(width))
        {
            if prev_was_wide {
                prev_was_wide = false;
                continue;
            }
            prev_was_wide = cell.is_wide();

            // we limit the number of cols to a u16 (see Size)
            let col: u16 = col.try_into().unwrap();
            let pos = crate::grid::Pos { row, col };

            if let Some((prev_col, attrs)) = erase {
                if cell.has_contents() || cell.attrs() != attrs {
                    let new_pos = crate::grid::Pos { row, col: prev_col };
                    if wrapping
                        && prev_pos.row + 1 == new_pos.row
                        && prev_pos.col >= self.cols()
                    {
                        if new_pos.col > 0 {
                            contents.push_str(
                                &" ".repeat(usize::from(new_pos.col)),
                            );
                        } else {
                            contents.push(' ');
                            crate::term::Backspace.write_buf(contents);
                        }
                    } else {
                        crate::term::MoveFromTo::new(prev_pos, new_pos)
                            .write_buf(contents);
                    }
                    prev_pos = new_pos;
                    if &prev_attrs != attrs {
                        attrs.write_escape_code_diff(contents, &prev_attrs);
                        prev_attrs = *attrs;
                    }
                    crate::term::EraseChar::new(pos.col - prev_col)
                        .write_buf(contents);
                    erase = None;
                }
            }

            if cell != prev_cell {
                let attrs = cell.attrs();
                if cell.has_contents() {
                    if pos != prev_pos {
                        if !wrapping
                            || prev_pos.row + 1 != pos.row
                            || prev_pos.col
                                < self.cols() - u16::from(cell.is_wide())
                            || pos.col != 0
                        {
                            crate::term::MoveFromTo::new(prev_pos, pos)
                                .write_buf(contents);
                        }
                        prev_pos = pos;
                    }

                    if &prev_attrs != attrs {
                        attrs.write_escape_code_diff(contents, &prev_attrs);
                        prev_attrs = *attrs;
                    }

                    prev_pos.col += if cell.is_wide() { 2 } else { 1 };
                    contents.push_str(cell.contents());
                } else if erase.is_none() {
                    erase = Some((pos.col, attrs));
                }
            }
        }
        if let Some((prev_col, attrs)) = erase {
            let new_pos = crate::grid::Pos { row, col: prev_col };
            if wrapping
                && prev_pos.row + 1 == new_pos.row
                && prev_pos.col >= self.cols()
            {
                if new_pos.col > 0 {
                    contents.push_str(&" ".repeat(usize::from(new_pos.col)));
                } else {
                    contents.push(' ');
                    crate::term::Backspace.write_buf(contents);
                }
            } else {
                crate::term::MoveFromTo::new(prev_pos, new_pos)
                    .write_buf(contents);
            }
            prev_pos = new_pos;
            if &prev_attrs != attrs {
                attrs.write_escape_code_diff(contents, &prev_attrs);
                prev_attrs = *attrs;
            }
            crate::term::ClearRowForward.write_buf(contents);
        }

        // if this row is going from wrapped to not wrapped, we need to erase
        // and redraw the last character to break wrapping. if this row is
        // wrapped, we need to redraw the last character without erasing it to
        // position the cursor after the end of the line correctly so that
        // drawing the next line can just start writing and be wrapped.
        if (!self.wrapped && prev.wrapped) || (!prev.wrapped && self.wrapped)
        {
            let end_pos = if self.cells[usize::from(self.cols() - 1)]
                .is_wide_continuation()
            {
                crate::grid::Pos {
                    row,
                    col: self.cols() - 2,
                }
            } else {
                crate::grid::Pos {
                    row,
                    col: self.cols() - 1,
                }
            };
            crate::term::MoveFromTo::new(prev_pos, end_pos)
                .write_buf(contents);
            prev_pos = end_pos;
            if !self.wrapped {
                crate::term::EraseChar::new(1).write_buf(contents);
            }
            let end_cell = &self.cells[usize::from(end_pos.col)];
            if end_cell.has_contents() {
                let attrs = end_cell.attrs();
                if &prev_attrs != attrs {
                    attrs.write_escape_code_diff(contents, &prev_attrs);
                    prev_attrs = *attrs;
                }
                contents.push_str(end_cell.contents());
                prev_pos.col += if end_cell.is_wide() { 2 } else { 1 };
            }
        }

        (prev_pos, prev_attrs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // An orphaned wide cell (wide flag set, no continuation) in a
    // one-column row must not make Row::erase underflow when it derives the
    // logical last column as cols() - 2. Covers the Copilot review note on
    // the clear_wide OOB fix: clear_wide itself was hardened, but its caller
    // erase computed cols() - 2 == 1 - 2 from the captured `wide` value.
    #[test]
    fn erase_wide_cell_in_one_column_row_does_not_underflow() {
        let attrs = crate::attrs::Attrs::default();
        let mut row = Row::new(1);
        // A 2-wide char in the only column: a wide cell with no room for a
        // continuation cell.
        row.get_mut(0).unwrap().set('中', attrs);
        assert!(row.get(0).unwrap().is_wide());

        row.erase(0, attrs);

        let cell = row.get(0).unwrap();
        assert!(!cell.is_wide(), "erased cell must no longer be wide");
        assert!(!cell.has_contents(), "erased cell must be empty");
    }
}
