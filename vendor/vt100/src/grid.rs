use crate::term::BufWrite as _;
use alloc::{string::String, vec::Vec};

#[derive(Clone, Debug)]
pub struct Grid {
    size: Size,
    pos: Pos,
    saved_pos: Pos,
    rows: Vec<crate::row::Row>,
    scroll_top: u16,
    scroll_bottom: u16,
    origin_mode: bool,
    saved_origin_mode: bool,
    scrollback: Option<ScrollbackState>,
    /// Rows added to history, rows dropped from it, and clears/rewraps.
    history_counters: (u64, u64, u64),
    /// Logical lines (a row that is not wrapped ends one) that have left the top of
    /// the history: dropped at its limit, cleared, or scrolled off with no history.
    /// The first history row belongs to line number `lines_dropped`; numbers stay the
    /// same when the lines are rewrapped.
    lines_dropped: u64,
    /// The current time (seconds since the epoch, 0 = unknown) given to rows as
    /// they enter the history.
    now: u64,
    /// Region scrolls in a scroll region at least half the screen high: what tmux
    /// redraws instead of drawing when the terminal cannot scroll the area itself
    /// (tty_redraw_region with tty_large_region). Line feeds, RI, SU and SD
    /// (`.0`) can use margins; IL and DL (`.1`) need the full width.
    large_scrolls: (u32, u32),
}

#[derive(Clone, Debug)]
struct ScrollbackState {
    rows: alloc::collections::VecDeque<crate::row::Row>,
    capacity: usize,
    offset: usize,
    /// The number of rows of scrollback there *would* be if the scrollback
    /// capacity were unlimited.
    unbounded_len: usize,
}

#[derive(Clone, Copy, Debug)]
pub enum Scrollback {
    Disabled,
    Enabled { capacity: usize },
}

impl Grid {
    pub fn new(size: Size, scrollback: Scrollback) -> Self {
        let scrollback = match scrollback {
            Scrollback::Disabled => None,
            Scrollback::Enabled { capacity } => Some(ScrollbackState {
                rows: alloc::collections::VecDeque::new(),
                capacity,
                offset: 0,
                unbounded_len: 0,
            }),
        };
        Self {
            size,
            pos: Pos::default(),
            saved_pos: Pos::default(),
            rows: Vec::new(),
            scroll_top: 0,
            scroll_bottom: size.rows() - 1,
            origin_mode: false,
            saved_origin_mode: false,
            scrollback,
            history_counters: (0, 0, 0),
            lines_dropped: 0,
            now: 0,
            large_scrolls: (0, 0),
        }
    }

    /// The count of large region scrolls so far (see `large_scrolls`).
    pub fn large_scrolls(&self) -> (u32, u32) {
        self.large_scrolls
    }

    pub(crate) fn set_large_scrolls(&mut self, n: (u32, u32)) {
        self.large_scrolls = n;
    }

    /// A scroll of the region happened (a line feed, RI, SU or SD): counted when the
    /// region is large (tty_large_region, orlower - orupper >= sy / 2).
    pub fn note_region_scroll(&mut self) {
        if self.scroll_bottom.saturating_sub(self.scroll_top) >= self.size.rows() / 2 {
            self.large_scrolls.0 = self.large_scrolls.0.wrapping_add(1);
        }
    }

    /// The same for IL and DL, which tmux draws with the terminal's own commands
    /// only on the full width, even with margins.
    pub fn note_lines_scroll(&mut self) {
        if self.scroll_bottom.saturating_sub(self.scroll_top) >= self.size.rows() / 2 {
            self.large_scrolls.1 = self.large_scrolls.1.wrapping_add(1);
        }
    }

    pub fn allocate_rows(&mut self) {
        if self.rows.is_empty() {
            self.rows.resize_with(usize::from(self.size.rows()), || {
                crate::row::Row::new(self.size.cols())
            });
        }
    }

    pub fn clear(&mut self) {
        self.pos = Pos::default();
        self.saved_pos = Pos::default();
        for row in self.drawing_rows_mut() {
            row.reset();
        }
        self.scroll_top = 0;
        self.scroll_bottom = self.size.rows() - 1;
        self.origin_mode = false;
        self.saved_origin_mode = false;
    }

    pub fn size(&self) -> Size {
        self.size
    }

    pub fn set_size<F>(&mut self, size: Size, on_row: F)
    where
        F: FnMut(&crate::row::Row),
    {
        if size == self.size {
            return;
        }

        // screen_resize_y resets the scroll region when the height changes (a
        // change of width alone keeps it); the scrollback offset always resets.
        let height_changed = size.rows() != self.size.rows();
        if height_changed {
            self.scroll_top = 0;
            self.scroll_bottom = self.size.rows() - 1;
        }
        if let Some(scrollback) = &mut self.scrollback {
            scrollback.offset = 0;
        }

        let new_row = || crate::row::Row::new(size.cols());
        let diff = self.size.rows().abs_diff(size.rows());
        // `rows` might be empty if this is the alternate screen and the rows
        // haven't been allocated (Self::allocate_rows) yet.
        let is_empty = self.rows.is_empty();
        let pos_diff = if is_empty {
            0
        } else if size.rows() < self.size.rows() {
            let num_excess_bottom = self.size.rows() - self.pos.row - 1;
            let num_pushed = diff.saturating_sub(num_excess_bottom);
            self.scroll_up_stamped(num_pushed, on_row, false, crate::attrs::Attrs::new());
            self.rows.truncate(size.rows().into());
            num_pushed
        } else if let Some(scrollback) = &mut self.scrollback {
            let num_pulled = u16::try_from(scrollback.unbounded_len)
                .unwrap_or(u16::MAX)
                .min(diff);
            // Number of rows actually pulled from scrollback.
            let num_pulled_scrollback =
                scrollback.rows.len().min(num_pulled.into());
            // Number of blank rows inserted at the top, because our scrollback
            // buffer isn't as large as the theoretical amount of scrollback
            // an unbounded terminal would have.
            let num_pulled_blank =
                usize::from(num_pulled) - num_pulled_scrollback;
            let pulled =
                core::iter::repeat_with(new_row)
                    .take(num_pulled_blank)
                    .chain(scrollback.rows.drain(
                        scrollback.rows.len() - num_pulled_scrollback..,
                    ));
            self.rows.splice(0..0, pulled);
            self.rows.resize_with(size.rows().into(), new_row);
            scrollback.unbounded_len -= usize::from(num_pulled);
            // the blank rows stand for lines dropped before: they take those numbers
            self.lines_dropped = self.lines_dropped.saturating_sub(num_pulled_blank as u64);
            num_pulled
        } else {
            self.rows.resize_with(size.rows().into(), new_row);
            0
        };

        if let Some(row) = self.rows.last_mut() {
            // The last row is maintained to always be a valid row
            row.wrap(false);
        }
        // Reflow after the vertical resize. Alternate-screen grids deliberately
        // keep their fixed layout; only the normal screen has scrollback.
        let reflow = size.cols() != self.size.cols() && self.scrollback.is_some() && !is_empty;
        if !reflow {
            for row in &mut self.rows { row.resize(size.cols(), crate::Cell::new()); }
        }

        // Maintain the cursor position relative to the bottom-left corner of
        // the screen.
        if size.rows() < self.size.rows() {
            self.pos.row = self.pos.row.saturating_sub(pos_diff);
            self.saved_pos.row = self
                .saved_pos
                .row
                .saturating_sub(pos_diff)
                .min(size.rows() - 1);
        } else {
            self.pos.row += pos_diff;
            self.saved_pos.row += pos_diff;
        }

        if reflow { self.reflow(size); self.history_counters.2 += 1; }
        self.pos.col = self.pos.col.min(size.cols() - 1);
        self.saved_pos.col = self.saved_pos.col.min(size.cols() - 1);
        if height_changed {
            self.scroll_bottom = size.rows() - 1;
        }
        self.size = size;

        if !is_empty {
            debug_assert_eq!(self.rows.len(), usize::from(self.size.rows()));
        }
        debug_assert!(self.pos.row < self.size.rows());
        debug_assert!(self.pos.col < self.size.cols());
        debug_assert!(self.saved_pos.row < self.size.rows());
        debug_assert!(self.saved_pos.col < self.size.cols());
    }

    /// Rewrap complete logical lines without losing their cells or attributes.
    /// The output is bounded by the configured history plus the visible rows,
    /// including when a very wide screen is resized to a single column.
    fn reflow(&mut self, size: Size) {
        use alloc::collections::VecDeque;
        let history = self.scrollback.as_mut().unwrap();
        let old_history = history.rows.len();
        let cursor_row = old_history + usize::from(self.pos.row);
        let saved_row = old_history + usize::from(self.saved_pos.row);
        let old_scrolled = history.unbounded_len;
        let limit = history.capacity.saturating_add(usize::from(size.rows()));
        let source = core::mem::take(&mut history.rows).into_iter().chain(core::mem::take(&mut self.rows));
        let mut out = VecDeque::new();
        let mut produced = 0usize;
        let mut row = crate::row::Row::new(size.cols());
        // `col` is the next cell of the new row, which is also grid_reflow's width count
        // for it: a tab is one cell of its width and its padding cells are width 0
        // (grid_get_cell1), as a wide character's are. A tab wider than the row is the
        // exception: the split loop puts its padding, which takes no columns, on the row
        // after it. A tab's padding has no cells here, so `pads` says that the row holds
        // some (tmux's line is not empty) and what follows them starts at column 0; tmux
        // keeps it past the padding cells, off the screen until the pane is widened
        let mut col = 0u16;
        let mut pads = false;
        let cols = size.cols();
        let mut cursor = (0usize, 0u16);
        let mut saved = (0usize, 0u16);
        let mut lines_dropped = 0u64;
        let mut emit = |row: crate::row::Row, out: &mut VecDeque<crate::row::Row>, produced: &mut usize| {
            if out.len() == limit && out.pop_front().is_some_and(|r| !r.wrapped()) { lines_dropped += 1; }
            out.push_back(row);
            *produced += 1;
        };
        // grid_reflow splits the row a line starts on and joins the rows after it until
        // one does not fit, whose rest is then a line of its own (`line_row`); a split
        // whose first cell is wider than the row leaves an empty row before it
        let (mut line_row, mut split) = (0usize, false);
        // gl->cellsize of the row being built (grid_reflow): a line moved across keeps
        // its own (`base`), one others are joined onto grows from it a cell at a time
        // (grid_set_cell), the first part of a split line has exactly its cells and the
        // rest of a line a join consumed part of exactly what was left; the other parts
        // of a split line are written a cell at a time into new lines (`first` false)
        let (mut base, mut first, mut joined, mut start) = (0u16, true, false, 0usize);
        macro_rules! cellsize {
            ($split:expr) => {
                if $split && first { col } else if first && !joined { base } else { crate::row::grown_cellsize(base, 0, col, cols) }
            };
        }
        // ends the row, `$split` if the line it is part of goes on in the next one, which
        // starts with cellsize `$base` (`$first` if it is a line of its own)
        macro_rules! wrap {
            ($split:expr, $base:expr, $first:expr, $start:expr) => {{
                row.wrap(true);
                row.set_cellsize(cellsize!($split));
                emit(row, &mut out, &mut produced);
                row = crate::row::Row::new(cols);
                col = 0;
                (base, first, joined, start) = ($base, $first, false, $start);
            }};
        }
        for (index, mut old) in source.enumerate() {
            let wrapped = old.wrapped();
            if !wrapped { old.trim(); }
            // grid_reflow_move: a whole line that fits, with nothing the loop below would
            // change (cursor, tabs, links, unpaired wide cells), is the row it would build
            if !wrapped && col == 0 && !pads && old.cols() <= cols && index != cursor_row && index != saved_row
                && !old.has_metadata() && old.wide_pairs_ok() && !slow_reflow() {
                emit(old, &mut out, &mut produced);
                (line_row, split) = (index + 1, false);
                continue;
            }
            let end = if wrapped { old.used_len() } else { old.cols() };
            // rewrapped rows keep the time their line entered the history
            if col == 0 && !pads {
                row.set_time(old.time());
                row.set_flags(old.flags());
                (base, first, joined, start) = (old.cellsize(), true, false, index);
            }
            let mut x = 0u16;
            while x < end {
                let Some(cell) = old.get(x) else { break };
                if cell.is_wide_continuation() { x += 1; continue; }
                let metadata = old.cell_metadata(x).cloned();
                let tab = metadata.as_ref().map_or(0, |m| m.tab_width);
                // columns taken (a tab wider than the row is kept, clipped to it) and the
                // cells it has here
                // a wide cell in the last column has no continuation cell (its second
                // half was off the screen, screen_write_combine): it gets one here, and a
                // cursor after it keeps its offset, on the second half (grid_unwrap_position)
                let next = old.get(x + 1);
                let half = next.is_some_and(crate::Cell::is_wide_continuation);
                let (width, span) = if tab > 0 { (tab, tab.min(end - x)) } else if cell.is_wide() { (2, if next.is_some() && !half { 1 } else { 2 }) } else { (1, 1) };
                if (col > 0 || pads) && col.saturating_add(width) > cols {
                    if index != line_row {
                        // the rest of a row a join stopped in keeps its line (flags, time)
                        (line_row, split) = (index, false);
                        // a row none of which was joined is its own line still
                        wrap!(false, if x == 0 { old.cellsize() } else { end - x }, true, index);
                        row.set_time(old.time());
                        row.set_flags(old.flags());
                    } else {
                        let first_part = !split;
                        split = true;
                        wrap!(true, 0, false, index);
                        if first_part && width > cols { wrap!(true, 0, false, index); }
                    }
                    pads = false;
                }
                // a cursor inside a tab keeps its offset, on a wide character its first half
                let within = |c: u16| if tab > 0 { (col + c - x).min(cols - 1) } else if next.is_none() && c > x { col + 1 } else { col };
                let cover = if tab > 0 { span } else { width };
                if index == cursor_row && self.pos.col >= x && self.pos.col < x + cover { cursor = (produced, within(self.pos.col)); }
                if index == saved_row && self.saved_pos.col >= x && self.saved_pos.col < x + cover { saved = (produced, within(self.saved_pos.col)); }
                // A two-column glyph cannot fit in a one-column terminal.
                if tab > 0 || width <= cols {
                    for i in 0..width.min(cols - col) {
                        // a tab's cells cut off by an earlier, narrower row are its blanks again
                        let c = if i < span { old.get(x + i).cloned() } else { None }.filter(|c| tab > 0 || i == 0 || c.is_wide_continuation())
                            .unwrap_or_else(|| if tab > 0 { cell.clone() } else { let mut c = crate::Cell::new(); c.set_wide_continuation(true); c });
                        *row.get_mut_untracked(col + i).unwrap() = c;
                    }
                    if index != start { joined = true; }
                    if let Some(m) = metadata { row.set_metadata(col, m); }
                    col += width.min(cols - col);
                }
                // the padding of a tab, or of a wide character in one column, wider than
                // the row starts the next one (width + 0 > sx)
                if width > cols && (tab > 0 || half) {
                    let part = index == line_row;
                    if !part { (line_row, split) = (index, false); } else { split = true; }
                    wrap!(part, 0, false, index);
                    pads = true;
                }
                x += span;
            }
            if index == cursor_row && self.pos.col >= x { cursor = (produced,col.saturating_add(self.pos.col-x).min(cols-1)); }
            if index == saved_row && self.saved_pos.col >= x { saved = (produced,col.saturating_add(self.saved_pos.col-x).min(cols-1)); }
            if !wrapped {
                row.set_cellsize(cellsize!(false));
                emit(row, &mut out, &mut produced);
                row = crate::row::Row::new(cols);
                (col, pads) = (0, false);
                (line_row, split) = (index + 1, false);
            }
        }
        if col > 0 || pads { row.set_cellsize(cellsize!(false)); emit(row, &mut out, &mut produced); }
        while out.len() < usize::from(size.rows()) {
            emit(crate::row::Row::new(size.cols()), &mut out, &mut produced);
        }
        self.lines_dropped += lines_dropped;
        let discarded = produced - out.len();
        let new_history = out.len() - usize::from(size.rows());
        self.rows = out.drain(new_history..).collect();
        // rows moved as they were are no wider than the screen, and are trimmed
        for row in &mut self.rows { row.widen_sparse(cols); }
        history.rows = out;
        // like rows that scroll into the history; a wrapped row keeps its width
        for row in &mut history.rows { if !row.wrapped() { row.trim(); } row.compact(); }
        history.unbounded_len = old_scrolled.min(new_history);
        history.offset = 0;
        self.pos.row = cursor.0.saturating_sub(discarded + new_history).min(usize::from(size.rows()-1)) as u16;
        self.pos.col = cursor.1;
        self.saved_pos.row = saved.0.saturating_sub(discarded + new_history).min(usize::from(size.rows()-1)) as u16;
        self.saved_pos.col = saved.1;
    }

    pub fn history_counters(&self) -> (u64, u64, u64) {
        self.history_counters
    }

    pub fn now(&self) -> u64 {
        self.now
    }

    pub fn set_now(&mut self, now: u64) {
        self.now = now;
    }

    pub fn set_history_counters(&mut self, counters: (u64, u64, u64)) {
        self.history_counters = counters;
    }

    pub fn lines_dropped(&self) -> u64 {
        self.lines_dropped
    }

    pub fn set_lines_dropped(&mut self, lines: u64) {
        self.lines_dropped = lines;
    }

    /// Counts the lines that end in `rows` (rows leaving the top of the history).
    fn count_dropped<'a>(lines: &mut u64, rows: impl IntoIterator<Item = &'a crate::row::Row>) {
        *lines += rows.into_iter().filter(|r| !r.wrapped()).count() as u64;
    }

    pub fn origin_mode(&self) -> bool {
        self.origin_mode
    }

    pub fn scroll_region(&self) -> (u16, u16) {
        (self.scroll_top, self.scroll_bottom)
    }

    pub fn pos(&self) -> Pos {
        self.pos
    }

    pub fn set_pos(&mut self, mut pos: Pos) {
        if self.origin_mode {
            pos.row = pos.row.saturating_add(self.scroll_top);
        }
        self.pos = pos;
        self.row_clamp_top(self.origin_mode);
        self.row_clamp_bottom(self.origin_mode);
        self.col_clamp();
    }

    /// Moves the cursor ignoring origin mode, kept on the screen.
    pub fn set_pos_abs(&mut self, pos: Pos) {
        self.pos = Pos {
            row: pos.row.min(self.size.rows() - 1),
            col: pos.col.min(self.size.cols() - 1),
        };
    }

    pub fn save_cursor(&mut self) {
        self.saved_pos = self.pos;
        self.saved_origin_mode = self.origin_mode;
    }

    pub fn restore_cursor(&mut self) {
        self.pos = self.saved_pos;
        self.origin_mode = self.saved_origin_mode;
    }

    pub fn visible_rows(&self) -> impl Iterator<Item = &crate::row::Row> {
        self.scrollback
            .as_ref()
            .map(|s| s.rows.iter().skip(s.rows.len() - s.offset))
            .into_iter()
            .flatten()
            .chain(&self.rows)
            .take(self.rows.len())
    }

    pub fn drawing_rows(&self) -> impl Iterator<Item = &crate::row::Row> {
        self.rows.iter()
    }

    pub fn drawing_rows_mut(
        &mut self,
    ) -> impl Iterator<Item = &mut crate::row::Row> {
        self.rows.iter_mut()
    }

    /// Row `row` of [`Grid::visible_rows`], looked up directly: the rows of
    /// scrollback the view is scrolled back over, then the screen's rows.
    pub fn visible_row(&self, row: u16) -> Option<&crate::row::Row> {
        let row = usize::from(row);
        if row >= self.rows.len() {
            return None;
        }
        match &self.scrollback {
            Some(s) if row < s.offset => s.rows.get(s.rows.len() - s.offset + row),
            Some(s) => self.rows.get(row - s.offset),
            None => self.rows.get(row),
        }
    }

    pub fn drawing_row(&self, row: u16) -> Option<&crate::row::Row> {
        self.drawing_rows().nth(usize::from(row))
    }

    pub fn drawing_row_mut(
        &mut self,
        row: u16,
    ) -> Option<&mut crate::row::Row> {
        self.drawing_rows_mut().nth(usize::from(row))
    }

    pub fn current_row_mut(&mut self) -> &mut crate::row::Row {
        self.drawing_row_mut(self.pos.row)
            // we assume self.pos.row is always valid
            .unwrap()
    }

    pub fn visible_cell(&self, pos: Pos) -> Option<&crate::Cell> {
        self.visible_row(pos.row).and_then(|r| r.get(pos.col))
    }

    pub fn drawing_cell(&self, pos: Pos) -> Option<&crate::Cell> {
        self.drawing_row(pos.row).and_then(|r| r.get(pos.col))
    }

    pub fn drawing_cell_mut(&mut self, pos: Pos) -> Option<&mut crate::Cell> {
        self.drawing_row_mut(pos.row)
            .and_then(|r| r.get_mut(pos.col))
    }

    /// Number of rows from the oldest history row through the bottom of the screen.
    /// Row `index` counted from the oldest history row (0), ignoring the
    /// current scrollback view offset.
    pub fn absolute_row(&self, index: usize) -> Option<&crate::row::Row> {
        let history = self.scrollback_len();
        if index < history {
            self.scrollback.as_ref().and_then(|s| s.rows.get(index))
        } else {
            self.rows.get(index - history)
        }
    }

    /// Every history and screen row.
    pub fn for_each_row_mut(&mut self, f: impl FnMut(&mut crate::row::Row)) {
        let history = self.scrollback.iter_mut().flat_map(|s| s.rows.iter_mut());
        history.chain(self.rows.iter_mut()).for_each(f);
    }

    /// The history rows, taken (another grid's history goes in with
    /// [`Grid::set_history`]).
    pub fn take_history(&mut self) -> alloc::collections::VecDeque<crate::row::Row> {
        self.scrollback.as_mut().map(|s| { s.offset = 0; s.unbounded_len = 0; core::mem::take(&mut s.rows) }).unwrap_or_default()
    }

    pub fn set_history(&mut self, rows: alloc::collections::VecDeque<crate::row::Row>) {
        // as after a clear into the history (hscrolled 0): growing does not pull it back
        if let Some(s) = self.scrollback.as_mut() {
            s.unbounded_len = 0;
            s.rows = rows;
        }
    }

    pub fn scrollback_capacity(&self) -> usize {
        self.scrollback.as_ref().map_or(0, |s| s.capacity)
    }

    pub fn scrollback_len(&self) -> usize {
        self.scrollback.as_ref().map_or(0, |s| s.rows.len())
    }

    /// session_update_history: a new history-limit, with the history over it
    /// collected at once (grid_collect_history(gd, 1)). Like tmux a full history
    /// loses at least one line.
    pub fn set_scrollback_capacity(&mut self, limit: usize) {
        let Some(s) = self.scrollback.as_mut() else { return };
        s.capacity = limit;
        let len = s.rows.len();
        if len == 0 || len < limit {
            return;
        }
        let ny = (len - limit).max(1).min(len);
        Self::count_dropped(&mut self.lines_dropped, s.rows.range(..ny));
        s.rows.drain(..ny);
        self.history_counters.1 += ny as u64;
        s.offset = s.offset.min(s.rows.len());
        s.unbounded_len = s.unbounded_len.saturating_sub(ny);
    }

    pub fn scrollback(&self) -> usize {
        self.scrollback.as_ref().map_or(0, |s| s.offset)
    }

    /// Ensures every visible row of scrollback is at least the width of the
    /// screen.
    fn grow_visible_scrollback(scrollback: &mut ScrollbackState, size: Size) {
        let scrollback_len = scrollback.rows.len();
        scrollback
            .rows
            .iter_mut()
            .skip(scrollback_len - scrollback.offset)
            .take(size.rows().into())
            .for_each(|row| {
                row.grow(size.cols(), crate::cell::Cell::new());
            });
    }

    pub fn set_scrollback(&mut self, rows: usize) {
        let Some(scrollback) = &mut self.scrollback else {
            return;
        };
        scrollback.offset = rows.min(scrollback.rows.len());
        Self::grow_visible_scrollback(scrollback, self.size);
    }

    pub fn write_contents(&self, contents: &mut String) {
        let mut wrapping = false;
        for row in self.visible_rows() {
            row.write_contents(contents, 0, self.size.cols(), wrapping);
            if !row.wrapped() {
                contents.push('\n');
            }
            wrapping = row.wrapped();
        }

        while contents.ends_with('\n') {
            contents.truncate(contents.len() - 1);
        }
    }

    pub fn write_contents_formatted(
        &self,
        contents: &mut String,
    ) -> crate::attrs::Attrs {
        crate::term::ClearAttrs.write_buf(contents);
        crate::term::ClearScreen.write_buf(contents);

        let mut prev_attrs = crate::attrs::Attrs::default();
        let mut prev_pos = Pos::default();
        let mut wrapping = false;

        for (i, row) in self.visible_rows().enumerate() {
            // we limit the number of cols to a u16 (see Size), so
            // visible_rows() can never return more rows than will fit
            let i = i.try_into().unwrap();
            let (new_pos, new_attrs) = row.write_contents_formatted(
                contents,
                0,
                self.size.cols(),
                i,
                wrapping,
                Some(prev_pos),
                Some(prev_attrs),
            );
            prev_pos = new_pos;
            prev_attrs = new_attrs;
            wrapping = row.wrapped();
        }

        self.write_cursor_position_formatted(
            contents,
            Some(prev_pos),
            Some(prev_attrs),
        );

        prev_attrs
    }

    pub fn write_contents_formatted_basic(
        &self,
        writer: &mut impl alloc::fmt::Write,
        range: crate::capture::BasicFormattedCaptureRange<'_>,
    ) -> alloc::fmt::Result {
        fn write<'a>(
            rows: impl Iterator<Item = &'a crate::row::Row>,
            writer: &mut impl alloc::fmt::Write,
            state: &mut crate::capture::BasicFormattedCaptureState,
        ) -> alloc::fmt::Result {
            rows.map(crate::capture::RowContents)
                .try_for_each(|row| row.write_formatted_basic(writer, state))
        }
        match range {
            crate::capture::BasicFormattedCaptureRange::Full(state) => {
                if let Some(scrollback) = &self.scrollback {
                    write(scrollback.rows.iter(), writer, state)?;
                }
                write(self.rows.iter(), writer, state)
            }
            crate::capture::BasicFormattedCaptureRange::Visible => write(
                self.visible_rows(),
                writer,
                &mut crate::capture::BasicFormattedCaptureState::new(),
            ),
        }
    }

    pub fn write_contents_diff(
        &self,
        contents: &mut String,
        prev: &Self,
        mut prev_attrs: crate::attrs::Attrs,
    ) -> crate::attrs::Attrs {
        let mut prev_pos = prev.pos;
        let mut wrapping = false;
        let mut prev_wrapping = false;
        for (i, (row, prev_row)) in
            self.visible_rows().zip(prev.visible_rows()).enumerate()
        {
            // we limit the number of cols to a u16 (see Size), so
            // visible_rows() can never return more rows than will fit
            let i = i.try_into().unwrap();
            let (new_pos, new_attrs) = row.write_contents_diff(
                contents,
                prev_row,
                0,
                self.size.cols(),
                i,
                wrapping,
                prev_wrapping,
                prev_pos,
                prev_attrs,
            );
            prev_pos = new_pos;
            prev_attrs = new_attrs;
            wrapping = row.wrapped();
            prev_wrapping = prev_row.wrapped();
        }

        self.write_cursor_position_formatted(
            contents,
            Some(prev_pos),
            Some(prev_attrs),
        );

        prev_attrs
    }

    pub fn write_cursor_position_formatted(
        &self,
        contents: &mut String,
        prev_pos: Option<Pos>,
        prev_attrs: Option<crate::attrs::Attrs>,
    ) {
        let prev_attrs = prev_attrs.unwrap_or_default();
        // writing a character to the last column of a row doesn't wrap the
        // cursor immediately - it waits until the next character is actually
        // drawn. it is only possible for the cursor to have this kind of
        // position after drawing a character though, so if we end in this
        // position, we need to redraw the character at the end of the row.
        if prev_pos != Some(self.pos) && self.pos.col >= self.size.cols() {
            let mut pos = Pos {
                row: self.pos.row,
                col: self.size.cols() - 1,
            };
            if self
                .drawing_cell(pos)
                // we assume self.pos.row is always valid, and self.size.cols
                // - 1 is always a valid column
                .unwrap()
                .is_wide_continuation()
            {
                pos.col = self.size.cols() - 2;
            }
            let cell =
                // we assume self.pos.row is always valid, and self.size.cols
                // - 2 must be a valid column because self.size.cols - 1 is
                // always valid and we just checked that the cell at
                // self.size.cols - 1 is a wide continuation character, which
                // means that the first half of the wide character must be
                // before it
                self.drawing_cell(pos).unwrap();
            if cell.has_contents() {
                if let Some(prev_pos) = prev_pos {
                    crate::term::MoveFromTo::new(prev_pos, pos)
                        .write_buf(contents);
                } else {
                    crate::term::MoveTo::new(pos).write_buf(contents);
                }
                cell.attrs().write_escape_code_diff(contents, &prev_attrs);
                contents.push_str(cell.contents());
                prev_attrs.write_escape_code_diff(contents, cell.attrs());
            } else {
                // if the cell doesn't have contents, we can't have gotten
                // here by drawing a character in the last column. this means
                // that as far as i'm aware, we have to have reached here from
                // a newline when we were already after the end of an earlier
                // row. in the case where we are already after the end of an
                // earlier row, we can just write a few newlines, otherwise we
                // also need to do the same as above to get ourselves to after
                // the end of a row.
                let mut found = false;
                for i in (0..self.pos.row).rev() {
                    pos.row = i;
                    pos.col = self.size.cols() - 1;
                    if self
                        .drawing_cell(pos)
                        // i is always less than self.pos.row, which we assume
                        // to be always valid, so it must also be valid.
                        // self.size.cols - 1 is always a valid col.
                        .unwrap()
                        .is_wide_continuation()
                    {
                        pos.col = self.size.cols() - 2;
                    }
                    let cell = self
                        .drawing_cell(pos)
                        // i is always less than self.pos.row, which we assume
                        // to be always valid, so it must also be valid.
                        // self.size.cols - 2 is valid because self.size.cols
                        // - 1 is always valid, and col gets set to
                        // self.size.cols - 2 when the cell at self.size.cols
                        // - 1 is a wide continuation character, meaning that
                        // the first half of the wide character must be before
                        // it
                        .unwrap();
                    if cell.has_contents() {
                        if let Some(prev_pos) = prev_pos {
                            if prev_pos.row != i
                                || prev_pos.col < self.size.cols()
                            {
                                crate::term::MoveFromTo::new(prev_pos, pos)
                                    .write_buf(contents);
                                cell.attrs().write_escape_code_diff(
                                    contents,
                                    &prev_attrs,
                                );
                                contents.push_str(cell.contents());
                                prev_attrs.write_escape_code_diff(
                                    contents,
                                    cell.attrs(),
                                );
                            }
                        } else {
                            crate::term::MoveTo::new(pos).write_buf(contents);
                            cell.attrs().write_escape_code_diff(
                                contents,
                                &prev_attrs,
                            );
                            contents.push_str(cell.contents());
                            prev_attrs.write_escape_code_diff(
                                contents,
                                cell.attrs(),
                            );
                        }
                        contents.push_str(
                            &"\n".repeat(usize::from(self.pos.row - i)),
                        );
                        found = true;
                        break;
                    }
                }

                // this can happen if you get the cursor off the end of a row,
                // and then do something to clear the end of the current row
                // without moving the cursor (IL, DL, ED, EL, etc). we know
                // there can't be something in the last column because we
                // would have caught that above, so it should be safe to
                // overwrite it.
                if !found {
                    pos = Pos {
                        row: self.pos.row,
                        col: self.size.cols() - 1,
                    };
                    if let Some(prev_pos) = prev_pos {
                        crate::term::MoveFromTo::new(prev_pos, pos)
                            .write_buf(contents);
                    } else {
                        crate::term::MoveTo::new(pos).write_buf(contents);
                    }
                    contents.push(' ');
                    // we know that the cell has no contents, but it still may
                    // have drawing attributes (background color, etc)
                    let end_cell = self
                        .drawing_cell(pos)
                        // we assume self.pos.row is always valid, and
                        // self.size.cols - 1 is always a valid column
                        .unwrap();
                    end_cell
                        .attrs()
                        .write_escape_code_diff(contents, &prev_attrs);
                    crate::term::SaveCursor.write_buf(contents);
                    crate::term::Backspace.write_buf(contents);
                    crate::term::EraseChar::new(1).write_buf(contents);
                    crate::term::RestoreCursor.write_buf(contents);
                    prev_attrs
                        .write_escape_code_diff(contents, end_cell.attrs());
                }
            }
        } else if let Some(prev_pos) = prev_pos {
            crate::term::MoveFromTo::new(prev_pos, self.pos)
                .write_buf(contents);
        } else {
            crate::term::MoveTo::new(self.pos).write_buf(contents);
        }
    }

    pub fn erase_all_into_history<F>(&mut self, attrs: crate::attrs::Attrs, on_row: F)
    where F: FnMut(&crate::row::Row) {
        if self.scrollback.is_some() {
            // grid_view_clear_history: up to the last line with a used cell (cellused),
            // so lines only cleared or scrolled in with a background colour stay out
            let last = self.rows.iter().rposition(|r| r.used_len() != 0).map_or(0, |i| i+1);
            let region = (self.scroll_top,self.scroll_bottom);
            self.scroll_top = 0;
            self.scroll_bottom = self.size.rows()-1;
            self.scroll_up(last as u16,on_row);
            (self.scroll_top,self.scroll_bottom) = region;
            if let Some(h) = self.scrollback.as_mut() { h.unbounded_len = 0; }
        }
        self.erase_all(attrs);
    }

    pub fn erase_all(&mut self, attrs: crate::attrs::Attrs) {
        for row in self.drawing_rows_mut() {
            row.clear(attrs);
        }
    }

    pub fn erase_all_forward(&mut self, attrs: crate::attrs::Attrs) {
        let pos = self.pos;
        for row in self.drawing_rows_mut().skip(usize::from(pos.row) + 1) {
            row.clear(attrs);
        }

        if pos.col == 0 {
            // grid_clear_lines: from the line's start the whole line goes, marks too
            self.clear_line(pos.row, attrs);
        } else {
            self.erase_row_forward(attrs);
        }
    }

    pub fn erase_all_backward(&mut self, attrs: crate::attrs::Attrs) {
        let pos = self.pos;
        for row in self.drawing_rows_mut().take(usize::from(pos.row)) {
            row.clear(attrs);
        }
        if pos.row > 0 {
            self.unwrap_above(0);
        }

        if pos.col >= self.size.cols() - 1 {
            self.clear_line(pos.row, attrs);
        } else {
            self.erase_row_backward(attrs);
        }
    }

    /// grid_clear_lines on one screen line: its cells and every line flag go and the
    /// line above no longer wraps onto it.
    pub fn clear_line(&mut self, row: u16, attrs: crate::attrs::Attrs) {
        if let Some(r) = self.drawing_row_mut(row) {
            r.clear(attrs);
        }
        self.unwrap_above(row);
    }

    /// The line above screen line `row` (the last history line above the first) ends
    /// there (grid_clear_lines clears its GRID_LINE_WRAPPED).
    pub fn unwrap_above(&mut self, row: u16) {
        if row > 0 {
            if let Some(r) = self.drawing_row_mut(row - 1) {
                r.wrap(false);
            }
        } else if let Some(r) = self.scrollback.as_mut().and_then(|s| s.rows.back_mut()) {
            r.wrap(false);
        }
    }

    pub fn erase_all_scrollback<F>(&mut self, mut on_row: F)
    where
        F: FnMut(&crate::row::Row),
    {
        if let Some(scrollback) = &mut self.scrollback {
            Self::count_dropped(&mut self.lines_dropped, &scrollback.rows);
            for row in scrollback.rows.drain(..) {
                on_row(&row);
            }
            scrollback.unbounded_len = 0;
            scrollback.offset = 0;
            self.history_counters.2 += 1;
        }
    }

    pub fn erase_row(&mut self, attrs: crate::attrs::Attrs) {
        // screen_write_clearline: the line's OSC 133 marks survive; a line never written
        // (no cells, tmux's cellsize 0) with the default background is left alone, the
        // wrap of the line above included
        let row = self.current_row_mut();
        if row.cellsize() == 0 && row.used_len() == 0 && row.metadata().next().is_none() && attrs.bgcolor == crate::Color::Default {
            return;
        }
        let flags = row.flags() & !(crate::ROW_HYPERLINK | crate::ROW_EXTENDED);
        row.clear(attrs);
        row.set_flags(flags);
        self.unwrap_above(self.pos.row);
    }

    pub fn erase_row_forward(&mut self, attrs: crate::attrs::Attrs) {
        let size = self.size;
        let pos = self.pos;
        // screen_write_clearendofline: from the start it is the whole line
        if pos.col == 0 {
            self.erase_row(attrs);
            return;
        }
        self.current_row_mut().erase_range(pos.col..size.cols(), attrs);
    }

    pub fn erase_row_backward(&mut self, attrs: crate::attrs::Attrs) {
        let size = self.size;
        let pos = self.pos;
        self.current_row_mut().erase_range(0..pos.col.min(size.cols() - 1) + 1, attrs);
    }

    /// ICH: the cells put in are `blank` (grid_view_insert_cells with the
    /// background colour).
    pub fn insert_cells(&mut self, count: u16, blank: crate::attrs::Attrs) {
        let size = self.size;
        let pos = self.pos;
        let row = self.current_row_mut();
        row.insert(pos.col, count);
        if blank.bgcolor != crate::Color::Default && pos.col < size.cols() {
            row.erase_range(pos.col..pos.col.saturating_add(count.max(1)).min(size.cols()), blank);
        }
    }

    /// DCH: the cells moved in at the end of the row are `blank`
    /// (grid_view_delete_cells clears them with the background colour).
    pub fn delete_cells(&mut self, count: u16, blank: crate::attrs::Attrs) {
        let size = self.size;
        let pos = self.pos;
        let end = pos.col.saturating_add(count).min(size.cols());
        let row = self.current_row_mut();
        row.remove(pos.col..end);
        if blank.bgcolor != crate::Color::Default && pos.col < end {
            row.erase_range(size.cols() - (end - pos.col)..size.cols(), blank);
        }
    }

    /// Rows scrolled or inserted in are cleared with the background colour
    /// (grid_empty_line); with the default one they stay as they are, empty.
    fn blank_rows(rows: &mut [crate::row::Row], blank: crate::attrs::Attrs) {
        if blank.bgcolor != crate::Color::Default {
            for row in rows {
                row.clear(blank);
            }
        }
    }

    pub fn erase_cells(&mut self, count: u16, attrs: crate::attrs::Attrs) {
        let size = self.size;
        let pos = self.pos;
        // ECH over the whole line is grid_clear_lines
        if pos.col == 0 && count.max(1) >= size.cols() {
            self.clear_line(pos.row, attrs);
            return;
        }
        self.current_row_mut().erase_range(pos.col..pos.col.saturating_add(count).min(size.cols()), attrs);
    }

    /// The last row IL and DL move rows within: the bottom of the scroll region,
    /// or with the cursor outside it the bottom of the screen
    /// (screen_write_insertline and _deleteline use grid_view_insert_lines and
    /// grid_view_delete_lines there).
    fn lines_bottom(&self) -> u16 {
        if (self.scroll_top..=self.scroll_bottom).contains(&self.pos.row) {
            self.scroll_bottom
        } else {
            self.size.rows() - 1
        }
    }

    pub fn insert_lines(&mut self, count: u16, blank: crate::attrs::Attrs) {
        if count == 0 {
            return;
        }
        self.note_lines_scroll();
        let bottom = self.lines_bottom();
        let between = &mut self.rows
            [usize::from(self.pos.row)..=usize::from(bottom)];
        let num_between = between.len();
        let num_removed = usize::from(count).min(num_between);
        between.rotate_right(num_removed);
        for row in &mut between[..num_removed] {
            row.reset();
        }
        Self::blank_rows(&mut between[..num_removed], blank);
        // bottom is always a valid row
        self.rows[usize::from(bottom)].wrap(false);
    }

    pub fn delete_lines(&mut self, count: u16, blank: crate::attrs::Attrs) {
        if count > 0 {
            self.note_lines_scroll();
        }
        let bottom = self.lines_bottom();
        let between = &mut self.rows
            [usize::from(self.pos.row)..=usize::from(bottom)];
        let num_between = between.len();
        let num_removed = usize::from(count).min(num_between);
        for row in &mut between[..num_removed] {
            row.reset();
        }
        between.rotate_left(num_removed);
        Self::blank_rows(&mut between[num_between - num_removed..], blank);
    }

    pub fn scroll_up<F>(&mut self, count: u16, on_row: F)
    where
        F: FnMut(&crate::row::Row),
    {
        self.scroll_up_stamped(count, on_row, true, crate::attrs::Attrs::new());
    }

    /// Scrolls up, the rows coming in at the bottom `blank`.
    pub fn scroll_up_blank<F>(&mut self, count: u16, on_row: F, blank: crate::attrs::Attrs)
    where
        F: FnMut(&crate::row::Row),
    {
        self.scroll_up_stamped(count, on_row, true, blank);
    }

    /// Scrolls up; `stamp` gives the rows entering the history the current time
    /// (grid_scroll_history). Shrinking the screen moves rows into the history
    /// without one (screen_resize_y only grows hsize).
    fn scroll_up_stamped<F>(&mut self, count: u16, mut on_row: F, stamp: bool, blank: crate::attrs::Attrs)
    where
        F: FnMut(&crate::row::Row),
    {
        // This can be true even when `self.scrollback` is `None`; it controls
        // whether we call the `on_row` callback. With a history the top line of any
        // scroll region goes into it (grid_scroll_history_region).
        let scrollback_enabled = self.scroll_top == 0 || self.scrollback.is_some();
        let between = &mut self.rows
            [usize::from(self.scroll_top)..=usize::from(self.scroll_bottom)];
        let num_between = between.len();
        let count = usize::from(count).min(num_between);

        // Number of to-be-removed rows.
        let num_removed = count.min(num_between);
        let new_row = || crate::row::Row::new(self.size.cols());
        let now = self.now;

        if let Some(scrollback) =
            self.scrollback.as_mut().filter(|_| scrollback_enabled)
        {
            scrollback.unbounded_len =
                scrollback.unbounded_len.saturating_add(num_removed);

            // Number of rows that will be pushed to the scrollback.
            let num_pushed = count.min(scrollback.capacity);

            // grid_collect_history(gd, 0) before each line enters it: a full
            // history loses a tenth of its limit (at least one line) at once.
            let cap = scrollback.capacity;
            let (mut len, mut scrollback_overflow) = (scrollback.rows.len(), 0);
            for _ in 0..num_pushed {
                if len > 0 && len >= cap {
                    let ny = (cap / 10).max(1).min(len);
                    len -= ny;
                    scrollback_overflow += ny;
                }
                len += 1;
            }
            let scrollback_overflow = scrollback_overflow.min(scrollback.rows.len());
            Self::count_dropped(&mut self.lines_dropped, scrollback.rows.range(..scrollback_overflow));
            for row in scrollback.rows.drain(0..scrollback_overflow) {
                on_row(&row);
            }
            self.history_counters.0 += num_pushed as u64;
            self.history_counters.1 += scrollback_overflow as u64;

            // Number of rows that will simply be reset rather than pushed to
            // the scrollback.
            let num_reset = num_removed - num_pushed;

            // (with history-limit 0 every row scrolled off is a dropped line; rows
            // reset behind a history that keeps some are a gap the numbers skip)
            if scrollback.rows.is_empty() {
                Self::count_dropped(&mut self.lines_dropped, between[..num_reset].iter());
            }
            for row in &mut between[..num_reset] {
                on_row(row);
                row.reset();
            }

            scrollback.rows.extend(
                between[num_reset..num_removed].iter_mut().map(|row| {
                    // trim and compact; the new row writes into the storage the cells left
                    let storage = row.trim_compact_take();
                    if stamp { row.set_time(now); }
                    let mut new = new_row();
                    if let Some(storage) = storage { new.give_storage(storage); }
                    core::mem::replace(row, new)
                }),
            );

            if scrollback.offset > 0 {
                scrollback.offset = scrollback
                    .offset
                    .saturating_add(count)
                    .min(scrollback.rows.len());
            }
            Self::grow_visible_scrollback(scrollback, self.size);
        } else {
            for row in &mut between[..num_removed] {
                if scrollback_enabled {
                    on_row(row);
                }
                row.reset();
            }
        }

        // Finally, rotate the rows so the "removed" ones (which have now been
        // reset to empty) are at the bottom.
        between.rotate_left(num_removed);
        Self::blank_rows(&mut between[num_between - num_removed..], blank);
    }

    pub fn scroll_down(&mut self, count: u16, blank: crate::attrs::Attrs) {
        if count == 0 {
            return;
        }
        let between = &mut self.rows
            [usize::from(self.scroll_top)..=usize::from(self.scroll_bottom)];
        let num_between = between.len();
        let num_removed = usize::from(count).min(num_between);
        between.rotate_right(num_removed);
        for row in &mut between[..num_removed] {
            row.reset();
        }
        Self::blank_rows(&mut between[..num_removed], blank);
        // self.scroll_bottom is maintained to always be a valid row
        self.rows[usize::from(self.scroll_bottom)].wrap(false);
    }

    /// DECALN (screen_write_alignmenttest): E in every cell with default attributes, the
    /// cursor home and the scroll region reset.
    pub fn alignment_test(&mut self) {
        let cols = self.size.cols();
        for row in self.drawing_rows_mut() {
            row.clear(crate::attrs::Attrs::default());
            for col in 0..cols {
                if let Some(cell) = row.get_mut(col) {
                    cell.set('E', crate::attrs::Attrs::default());
                }
            }
            row.expand(cols);
        }
        self.scroll_top = 0;
        self.scroll_bottom = self.size.rows() - 1;
        self.pos = Pos::default();
    }

    /// screen_write_scrollregion: both rows are kept on the screen, a region
    /// of less than two rows is ignored (the cursor stays), and otherwise the
    /// cursor goes to the top left of the screen, origin mode or not.
    pub fn set_scroll_region(&mut self, top: u16, bottom: u16) {
        let last = self.size.rows() - 1;
        let (top, bottom) = (top.min(last), bottom.min(last));
        if top >= bottom {
            return;
        }
        self.scroll_top = top;
        self.scroll_bottom = bottom;
        self.pos = Pos::default();
    }

    /// What tmux keeps per screen rather than per grid, so it carries over
    /// between the normal and the alternate screen: the scroll region, origin
    /// mode and the cursor DECSC saved (s->rupper, s->rlower, MODE_ORIGIN and
    /// the input context's saved cursor).
    pub fn take_screen_state(&mut self, other: &Self) {
        self.scroll_top = other.scroll_top;
        self.scroll_bottom = other.scroll_bottom;
        self.origin_mode = other.origin_mode;
        self.saved_pos = other.saved_pos;
        self.saved_origin_mode = other.saved_origin_mode;
    }

    fn in_scroll_region(&self) -> bool {
        self.pos.row >= self.scroll_top && self.pos.row <= self.scroll_bottom
    }

    pub fn set_origin_mode(&mut self, mode: bool) {
        self.origin_mode = mode;
        self.set_pos(Pos { row: 0, col: 0 });
    }

    pub fn row_inc_clamp(&mut self, count: u16) {
        let in_scroll_region = self.in_scroll_region();
        self.pos.row = self.pos.row.saturating_add(count);
        self.row_clamp_bottom(in_scroll_region);
    }

    pub fn row_inc_scroll<F>(&mut self, count: u16, on_row: F) -> u16
    where
        F: FnMut(&crate::row::Row),
    {
        self.row_inc_scroll_blank(count, on_row, crate::attrs::Attrs::new())
    }

    /// A line feed (LF, IND, NEL): a row scrolled in is `blank`
    /// (screen_write_linefeed with the background colour; a wrap uses the
    /// default one).
    pub fn row_inc_scroll_blank<F>(&mut self, count: u16, on_row: F, blank: crate::attrs::Attrs) -> u16
    where
        F: FnMut(&crate::row::Row),
    {
        let in_scroll_region = self.in_scroll_region();
        self.pos.row = self.pos.row.saturating_add(count);
        let lines = self.row_clamp_bottom(in_scroll_region);
        if in_scroll_region {
            self.scroll_up_blank(lines, on_row, blank);
            if lines > 0 {
                self.note_region_scroll();
            }
            lines
        } else {
            0
        }
    }

    pub fn row_dec_clamp(&mut self, count: u16) {
        let in_scroll_region = self.in_scroll_region();
        self.pos.row = self.pos.row.saturating_sub(count);
        self.row_clamp_top(in_scroll_region);
    }

    /// `screen_write_reverseindex`: at the top of the scroll region the region scrolls
    /// down, anywhere else the cursor goes up a row unless it is on the first row
    /// (above the region too: the region is not scrolled from there).
    pub fn reverse_index(&mut self, blank: crate::attrs::Attrs) {
        if self.pos.row == self.scroll_top {
            self.scroll_down(1, blank);
            self.note_region_scroll();
        } else if self.pos.row > 0 {
            self.pos.row -= 1;
        }
    }

    pub fn row_set(&mut self, i: u16) {
        self.pos.row = i;
        self.row_clamp();
    }

    /// screen_write_cursormove with a row only (VPA): in origin mode it counts from
    /// the scroll region's top and stops at its bottom; the column, a pending wrap
    /// included, stays.
    pub fn row_set_origin(&mut self, i: u16) {
        self.row_set(if self.origin_mode { i.saturating_add(self.scroll_top).min(self.scroll_bottom) } else { i });
    }

    pub fn col_inc(&mut self, count: u16) {
        self.pos.col = self.pos.col.saturating_add(count);
    }

    pub fn col_inc_clamp(&mut self, count: u16) {
        self.pos.col = self.pos.col.saturating_add(count);
        self.col_clamp();
    }

    pub fn col_dec(&mut self, count: u16) {
        self.pos.col = self.pos.col.saturating_sub(count);
    }

    pub fn col_set(&mut self, i: u16) {
        self.pos.col = i;
        self.col_clamp();
    }

    pub fn col_wrap<F>(&mut self, width: u16, wrap: bool, on_row: F)
    where
        F: FnMut(&crate::row::Row),
    {
        if self.pos.col <= self.size.cols() - width {
            // we haven't reached the end of the row yet
            return;
        }

        let mut prev_pos = self.pos;
        self.pos.col = 0;
        let scrolled = self.row_inc_scroll(1, on_row);
        if prev_pos.row == 0 && scrolled > 0 {
            // we're trying to scroll but we're already at the top of the
            // grid - this can happen when the grid height is set to 1. in
            // this case, we want to do the scrolling (via row_inc_scroll)
            // but don't want to set the wrap state (since it never makes
            // sense on a 1-height grid).
            return;
        }

        prev_pos.row -= scrolled;
        let new_pos = self.pos;
        self.drawing_row_mut(prev_pos.row)
            // we assume self.pos.row is always valid, and so prev_pos.row
            // must be valid because it is always less than or equal to
            // self.pos.row
            .unwrap()
            .wrap(wrap && prev_pos.row + 1 == new_pos.row);
    }

    fn row_clamp_top(&mut self, limit_to_scroll_region: bool) -> u16 {
        if limit_to_scroll_region && self.pos.row < self.scroll_top {
            let rows = self.scroll_top - self.pos.row;
            self.pos.row = self.scroll_top;
            rows
        } else {
            0
        }
    }

    fn row_clamp_bottom(&mut self, limit_to_scroll_region: bool) -> u16 {
        let bottom = if limit_to_scroll_region {
            self.scroll_bottom
        } else {
            self.size.rows() - 1
        };
        if self.pos.row > bottom {
            let rows = self.pos.row - bottom;
            self.pos.row = bottom;
            rows
        } else {
            0
        }
    }

    fn row_clamp(&mut self) {
        if self.pos.row > self.size.rows() - 1 {
            self.pos.row = self.size.rows() - 1;
        }
    }

    fn col_clamp(&mut self) {
        if self.pos.col > self.size.cols() - 1 {
            self.pos.col = self.size.cols() - 1;
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Size {
    pub rows: core::num::NonZeroU16,
    pub cols: core::num::NonZeroU16,
}

impl Size {
    pub fn rows(self) -> u16 {
        self.rows.get()
    }

    pub fn cols(self) -> u16 {
        self.cols.get()
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Pos {
    pub row: u16,
    pub col: u16,
}

/// Whether reflow leaves out its fast path (for tests that compare the two paths).
#[cfg(test)]
fn slow_reflow() -> bool {
    SLOW_REFLOW.with(core::cell::Cell::get)
}

#[cfg(not(test))]
const fn slow_reflow() -> bool {
    false
}

#[cfg(test)]
std::thread_local! {
    static SLOW_REFLOW: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

#[cfg(test)]
mod reflow_tests {
    use alloc::{format, string::String, vec::Vec};
    use core::num::NonZeroU16;

    type RowState = (Vec<Option<crate::Cell>>, bool, u8, u64, u16, Vec<(u16, u16, Option<String>)>);

    fn state(p: &crate::Parser) -> (Vec<RowState>, (u16, u16), super::Pos, usize) {
        let s = p.screen();
        let cols = s.size().1.get();
        let rows = (0..s.history_rows_len()).map(|i| {
            let r = s.history_row(i).unwrap();
            let cells = (0..=cols).map(|c| r.cell(c).cloned()).collect();
            let meta = r.metadata().map(|(x, m)| (x, m.tab_width, m.hyperlink.as_ref().map(|h| h.uri.clone()))).collect();
            (cells, r.wrapped(), r.flags(), r.time(), r.used_len(), meta)
        });
        (rows.collect(), s.cursor_position(), s.grid().saved_pos, s.history_rows_len())
    }

    fn set_size(p: &mut crate::Parser, rows: u16, cols: u16, slow: bool) {
        super::SLOW_REFLOW.with(|s| s.set(slow));
        p.set_size(NonZeroU16::new(rows).unwrap(), NonZeroU16::new(cols).unwrap());
        super::SLOW_REFLOW.with(|s| s.set(false));
    }

    /// Lines moved whole by the reflow fast path come out as the general path builds
    /// them: cells, wrap, flags, time, used length, links and tabs, cursor and history.
    #[test]
    fn reflow_fast_path_matches_the_general_path() {
        let mut input = Vec::new();
        for i in 0..400u32 {
            match i % 10 {
                0 => input.extend_from_slice(format!("{i}\r\n").as_bytes()),
                1 => input.extend_from_slice(format!("\x1b[3{}m{}\x1b[0m\r\n", i % 8, "x".repeat((i % 150) as usize)).as_bytes()),
                2 => input.extend_from_slice("한글 wide 中文字符 ".repeat((i % 13) as usize).as_bytes()),
                3 => input.extend_from_slice(b"a\tb\tc\r\n"),
                4 => input.extend_from_slice(b"\x1b]8;;http://x\x07link\x1b]8;;\x07 tail\r\n"),
                5 => input.extend_from_slice(b"\x1b[41m  \x1b[0m\r\n"),
                6 => input.extend_from_slice(format!("{}\r\n", "y".repeat(79 + (i % 3) as usize)).as_bytes()),
                7 => input.extend_from_slice("e\u{301}\u{2764}\u{fe0f} \u{1f469}\u{200d}\u{1f4bb}\r\n".as_bytes()),
                8 => input.extend_from_slice(format!("\x1b]133;A\x07{}\x1b[38;2;1;2;3m\u{4e2d}\x1b[m\r\n", "z".repeat((i % 7) as usize)).as_bytes()),
                _ => input.extend_from_slice(b"\x1b[5;7Hmid\x1b[24;1H\r\n"),
            }
        }
        input.extend_from_slice(b"\x1b7\x1b[3;5H\x1b8partial\x1b[20;1H\x1b7\x1b[22;1H");
        let sizes = [(24u16, 80u16), (60, 200), (24, 80), (10, 33), (24, 120), (5, 1), (24, 80), (40, 79), (24, 81), (24, 2), (30, 80)];
        for hist in [0usize, 100, 5000] {
            let new = || crate::Parser::new(NonZeroU16::new(24).unwrap(), NonZeroU16::new(80).unwrap(), hist);
            let (mut fast, mut slow) = (new(), new());
            fast.screen_mut().set_time(7);
            slow.screen_mut().set_time(7);
            fast.process(&input);
            slow.process(&input);
            for (rows, cols) in sizes {
                set_size(&mut fast, rows, cols, false);
                set_size(&mut slow, rows, cols, true);
                assert!(state(&fast) == state(&slow), "history {hist} size {rows}x{cols}");
                let more = "more 中\r\n\x1b[2;3Hx\x1b[3;1H\x1b7\x1b[4;1H".as_bytes();
                fast.process(more);
                slow.process(more);
                assert!(state(&fast) == state(&slow), "history {hist} size {rows}x{cols} after output");
            }
        }
    }

    /// The fast path leaves rows with links, tabs, the cursor or unpaired wide cells to
    /// the general path.
    #[test]
    fn reflow_fast_path_skips_rows_it_cannot_move() {
        let cases: [&[u8]; 6] = [
            b"top\r\n\x1b]8;;http://x\x07ab\x1b]8;;\x07\r\nnext\r\n",
            b"top\r\na\tb\r\nnext\r\n",
            "top\r\n\u{4e2d}\u{6587}\x1b[2;2H\x1b[@x\r\nnext\r\n".as_bytes(),
            "top\r\n\x1b[2;5H\u{4e2d}\x1b[2;5H\x1b[P\r\nnext\r\n".as_bytes(),
            // a cell widened in the last column has no continuation cell
            "top\r\nabcdefghijklmnopqrs\u{1f1f0}\u{1f1f7}\r\nnext\r\n".as_bytes(),
            b"top\r\nsaved\x1b7\r\nnext\r\nlast",
        ];
        for input in cases {
            for (rows, cols) in [(4u16, 20u16), (4, 3), (6, 40), (4, 20)] {
                let new = || crate::Parser::new(NonZeroU16::new(4).unwrap(), NonZeroU16::new(20).unwrap(), 10);
                let (mut fast, mut slow) = (new(), new());
                fast.process(input);
                slow.process(input);
                set_size(&mut fast, rows, cols, false);
                set_size(&mut slow, rows, cols, true);
                assert!(state(&fast) == state(&slow), "{input:?} {rows}x{cols}");
            }
        }
    }

    /// A row that scrolls into the history compact hands its storage to the new row,
    /// which then reads and writes as an empty row.
    #[test]
    fn scrolled_rows_hand_their_storage_to_the_new_row() {
        let mut p = crate::Parser::new(NonZeroU16::new(2).unwrap(), NonZeroU16::new(10).unwrap(), 10);
        p.process(b"abcdefghij\r\n\x1b[31mred\x1b[m\r\n");
        let s = p.screen();
        assert_eq!(s.history_rows_len(), 3);
        assert_eq!(s.history_row(0).unwrap().cell(9).unwrap().contents(), "j");
        assert!(s.history_row(0).unwrap().cell(10).is_none());
        assert_eq!(s.history_row(1).unwrap().cell(2).unwrap().fgcolor(), crate::Color::Idx(1));
        assert!((0..10).all(|c| !s.cell(1, c).unwrap().has_contents()));
        assert!(s.cell(1, 10).is_none());
        p.process(b"\x1b[2;4Hz");
        let s = p.screen();
        assert_eq!(s.contents(), "red\n   z");
        assert!((0..3).all(|c| s.cell(1, c).unwrap() == s.cell(1, 9).unwrap()));
    }

    /// The logical lines of the screen with their numbers (from
    /// `history_lines_dropped`), joined while rows wrap.
    fn numbered_lines(p: &crate::Parser) -> Vec<(u64, String)> {
        let s = p.screen();
        let cols = s.size().1.get();
        let (mut out, mut line, mut n) = (Vec::new(), String::new(), s.history_lines_dropped());
        for i in 0..s.history_rows_len() {
            let r = s.history_row(i).unwrap();
            let mut text = String::new();
            r.write_plain(&mut text, cols);
            line.push_str(text.trim_end_matches(' '));
            if !r.wrapped() {
                out.push((n, core::mem::take(&mut line)));
                n += 1;
            }
        }
        out
    }

    /// A line keeps its number while it scrolls into the history, while the history
    /// drops lines at its limit, when the screen is rewrapped at another width or
    /// changes height, after a reset and after the history is cleared.
    #[test]
    fn logical_lines_keep_their_numbers() {
        let check = |p: &crate::Parser, what: &str| {
            let lines = numbered_lines(p);
            // (the first line can be the rest of one whose start was dropped)
            for (i, (n, text)) in lines.iter().filter(|(_, t)| !t.is_empty()).enumerate() {
                assert!(text.starts_with(&format!("L{n} y")) || (i == 0 && !text.starts_with('L')), "{what}: line {n} is {text:?}");
            }
            lines
        };
        for hist in [0usize, 7, 50, 1000] {
            let mut p = crate::Parser::new(NonZeroU16::new(10).unwrap(), NonZeroU16::new(30).unwrap(), hist);
            let mut next = 0u32;
            let mut write = |p: &mut crate::Parser, n: u32| {
                for _ in 0..n {
                    p.process(format!("L{next} y{}\r\n", "x".repeat((next as usize * 7) % 70)).as_bytes());
                    next += 1;
                }
            };
            write(&mut p, 40);
            check(&p, "written");
            for (rows, cols) in [(10u16, 50u16), (4, 50), (20, 13), (20, 80), (3, 7), (25, 30), (10, 30)] {
                p.set_size(NonZeroU16::new(rows).unwrap(), NonZeroU16::new(cols).unwrap());
                check(&p, &format!("{hist} {rows}x{cols}"));
                write(&mut p, 9);
                check(&p, &format!("{hist} {rows}x{cols} more"));
            }
            p.process(b"\x1b[3J");
            let lines = check(&p, "cleared");
            assert!(lines.first().is_some_and(|(n, _)| *n == p.screen().history_lines_dropped()));
            write(&mut p, 30);
            check(&p, "cleared and written");
            // a reset rewrites the screen in place (as ED 2 does) but keeps the count
            let before = p.screen().history_lines_dropped();
            p.process(b"\x1bc");
            assert_eq!(p.screen().history_lines_dropped(), before, "RIS");
        }
    }
}
