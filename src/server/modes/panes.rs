//! Panes mode (tmux 3.8 window-panes.c): display-panes as a pane mode. The pane shows a
//! (scaled) preview of a window's layout with a big number on each pane; a number key or a
//! click runs the template for that pane.

use super::{expand_as, format_cells, mode_style, FmtType, ModeAction, FONT};
use crate::cells::{Cell, Color, Line, Style};
use crate::layout::Rect;
use crate::server::vars::Target;
use crate::server::*;

pub const DEFAULT_TEMPLATE: &str = "select-pane -t '%%'";

pub struct Panes {
    pub owner: PaneId,
    pub session: Option<SessId>,
    /// The window whose panes are shown (-s, else the window of the pane).
    pub source: WinId,
    pub template: String,
    /// When the mode closes by itself (display-panes-time or -d); None stays until a key.
    pub until: Option<Instant>,
    /// -N: keys do not choose a pane.
    pub ignore_keys: bool,
    /// Zoomed unless -Z: Some(was already zoomed).
    pub zoomed: Option<bool>,
    pub kill: bool,
    pub client: Option<ClientId>,
    /// The pane's screen from before the mode zoomed it (window_panes_set_preview).
    pub preview: Option<Preview>,
}

/// A copy of what a pane shows, its mode's screen or its terminal (wp->screen): size,
/// cursor and cells. Only the part a drawing can show is kept: the whole screen up to the
/// area's size, round the cursor for a bigger (floating) pane.
pub struct Preview {
    size: (u16, u16),
    cursor: (u16, u16),
    hidden: bool,
    origin: (u16, u16),
    rows: Vec<Vec<Cell>>,
}

/// screen_write_preview's first column or row shown of `size`, for `n` of them round the
/// cursor at `c`.
fn preview_start(c: u16, n: u16, size: u16, hidden: bool) -> u16 {
    if hidden || n >= size { 0 } else { c.saturating_sub(n / 3).min(size - n) }
}

impl Preview {
    /// window_panes_set_preview: the pane's screen as it is now, for an area as big as
    /// the window.
    pub fn new(srv: &Server, pane: PaneId, client: Option<ClientId>, area: (u16, u16)) -> Option<Preview> {
        let p = srv.panes.get(&pane)?;
        if p.mode.is_some() {
            return Preview::of_mode(srv, pane, client, area, true, false);
        }
        let scr = p.screen();
        let (cy, cx) = scr.cursor_position();
        Some(Preview::copy(p.size, (cx, cy), scr.hide_cursor(), area, true, |y, x| scr.cell(y, x).map(crate::cells::cell_from_vt).unwrap_or_default()))
    }

    fn copy((pw, ph): (u16, u16), (cx, cy): (u16, u16), hidden: bool, (w, h): (u16, u16), round_cursor: bool, cell: impl Fn(u16, u16) -> Cell) -> Preview {
        let (nx, ny) = (w.max(1).min(pw), h.max(1).min(ph));
        let origin = if round_cursor { (preview_start(cx, nx, pw, hidden), preview_start(cy, ny, ph, hidden)) } else { (0, 0) };
        let rows = (0..ny).map(|y| (0..nx).map(|x| cell(origin.1 + y, origin.0 + x)).collect()).collect();
        Preview { size: (pw, ph), cursor: (cx, cy), hidden, origin, rows }
    }

    /// The screen of the mode `pane` is in. `scaled` is a drawing by screen_write_preview,
    /// which leaves a selection out (window_panes_copy_screen keeps it otherwise).
    /// `round_cursor` keeps the cells round the cursor, else those at the top left.
    fn of_mode(srv: &Server, pane: PaneId, client: Option<ClientId>, area: (u16, u16), round_cursor: bool, scaled: bool) -> Option<Preview> {
        let p = srv.panes.get(&pane)?;
        let size @ (pw, ph) = p.size;
        // the rows wanted, once the cursor is known (a huge pane's screen is not all drawn)
        let ny = area.1.max(1).min(ph);
        let wanted = |cy: u16, hidden: bool| {
            let y = if round_cursor { preview_start(cy, ny, ph, hidden) } else { 0 };
            y as usize..(y + ny) as usize
        };
        let draw = |rows: std::ops::Range<usize>| -> Option<(Vec<Line>, Option<(u16, u16)>)> {
            match p.mode.as_ref()? {
                PaneMode::Copy(cm) => {
                    let mut style = srv.copy_render_style(pane, client);
                    style.hide_selection = scaled;
                    let (lines, cur) = cm.render_rows(&style, rows);
                    Some((lines, Some((cur.1, cur.0))))
                }
                // another pane's panes mode, drawn without going into modes again
                PaneMode::Panes(m) => Some((m.render(srv, pw, ph, rows, true), None)),
                _ => srv.mode_rows(pane, client, size, rows),
            }
        };
        let cursor = match p.mode.as_ref()? {
            PaneMode::Clock => {
                let (frame, marker) = srv.clock_screen(pane, client, size, Color::Default);
                return Some(Preview::copy(size, (0, 0), true, area, false, |y, x| frame.get(x, y).filter(|c| c.style != marker).cloned().unwrap_or_default()));
            }
            PaneMode::Panes(_) => None,
            _ => draw(0..0)?.1,
        };
        let (cx, cy) = cursor.unwrap_or((0, 0));
        let lines = draw(wanted(cy, cursor.is_none()))?.0;
        Some(Preview::copy(size, (cx, cy), cursor.is_none(), area, round_cursor, |y, x| {
            let Some(line) = lines.get(y as usize) else { return Cell::default() };
            let mut cell = line.cells.get(x as usize).cloned().unwrap_or_default();
            // an empty cell is a blank, unless a wide character covers it
            if cell.text.is_empty() && (x == 0 || line.cells.get(x as usize - 1).is_none_or(|c| crate::width::str_width(&c.text) < 2)) {
                cell.text = " ".into();
            }
            cell
        }))
    }

    fn cell(&self, y: u16, x: u16) -> Cell {
        let (Some(y), Some(x)) = (y.checked_sub(self.origin.1), x.checked_sub(self.origin.0)) else { return Cell::default() };
        self.rows.get(y as usize).and_then(|r| r.get(x as usize)).cloned().unwrap_or_default()
    }
}

const BORDER_L: u8 = 1;
const BORDER_R: u8 = 2;
const BORDER_U: u8 = 4;
const BORDER_D: u8 = 8;

/// The area of each pane in the mode's screen, for clicks: (pane, x, y, w, h).
type Area = (PaneId, u16, u16, u16, u16);

fn map(v: u16, o: u16, d: u16) -> u16 {
    if o <= d { v } else { (v as u32 * d as u32 / o as u32) as u16 }
}

fn border_char(mask: u8) -> &'static str {
    const L: u8 = BORDER_L;
    const R: u8 = BORDER_R;
    const U: u8 = BORDER_U;
    const D: u8 = BORDER_D;
    match mask {
        m if m == L | R | U | D => "┼",
        m if m == L | R | U => "┴",
        m if m == L | R | D => "┬",
        m if m == L | R || m == L || m == R => "─",
        m if m == L | U | D => "┤",
        m if m == L | U => "┘",
        m if m == L | D => "┐",
        m if m == R | U | D => "├",
        m if m == R | U => "└",
        m if m == R | D => "┌",
        m if m == U | D || m == U || m == D => "│",
        _ => " ",
    }
}

/// The border lines of a w x h screen, kept only for rows `rows` (the rows drawn, and one
/// more each side for the joins): a huge pane's screen does not get a w x h map.
struct BorderMap {
    w: usize,
    h: usize,
    rows: std::ops::Range<usize>,
    m: Vec<u8>,
}

impl BorderMap {
    fn new(w: usize, h: usize, shown: &std::ops::Range<usize>) -> BorderMap {
        let rows = shown.start.saturating_sub(1)..(shown.end + 1).min(h);
        BorderMap { w, h, m: vec![0; w * rows.len()], rows }
    }
    fn index(&self, x: i32, y: i32) -> Option<usize> {
        (x >= 0 && y >= 0 && (x as usize) < self.w && self.rows.contains(&(y as usize))).then(|| (y as usize - self.rows.start) * self.w + x as usize)
    }
    fn mark(&mut self, x: i32, y: i32, mask: u8) {
        if let Some(i) = self.index(x, y) {
            self.m[i] |= mask;
        }
    }
    fn get(&self, x: i32, y: i32) -> u8 {
        self.index(x, y).map_or(0, |i| self.m[i])
    }
    fn vline(&mut self, x: i32, y: i32, y2: i32) {
        if x < 0 || x as usize >= self.w || y2 <= y {
            return;
        }
        let (y, y2) = (y.max(0), y2.min(self.h as i32));
        // the mask depends on the line's ends, so only the rows kept are walked
        for yy in y.max(self.rows.start as i32)..y2.min(self.rows.end as i32) {
            let mut mask = 0;
            if yy > y {
                mask |= BORDER_U;
            }
            if yy + 1 < y2 {
                mask |= BORDER_D;
            }
            self.mark(x, yy, if mask == 0 { BORDER_U | BORDER_D } else { mask });
        }
    }
    fn hline(&mut self, x: i32, x2: i32, y: i32) {
        if y < 0 || y as usize >= self.h || !self.rows.contains(&(y as usize)) || x2 <= x {
            return;
        }
        let (x, x2) = (x.max(0), x2.min(self.w as i32));
        for xx in x..x2 {
            let mut mask = 0;
            if xx > x {
                mask |= BORDER_L;
            }
            if xx + 1 < x2 {
                mask |= BORDER_R;
            }
            self.mark(xx, y, if mask == 0 { BORDER_L | BORDER_R } else { mask });
        }
    }
}

impl Panes {
    fn session_of(&self, srv: &Server) -> Option<SessId> {
        // the session given if it still has the window, else any session that does
        self.session
            .filter(|s| srv.sessions.get(s).is_some_and(|s| s.links.values().any(|w| *w == self.source)))
            .or_else(|| srv.links_of(self.source).first().map(|l| l.0))
    }

    /// The unzoomed layout of the source window: pane rects and separators.
    fn layout(&self, srv: &Server) -> Option<(Vec<(PaneId, Rect)>, Vec<crate::layout::Sep>, u16, u16)> {
        let w = srv.windows.get(&self.source)?;
        let area = Rect { x: 0, y: 0, w: w.sx.max(1), h: w.sy.max(1) };
        let (mut panes, mut seps) = (vec![], vec![]);
        w.layout.layout(area, &mut panes, &mut seps);
        Some((panes, seps, area.w, area.h))
    }

    fn pane_index(srv: &Server, wid: WinId, pane: PaneId) -> Option<usize> {
        let base = srv.opt_window_num(Some(wid), "pane-base-index").max(0) as usize;
        srv.windows.get(&wid)?.panes().iter().position(|p| *p == pane).map(|i| i + base)
    }

    /// Where each pane is drawn in a dsx x dsy screen (window_panes_get_geometry).
    fn areas(&self, srv: &Server, dsx: u16, dsy: u16) -> Vec<Area> {
        let Some((panes, _, osx, osy)) = self.layout(srv) else { return vec![] };
        let status = srv.opt_window(Some(self.source), "pane-border-status");
        let mut out = Vec::new();
        if dsx == 0 || dsy == 0 {
            return out;
        }
        for (p, r) in panes {
            let (x, y, mut x2, mut y2) = if osx <= dsx && osy <= dsy {
                (r.x, r.y, r.x + r.w, r.y + r.h)
            } else {
                (map(r.x, osx, dsx), map(r.y, osy, dsy), map(r.x + r.w, osx, dsx), map(r.y + r.h, osy, dsy))
            };
            if x >= dsx || y >= dsy {
                continue;
            }
            x2 = x2.max(x + 1).min(dsx);
            y2 = y2.max(y + 1).min(dsy);
            let (mut y, mut sy) = (y, y2 - y);
            if (status == "top" || status == "bottom") && sy > 1 {
                if status == "top" {
                    y += 1;
                }
                sy -= 1;
            }
            out.push((p, x, y, x2 - x, sy));
        }
        for (p, area, _) in self.floats(srv, dsx, dsy) {
            if let Some(area) = area {
                out.push((p, area.0, area.1, area.2, area.3));
            }
        }
        out
    }

    /// The floating panes of the source window back to front, as their saved (unzoomed)
    /// cells: the area drawn (window_panes_get_geometry clipped by
    /// window_panes_clip_floating_pane) and the border lines (x, y, x2, y2) around it
    /// (window_panes_get_floating_borders, -1 for a pane at the top or left edge).
    #[allow(clippy::type_complexity)]
    fn floats(&self, srv: &Server, dsx: u16, dsy: u16) -> Vec<(PaneId, Option<(u16, u16, u16, u16)>, (i32, i32, i32, i32))> {
        let Some(w) = srv.windows.get(&self.source) else { return vec![] };
        let (osx, osy) = (w.sx.max(1), w.sy.max(1));
        if dsx == 0 || dsy == 0 {
            return vec![];
        }
        let scaled = !(osx <= dsx && osy <= dsy);
        let m = |v: i64, o: u16, d: u16| if scaled { v * d as i64 / o as i64 } else { v };
        let mut out = Vec::new();
        for p in w.zlist().into_iter().rev() {
            let Some(g) = w.layout.geom(p) else { continue };
            let (gx, gy) = (g.x as i64, g.y as i64);
            let border = (
                if gx == 0 { -1 } else { m(gx - 1, osx, dsx) as i32 },
                if gy == 0 { -1 } else { m(gy - 1, osy, dsy) as i32 },
                m(gx + g.w as i64, osx, dsx) as i32,
                m(gy + g.h as i64, osy, dsy) as i32,
            );
            // tmux's unsigned offsets: a pane off the left or top is not drawn
            let area = (gx >= 0 && gy >= 0).then(|| {
                let (x, y) = (m(gx, osx, dsx), m(gy, osy, dsy));
                let (mut x2, mut y2) = (m(gx + g.w as i64, osx, dsx), m(gy + g.h as i64, osy, dsy));
                if x >= dsx as i64 || y >= dsy as i64 {
                    return None;
                }
                x2 = x2.max(x + 1).min(dsx as i64);
                y2 = y2.max(y + 1).min(dsy as i64);
                // window_panes_clip_floating_pane: inside the border lines
                let (mut bx, mut by, mut bx2, mut by2) = (x, y, x2 - 1, y2 - 1);
                let (cx, cy, cx2, cy2) = (border.0 as i64, border.1 as i64, border.2 as i64, border.3 as i64);
                if cx >= 0 && bx <= cx { bx = cx + 1; }
                if cy >= 0 && by <= cy { by = cy + 1; }
                if cx2 < dsx as i64 && bx2 >= cx2 { bx2 = cx2 - 1; }
                if cy2 < dsy as i64 && by2 >= cy2 { by2 = cy2 - 1; }
                (bx2 >= bx && by2 >= by).then_some((bx as u16, by as u16, (bx2 - bx + 1) as u16, (by2 - by + 1) as u16))
            }).flatten();
            out.push((p, area, border));
        }
        out
    }

    /// The mode's screen with only `rows` drawn: the other rows are empty and take no
    /// writes (a huge floating pane shows a few of its rows).
    pub fn render_rows(&self, srv: &Server, w: u16, h: u16, rows: std::ops::Range<usize>) -> Vec<Line> {
        self.render(srv, w, h, rows, false)
    }

    /// `nested`: this screen is drawn inside another pane's panes mode.
    fn render(&self, srv: &Server, w: u16, h: u16, rows: std::ops::Range<usize>, nested: bool) -> Vec<Line> {
        let (wu, hu) = (w as usize, h as usize);
        let mut grid: Vec<Vec<Cell>> = (0..hu).map(|y| if rows.contains(&y) { vec![Cell { text: " ".into(), style: Style::default() }; wu] } else { Vec::new() }).collect();
        let shown = rows.start.min(hu)..rows.end.min(hu);
        let Some((_, seps, osx, osy)) = self.layout(srv) else { return grid.into_iter().map(|cells| Line { cells, wrapped: false, ..Default::default() }).collect() };
        let sid = self.session_of(srv);
        let wid = self.source;
        let idx = sid.and_then(|s| srv.sessions.get(&s)).and_then(|s| s.links.iter().find(|(_, w)| **w == wid).map(|(i, _)| *i));
        let owner_t = srv.target_for_pane(self.owner);
        let scaled = !(osx <= w && osy <= h);
        let active = srv.windows.get(&wid).map(|w| w.active);
        let format = srv.opt_window(owner_t.wid, "display-panes-format");
        let draw_pane = |grid: &mut Vec<Vec<Cell>>, (p, x, y, sx, sy): Area| {
            let Some(pane) = srv.panes.get(&p) else { return };
            // the mode's own pane is drawn from its screen before the zoom, when that is big
            // enough, else from its terminal; another pane from what it shows, its mode's
            // screen if it is in one (window_panes_draw_pane)
            let shown = (p != self.owner && !(nested && matches!(pane.mode, Some(PaneMode::Panes(_)))))
                .then(|| Preview::of_mode(srv, p, self.client, (sx, sy), scaled, scaled))
                .flatten();
            let preview = shown.as_ref().or_else(|| self.preview.as_ref().filter(|v| p == self.owner && sx <= v.size.0 && sy <= v.size.1));
            let scr = pane.screen();
            let ((cx, cy), hidden, (pw, ph)) = match preview {
                Some(v) => (v.cursor, v.hidden, v.size),
                None => {
                    let (cy, cx) = scr.cursor_position();
                    ((cx, cy), scr.hide_cursor(), pane.size)
                }
            };
            let cell_at = |y: u16, x: u16| match preview {
                Some(v) => v.cell(y, x),
                None => scr.cell(y, x).map(crate::cells::cell_from_vt).unwrap_or_default(),
            };
            // the pane's content: the top left, or the area around the cursor when scaled
            let (px, py) = if !scaled || hidden {
                (0, 0)
            } else {
                let px = cx.saturating_sub(sx / 3);
                let px = if px + sx > pw { if sx > pw { 0 } else { pw - sx } } else { px };
                let py = cy.saturating_sub(sy / 3);
                let py = if py + sy > ph { if sy > ph { 0 } else { ph - sy } } else { py };
                (px, py)
            };
            for yy in 0..sy {
                if grid.get((y + yy) as usize).is_none_or(|r| r.is_empty()) {
                    continue;
                }
                for xx in 0..sx {
                    let cell = cell_at(py + yy, px + xx);
                    if let Some(row) = grid.get_mut((y + yy) as usize) {
                        if let Some(c) = row.get_mut((x + xx) as usize) {
                            *c = if cell.text.is_empty() && xx == 0 { Cell { text: " ".into(), ..cell } } else { cell };
                        }
                    }
                }
            }
            // screen_write_preview marks the cursor with reverse (borders may cover it later)
            if scaled && !hidden && cx >= px && cy >= py {
                if let Some(c) = grid.get_mut((y + cy - py) as usize).and_then(|r| r.get_mut((x + cx - px) as usize)) {
                    if c.text.is_empty() {
                        c.text = " ".into();
                    }
                    c.style.attrs |= crate::cells::INVERSE;
                }
            }
            // window_panes_draw_number
            let Some(number) = Panes::pane_index(srv, wid, p) else { return };
            let t = Target { sid, idx, wid: Some(wid), pane: Some(p) };
            let name = if active == Some(p) { "display-panes-active-colour" } else { "display-panes-colour" };
            let colour = crate::format::parse_color_with(&srv.opt_window(owner_t.wid, name), Some(&crate::server::vars::VarCtx { srv, t, client: None, extra: HashMap::new() })).unwrap_or(Color::Default);
            let fgc = Style { fg: colour, ..Style::default() };
            let bgc = Style { bg: colour, ..Style::default() };
            let buf = number.to_string();
            let lbuf = if number > 9 && number < 35 { ((b'a' + (number - 10) as u8) as char).to_string() } else { String::new() };
            let (len, llen) = (buf.len() as u16, lbuf.len() as u16);
            if sx < len {
                return;
            }
            let has_format = !format.is_empty();
            let put = |grid: &mut Vec<Vec<Cell>>, x: u16, y: u16, text: &str, style: Style| {
                for (i, ch) in text.chars().enumerate() {
                    if let Some(c) = grid.get_mut(y as usize).and_then(|r| r.get_mut(x as usize + i)) {
                        *c = Cell { text: ch.to_string(), style };
                    }
                }
            };
            let draw_format = |grid: &mut Vec<Vec<Cell>>| {
                if has_format {
                    let text = expand_as(srv, t, FmtType::Pane, &format, HashMap::new());
                    if !text.is_empty() {
                        for (i, c) in format_cells(&text, sx as usize, fgc).into_iter().enumerate() {
                            if c.text == " " && c.style == fgc {
                                continue; // format_draw leaves unused cells alone
                            }
                            if let Some(g) = grid.get_mut(y as usize).and_then(|r| r.get_mut(x as usize + i)) {
                                *g = c;
                            }
                        }
                    }
                }
            };
            let mut width = len * 6 - 1;
            if sx < width || sy < if has_format { 7 } else { 5 } {
                width = len;
                if llen != 0 && sx >= len + llen + 1 {
                    width += llen + 1;
                }
                let cx = x + (sx - width) / 2;
                let cy = y + sy / 2;
                put(grid, cx, cy, &buf, fgc);
                if width > len {
                    put(grid, cx + len, cy, &format!(" {lbuf}"), fgc);
                }
                if has_format && sy > 1 {
                    draw_format(grid);
                }
                return;
            }
            let mut px = (sx - width) / 2;
            let py = (sy - 5) / 2;
            for ch in buf.chars() {
                let Some((_, rows)) = FONT.iter().find(|(c, _)| *c == ch) else { continue };
                for (j, row) in rows.iter().enumerate() {
                    for (i, b) in row.chars().enumerate() {
                        if b == '#' {
                            put(grid, x + px + i as u16, y + py + j as u16, " ", bgc);
                        }
                    }
                }
                px += 6;
            }
            if sy <= 6 {
                return;
            }
            draw_format(grid);
            if llen != 0 {
                put(grid, (x + px).saturating_sub(llen + 1), y + py + 5, &lbuf, fgc);
            }
        };
        let floats = self.floats(srv, w, h);
        let tiled: Vec<Area> = self.areas(srv, w, h).into_iter().filter(|a| !floats.iter().any(|f| f.0 == a.0)).collect();
        for area in tiled {
            draw_pane(&mut grid, area);
        }

        // window_panes_draw_borders
        let mut bm = BorderMap::new(wu, hu, &shown);
        let mx = |v: u16| map(v, osx, w) as i32;
        let my = |v: u16| map(v, osy, h) as i32;
        for s in &seps {
            if s.vertical {
                bm.vline(mx(s.x), my(s.y), my(s.y + s.len));
            } else {
                bm.hline(mx(s.x), mx(s.x + s.len), my(s.y));
            }
        }
        let status = srv.opt_window(Some(wid), "pane-border-status");
        if status == "top" || status == "bottom" {
            if let Some((panes, _, _, _)) = self.layout(srv) {
                for (_, r) in panes {
                    let y = if status == "top" { my(r.y) } else { my(r.y + r.h) - 1 };
                    bm.hline(mx(r.x), mx(r.x + r.w), y);
                }
            }
        }
        // joins where a separator meets another line
        let horizontal = |m: u8| m & (BORDER_L | BORDER_R) != 0;
        let vertical = |m: u8| m & (BORDER_U | BORDER_D) != 0;
        for s in &seps {
            if s.vertical {
                let (x, y, y2) = (mx(s.x), my(s.y), my(s.y + s.len));
                if y > 0 && horizontal(bm.get(x, y - 1)) {
                    bm.mark(x, y - 1, BORDER_D);
                    bm.mark(x, y, BORDER_U);
                }
                if (y2 as usize) < hu && horizontal(bm.get(x, y2)) {
                    bm.mark(x, y2, BORDER_U);
                    bm.mark(x, y2 - 1, BORDER_D);
                }
            } else {
                let (x, x2, y) = (mx(s.x), mx(s.x + s.len), my(s.y));
                if x > 0 && vertical(bm.get(x - 1, y)) {
                    bm.mark(x - 1, y, BORDER_R);
                    bm.mark(x, y, BORDER_L);
                }
                if (x2 as usize) < wu && vertical(bm.get(x2, y)) {
                    bm.mark(x2, y, BORDER_L);
                    bm.mark(x2 - 1, y, BORDER_R);
                }
            }
        }
        let t = Target { sid, idx, wid: Some(wid), pane: active };
        let bstyle = mode_style(srv, &srv.opt_window(owner_t.wid, "display-panes-border-style"), Style::default(), t);
        for y in shown.clone() {
            for x in 0..wu {
                let m = bm.get(x as i32, y as i32);
                if m != 0 {
                    grid[y][x] = Cell { text: border_char(m).into(), style: bstyle };
                }
            }
        }
        // window_panes_draw_screen: the floating panes go over the tiled ones, back to front,
        // each on a cleared area inside its own border
        for (p, area, (bx, by, bx2, by2)) in floats {
            for yy in by.max(shown.start as i32)..=by2.min(shown.end as i32 - 1) {
                for xx in bx.max(0)..=bx2.min(w as i32 - 1) {
                    grid[yy as usize][xx as usize] = Cell { text: " ".into(), style: Style::default() };
                }
            }
            if let Some((x, y, sx, sy)) = area {
                draw_pane(&mut grid, (p, x, y, sx, sy));
            }
            let mut fm = BorderMap::new(wu, hu, &shown);
            fm.hline(bx, bx2 + 1, by);
            fm.hline(bx, bx2 + 1, by2);
            fm.vline(bx, by, by2 + 1);
            fm.vline(bx2, by, by2 + 1);
            for y in shown.clone() {
                for x in 0..wu {
                    let m = fm.get(x as i32, y as i32);
                    if m != 0 {
                        grid[y][x] = Cell { text: border_char(m).into(), style: bstyle };
                    }
                }
            }
        }
        grid.into_iter().map(|cells| Line { cells, wrapped: false, ..Default::default() }).collect()
    }

    /// The pane a key chooses (window_panes_key_pane): 0-9 then a-z, by pane index.
    fn key_pane(&self, srv: &Server, key: &str) -> Option<PaneId> {
        let mut chars = key.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else { return None };
        let index = match c {
            '0'..='9' => c as usize - '0' as usize,
            'a'..='z' => 10 + (c as usize - 'a' as usize),
            _ => return None,
        };
        let w = srv.windows.get(&self.source)?;
        let base = srv.opt_window_num(Some(self.source), "pane-base-index").max(0) as usize;
        index.checked_sub(base).and_then(|i| w.panes().get(i).copied())
    }

    fn run(&self, pane: PaneId, srv: &Server) -> ModeAction {
        match crate::server::input::fill_template(&self.template, &[format!("%{pane}")], srv.answer_shells()) {
            Ok(cmd) => ModeAction::Run(cmd),
            Err(e) => ModeAction::Error(e),
        }
    }

    pub fn key(&mut self, name: &str, srv: &Server) -> ModeAction {
        if name == "Escape" || name == "q" {
            return ModeAction::Exit;
        }
        if self.ignore_keys {
            return ModeAction::None;
        }
        match self.key_pane(srv, name) {
            Some(p) => self.run(p, srv),
            None => ModeAction::Exit,
        }
    }

    pub fn mouse(&mut self, key: &str, x: u16, y: u16, srv: &Server, w: u16, h: u16) -> ModeAction {
        if self.ignore_keys || key != "MouseDown1Pane" {
            return ModeAction::None;
        }
        let hit = self.areas(srv, w, h).into_iter().rev().find(|(_, ax, ay, aw, ah)| x >= *ax && x < ax + aw && y >= *ay && y < ay + ah);
        match hit {
            Some((p, ..)) if srv.panes.contains_key(&p) => self.run(p, srv),
            _ => ModeAction::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::server::pan::tests::{clients, kill, run};
    use crate::cells::Color;
    use crate::server::*;

    #[test]
    fn the_mode_pane_is_drawn_from_its_screen_before_the_zoom() {
        let (mut srv, _) = clients((100, 21), None);
        run(&mut srv, 1, &["new-session", "-d", "-s", "s", "-x", "100", "-y", "20"]).unwrap();
        let sid = *srv.sessions.keys().next().unwrap();
        srv.attach_client(1, sid);
        let pane = srv.client_active_pane(1).unwrap();
        let g = srv.panes[&pane].generation;
        let text: String = (1..=60).map(|i| format!("row{i:02} abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijklmnopqrstuvwxyz\r\n")).collect();
        srv.pane_data(pane, g, format!("{text}TOP").as_bytes());
        run(&mut srv, 1, &["split-window", "-h", "-d"]).unwrap();
        run(&mut srv, 1, &["display-panes", "-d", "0"]).unwrap();
        // the pane is zoomed to 100 columns, but shows its 50 column lines
        assert_eq!(srv.panes[&pane].size.0, 100);
        let f = srv.compose(1).unwrap().frame;
        let row = |y: u16| -> String { f.row(y).iter().map(|c| c.text.as_str()).collect() };
        assert!(row(1).starts_with("row55 abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH"), "{}", row(1));
        assert!(row(2).starts_with("IJKLMNOPQRSTUVWXYZ0123456789abcdefghijklmnopqrstuv"), "{}", row(2));
        kill(&mut srv);
    }

    const COPY: &str = "#{pane_mode}:#{scroll_position}:#{copy_cursor_x}:#{copy_cursor_y}:#{selection_present}:#{selection_start_x}:#{selection_start_y}:#{selection_end_x}:#{selection_end_y}";

    /// Two panes side by side, the left one in copy mode, scrolled with a selection.
    fn split_in_copy_mode() -> (Server, PaneId, PaneId) {
        split_then_copy_mode(false)
    }

    /// With `zoom` the window is zoomed on the left pane before it enters copy mode.
    fn split_then_copy_mode(zoom: bool) -> (Server, PaneId, PaneId) {
        let (mut srv, _) = clients((100, 21), None);
        run(&mut srv, 1, &["new-session", "-d", "-s", "s", "-x", "100", "-y", "20"]).unwrap();
        let sid = *srv.sessions.keys().next().unwrap();
        srv.attach_client(1, sid);
        let left = srv.client_active_pane(1).unwrap();
        run(&mut srv, 1, &["split-window", "-h", "-d"]).unwrap();
        let wid = srv.client_window(1).unwrap();
        let right = srv.windows[&wid].panes()[1];
        for (pane, name) in [(left, "left"), (right, "right")] {
            let g = srv.panes[&pane].generation;
            let text: String = (1..=80).map(|i| format!("{name}{i:02} abcdefghij\r\n")).collect();
            srv.pane_data(pane, g, text.as_bytes());
        }
        let target = format!("%{left}");
        if zoom {
            run(&mut srv, 1, &["resize-pane", "-Z", "-t", &target]).unwrap();
        }
        run(&mut srv, 1, &["copy-mode", "-t", &target]).unwrap();
        for command in ["page-up", "begin-selection", "cursor-up"] {
            run(&mut srv, 1, &["send-keys", "-t", &target, "-X", command]).unwrap();
        }
        (srv, left, right)
    }

    fn state(srv: &Server, pane: PaneId) -> String {
        srv.expand_for_pane(pane, COPY)
    }

    /// The first row drawn, and whether the left pane's first columns (clear of the pane
    /// number) show a selection.
    fn drawn(srv: &Server) -> (String, bool) {
        let f = srv.compose(1).unwrap().frame;
        let selected = (0..20).any(|y| f.row(y)[..10].iter().any(|c| c.style.bg != Color::Default));
        (f.row(0).iter().map(|c| c.text.as_str()).collect(), selected)
    }

    #[test]
    fn copy_mode_is_shown_and_keeps_its_position_and_selection_under_panes_mode() {
        // zoomed by the mode, -Z, and in a window zoomed already; left by q, a chosen
        // pane and the time running out, in the copy mode pane and the other one
        for (flags, zoom) in [("-d0", false), ("-Zd0", false), ("-d0", true)] {
            for (other, leave) in [(false, "q"), (false, "0"), (false, "time"), (true, "q")] {
                // (selecting the other pane would unzoom, and so does choosing a pane,
                // after which copy mode takes the smaller size)
                if zoom && (other || leave == "0") {
                    continue;
                }
                let case = format!("{flags} zoomed={zoom} other={other} {leave}");
                let (mut srv, left, right) = split_then_copy_mode(zoom);
                let before = state(&srv, left);
                assert!(before.starts_with("copy-mode:") && before.contains(":1:"), "{before}");
                let (top, selected) = drawn(&srv);
                assert!(top.starts_with("left") && !top.starts_with("left62") && selected, "{top}");
                let pane = if other { right } else { left };
                let target = format!("%{pane}");
                run(&mut srv, 1, &["select-pane", "-t", &target]).unwrap();
                run(&mut srv, 1, &["display-panes", flags, "-t", &target]).unwrap();
                // (with -Z the screen is in the pane, and scaled: the next test)
                if flags == "-d0" {
                    let (first, selected) = drawn(&srv);
                    assert!(first.starts_with(&top[..17]), "{case}: {first}");
                    assert!(selected, "{case}");
                }
                if leave == "time" {
                    srv.exit_mode(pane);
                } else {
                    run(&mut srv, 1, &["send-keys", "-t", &target, leave]).unwrap();
                }
                assert_eq!(state(&srv, left), before, "{case}");
                kill(&mut srv);
            }
        }
    }

    #[test]
    fn a_scaled_drawing_of_another_pane_in_copy_mode_leaves_the_selection_out() {
        let (mut srv, left, right) = split_in_copy_mode();
        // -Z: the mode's screen is the right pane's 49 columns, the window 100
        let target = format!("%{right}");
        run(&mut srv, 1, &["select-pane", "-t", &target]).unwrap();
        run(&mut srv, 1, &["display-panes", "-Zd0", "-t", &target]).unwrap();
        let f = srv.compose(1).unwrap().frame;
        // the left pane's part of it: its copy mode round the cursor, not its terminal
        let rows: Vec<String> = (0..20).map(|y| f.row(y)[51..61].iter().map(|c| c.text.as_str()).collect()).collect();
        assert!(rows.iter().any(|r| r.contains("cdefghij")), "{rows:?}");
        let shown = |srv: &Server| {
            let Some(PaneMode::Panes(m)) = &srv.panes[&right].mode else { panic!("no panes mode") };
            m.render_rows(srv, 49, 20, 0..20)
        };
        let selected = |lines: &[crate::cells::Line]| lines.iter().any(|l| l.cells[..5].iter().any(|c| c.style.bg != Color::Default));
        assert!(!selected(&shown(&srv)));
        srv.exit_mode(right);
        // the mode's own pane is drawn from the copy taken at its full size, which has it
        let target = format!("%{left}");
        run(&mut srv, 1, &["select-pane", "-t", &target]).unwrap();
        run(&mut srv, 1, &["display-panes", "-Zd0", "-t", &target]).unwrap();
        let Some(PaneMode::Panes(m)) = &srv.panes[&left].mode else { panic!("no panes mode") };
        assert!(selected(&m.render_rows(&srv, 49, 20, 0..20)));
        kill(&mut srv);
    }

    #[test]
    fn panes_modes_that_show_each_other_end() {
        let (mut srv, left, right) = split_in_copy_mode();
        for pane in [left, right] {
            run(&mut srv, 1, &["display-panes", "-Zd0", "-t", &format!("%{pane}")]).unwrap();
        }
        srv.compose(1).unwrap();
        kill(&mut srv);
    }

    #[test]
    fn a_tree_or_switch_mode_zoomed_over_copy_mode_leaves_it_alone() {
        let (mut srv, left, _) = split_in_copy_mode();
        let before = state(&srv, left);
        let target = format!("%{left}");
        for command in [["choose-tree", "-Z"], ["switch-mode", "-Z"]] {
            run(&mut srv, 1, &[command[0], command[1], "-t", &target]).unwrap();
            assert_eq!(srv.panes[&left].size.0, 100);
            srv.exit_mode(left);
            assert_eq!(state(&srv, left), before, "{command:?}");
        }
        kill(&mut srv);
    }

    #[test]
    fn a_mode_under_another_takes_the_size_when_it_is_on_top_again() {
        let (mut srv, left, _) = split_in_copy_mode();
        let before = state(&srv, left);
        let width = srv.panes[&left].size.0.to_string();
        let target = format!("%{left}");
        // resized and back while copy mode is under: it never hears of it
        run(&mut srv, 1, &["display-panes", "-Zd0", "-t", &target]).unwrap();
        for x in ["30", &width] {
            run(&mut srv, 1, &["resize-pane", "-t", &target, "-x", x]).unwrap();
        }
        srv.exit_mode(left);
        assert_eq!(state(&srv, left), before);
        run(&mut srv, 1, &["display-panes", "-Zd0", "-t", &target]).unwrap();
        run(&mut srv, 1, &["resize-pane", "-t", &target, "-x", "30"]).unwrap();
        srv.exit_mode(left);
        let Some(PaneMode::Copy(cm)) = &srv.panes[&left].mode else { panic!("no copy mode") };
        assert_eq!(cm.render_with(&srv.copy_render_style(left, None)).0[0].cells.len(), 30);
        kill(&mut srv);
    }
}

#[cfg(test)]
mod border_map_tests {
    use super::*;

    #[test]
    fn a_border_map_keeps_only_the_rows_drawn_and_their_neighbours() {
        let mut bm = BorderMap::new(10, 1000, &(5..7));
        assert_eq!(bm.m.len(), 10 * 4);
        bm.vline(3, 0, 1000);
        bm.hline(0, 10, 6);
        bm.hline(0, 10, 500);
        assert_eq!((bm.get(3, 4), bm.get(3, 5), bm.get(3, 3), bm.get(0, 500)), (BORDER_U | BORDER_D, BORDER_U | BORDER_D, 0, 0));
        assert_eq!(bm.get(3, 6), BORDER_U | BORDER_D | BORDER_L | BORDER_R);
    }
}
