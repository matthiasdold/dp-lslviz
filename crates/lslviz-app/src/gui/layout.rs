//! The tile layout: a column grid (decision U1). Columns go left → right,
//! tiles top → bottom inside each column, and every column and tile has a
//! size as a fraction of its parent. That is exactly the `layout` section
//! of the workspace YAML (UI.md §5.3), so it stays readable when saved.
//!
//! Pure geometry: no egui widgets, testable without a window.

use eframe::egui::{Pos2, Rect, Vec2, pos2};

/// Tiles are referred to by a number that stays the same while they move.
pub type TileId = u32;

/// Where a tile goes, relative to an existing tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// A new column right of the target's column.
    Right(TileId),
    /// A new column left of the target's column.
    Left(TileId),
    /// In the target's column, below it.
    Below(TileId),
    /// In the target's column, above it.
    Above(TileId),
    /// A new column at the right edge.
    NewColumn,
}

impl Place {
    fn target(self) -> Option<TileId> {
        match self {
            Place::Right(t) | Place::Left(t) | Place::Below(t) | Place::Above(t) => Some(t),
            Place::NewColumn => None,
        }
    }
}

/// A draggable border between two columns, or between two tiles of one
/// column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Split {
    /// Between column `i` and `i + 1`.
    Columns(usize),
    /// In column `c`, between tile `i` and `i + 1`.
    Rows(usize, usize),
}

/// The smallest share a column or tile can be dragged down to.
const MIN_SHARE: f32 = 0.08;

struct Column {
    width: f32,
    tiles: Vec<TileId>,
    heights: Vec<f32>,
}

#[derive(Default)]
pub struct Grid {
    columns: Vec<Column>,
}

impl Grid {
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    pub fn contains(&self, id: TileId) -> bool {
        self.find(id).is_some()
    }

    /// The bottom tile of the rightmost column (where a new tile goes when
    /// none is selected).
    pub fn last(&self) -> Option<TileId> {
        self.columns.last().and_then(|c| c.tiles.last().copied())
    }

    /// (column, row) of a tile.
    fn find(&self, id: TileId) -> Option<(usize, usize)> {
        self.columns
            .iter()
            .enumerate()
            .find_map(|(c, col)| col.tiles.iter().position(|&t| t == id).map(|r| (c, r)))
    }

    /// Adds a tile. A target that isn't in the grid means [`Place::NewColumn`].
    /// The new tile takes half of the target's space.
    pub fn insert(&mut self, id: TileId, place: Place) {
        let found = place.target().and_then(|t| self.find(t));
        match (place, found) {
            (Place::Right(_) | Place::Left(_), Some((c, _))) => {
                let half = self.columns[c].width / 2.0;
                self.columns[c].width = half;
                let at = if matches!(place, Place::Right(_)) {
                    c + 1
                } else {
                    c
                };
                self.columns.insert(at, Column::single(id, half));
            }
            (Place::Below(_) | Place::Above(_), Some((c, r))) => {
                let col = &mut self.columns[c];
                let half = col.heights[r] / 2.0;
                col.heights[r] = half;
                let at = if matches!(place, Place::Below(_)) {
                    r + 1
                } else {
                    r
                };
                col.tiles.insert(at, id);
                col.heights.insert(at, half);
            }
            _ => {
                // New column at the right, as wide as the average column.
                let n = self.columns.len() as f32;
                for col in &mut self.columns {
                    col.width *= n / (n + 1.0);
                }
                self.columns.push(Column::single(id, 1.0 / (n + 1.0)));
            }
        }
    }

    /// The columns, left to right: width share, tiles top to bottom and
    /// their height shares (for saving the layout).
    pub fn columns(&self) -> impl Iterator<Item = (f32, &[TileId], &[f32])> {
        self.columns
            .iter()
            .map(|c| (c.width, c.tiles.as_slice(), c.heights.as_slice()))
    }

    /// A grid from saved columns `(width, tiles, heights)`. Shares that
    /// don't fit (wrong count, not positive) become equal; all are
    /// normalized, so a hand-edited file needn't add up to 1.
    pub fn from_columns(columns: Vec<(f32, Vec<TileId>, Vec<f32>)>) -> Grid {
        let valid = |v: f32| v.is_finite() && v > 0.0;
        let mut grid = Grid::default();
        for (width, tiles, heights) in columns {
            if tiles.is_empty() {
                continue;
            }
            let heights = if heights.len() == tiles.len() && heights.iter().all(|&h| valid(h)) {
                heights
            } else {
                vec![1.0; tiles.len()]
            };
            grid.columns.push(Column {
                width: if valid(width) { width } else { 1.0 },
                tiles,
                heights,
            });
        }
        normalize(grid.columns.iter_mut().map(|c| &mut c.width));
        for c in &mut grid.columns {
            normalize(c.heights.iter_mut());
        }
        grid
    }

    /// Removes a tile; its space goes to its neighbours. Returns whether it
    /// was there.
    pub fn remove(&mut self, id: TileId) -> bool {
        let Some((c, r)) = self.find(id) else {
            return false;
        };
        let col = &mut self.columns[c];
        col.tiles.remove(r);
        col.heights.remove(r);
        if col.tiles.is_empty() {
            self.columns.remove(c);
            normalize(self.columns.iter_mut().map(|c| &mut c.width));
        } else {
            normalize(col.heights.iter_mut());
        }
        true
    }

    /// Moves a tile (drag and drop). Dropping a tile next to itself does
    /// nothing.
    pub fn move_tile(&mut self, id: TileId, place: Place) {
        if place.target() == Some(id) || !self.contains(id) {
            return;
        }
        self.remove(id);
        self.insert(id, place);
    }

    /// The screen rectangle of every tile inside `area`, with `gap` points
    /// between neighbours.
    pub fn rects(&self, area: Rect, gap: f32) -> Vec<(TileId, Rect)> {
        let mut out = Vec::new();
        for (x, w, col) in self.column_spans(area, gap) {
            let free = area.height() - gap * (col.tiles.len() - 1) as f32;
            let mut y = area.top();
            for (&id, &h) in col.tiles.iter().zip(&col.heights) {
                let h = h * free;
                out.push((id, Rect::from_min_size(pos2(x, y), Vec2::new(w, h))));
                y += h + gap;
            }
        }
        out
    }

    /// The draggable borders and their screen rectangles (the gaps).
    pub fn splits(&self, area: Rect, gap: f32) -> Vec<(Split, Rect)> {
        let mut out = Vec::new();
        let spans = self.column_spans(area, gap);
        for (c, &(x, w, col)) in spans.iter().enumerate() {
            if c + 1 < spans.len() {
                let gap_rect = Rect::from_x_y_ranges(x + w..=x + w + gap, area.y_range());
                out.push((Split::Columns(c), gap_rect));
            }
            let free = area.height() - gap * (col.tiles.len() - 1) as f32;
            let mut y = area.top();
            for (r, &h) in col.heights.iter().enumerate().take(col.tiles.len() - 1) {
                y += h * free;
                out.push((
                    Split::Rows(c, r),
                    Rect::from_x_y_ranges(x..=x + w, y..=y + gap),
                ));
                y += gap;
            }
        }
        out
    }

    /// Moves a border by `delta` points (only the component across it
    /// counts). Neither side gets smaller than [`MIN_SHARE`].
    pub fn drag(&mut self, split: Split, delta: Vec2, area: Rect, gap: f32) {
        match split {
            Split::Columns(c) if c + 1 < self.columns.len() => {
                let free = area.width() - gap * (self.columns.len() - 1) as f32;
                let (a, b) = (self.columns[c].width, self.columns[c + 1].width);
                let d = shift(a, b, delta.x / free.max(1.0));
                self.columns[c].width += d;
                self.columns[c + 1].width -= d;
            }
            Split::Rows(c, r) if c < self.columns.len() && r + 1 < self.columns[c].tiles.len() => {
                let col = &mut self.columns[c];
                let free = area.height() - gap * (col.tiles.len() - 1) as f32;
                let d = shift(col.heights[r], col.heights[r + 1], delta.y / free.max(1.0));
                col.heights[r] += d;
                col.heights[r + 1] -= d;
            }
            _ => {}
        }
    }

    /// (left x, width, column) per column.
    fn column_spans(&self, area: Rect, gap: f32) -> Vec<(f32, f32, &Column)> {
        let free = area.width() - gap * self.columns.len().saturating_sub(1) as f32;
        let mut x = area.left();
        self.columns
            .iter()
            .map(|col| {
                let w = col.width * free;
                let span = (x, w, col);
                x += w + gap;
                span
            })
            .collect()
    }
}

impl Column {
    fn single(id: TileId, width: f32) -> Column {
        Column {
            width,
            tiles: vec![id],
            heights: vec![1.0],
        }
    }
}

/// How far a border between shares `a` and `b` may move by `d`.
fn shift(a: f32, b: f32, d: f32) -> f32 {
    d.clamp((MIN_SHARE - a).min(0.0), (b - MIN_SHARE).max(0.0))
}

/// Scales shares so they sum to 1.
fn normalize<'a>(shares: impl Iterator<Item = &'a mut f32>) {
    // `impl Iterator<Item = &mut f32>` accepts any iterator over the shares
    // (widths of columns, heights of tiles), so one function serves both.
    let shares: Vec<&mut f32> = shares.collect();
    let sum: f32 = shares.iter().map(|s| **s).sum();
    if sum > 0.0 {
        for s in shares {
            *s /= sum;
        }
    }
}

/// Where a tile dragged to `pos` would land, and the part of the screen to
/// highlight: the nearest edge of the tile under the pointer decides
/// left / right / above / below.
pub fn drop_target(rects: &[(TileId, Rect)], pos: Pos2) -> Option<(Place, Rect)> {
    let &(id, r) = rects.iter().find(|(_, r)| r.contains(pos))?;
    let fx = (pos.x - r.left()) / r.width().max(1.0);
    let fy = (pos.y - r.top()) / r.height().max(1.0);
    let edges = [
        (fx, Place::Left(id)),
        (1.0 - fx, Place::Right(id)),
        (fy, Place::Above(id)),
        (1.0 - fy, Place::Below(id)),
    ];
    let (_, place) = edges
        .into_iter()
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .expect("four edges");
    let c = r.center();
    let half = match place {
        Place::Left(_) => Rect::from_min_max(r.min, pos2(c.x, r.bottom())),
        Place::Right(_) => Rect::from_min_max(pos2(c.x, r.top()), r.max),
        Place::Above(_) => Rect::from_min_max(r.min, pos2(r.right(), c.y)),
        Place::Below(_) | Place::NewColumn => Rect::from_min_max(pos2(r.left(), c.y), r.max),
    };
    Some((place, half))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 600.0));

    fn sums_are_one(g: &Grid) {
        let w: f32 = g.columns.iter().map(|c| c.width).sum();
        assert!((w - 1.0).abs() < 1e-5, "widths sum {w}");
        for c in &g.columns {
            let h: f32 = c.heights.iter().sum();
            assert!((h - 1.0).abs() < 1e-5, "heights sum {h}");
            assert_eq!(c.tiles.len(), c.heights.len());
        }
    }

    #[test]
    fn insert_remove_keep_shares_consistent() {
        let mut g = Grid::default();
        g.insert(1, Place::NewColumn);
        g.insert(2, Place::Below(1));
        g.insert(3, Place::Right(1));
        g.insert(4, Place::NewColumn);
        sums_are_one(&g);
        assert_eq!(g.columns.len(), 3);
        assert_eq!(g.columns[0].tiles, [1, 2]);
        assert_eq!(g.columns[1].tiles, [3]);
        // Unknown target: new column.
        g.insert(5, Place::Below(99));
        assert_eq!(g.columns.len(), 4);
        assert!(g.remove(3));
        assert!(!g.remove(3));
        sums_are_one(&g);
        assert_eq!(g.columns.len(), 3, "empty column removed");
        assert!(g.remove(2));
        sums_are_one(&g);
    }

    #[test]
    fn rects_fill_the_area_without_overlap() {
        let mut g = Grid::default();
        g.insert(1, Place::NewColumn);
        g.insert(2, Place::Below(1));
        g.insert(3, Place::Right(2));
        let gap = 8.0;
        let rects = g.rects(AREA, gap);
        assert_eq!(rects.len(), 3);
        let area: f32 = rects.iter().map(|(_, r)| r.area()).sum();
        // Total minus one vertical gap (full height) and one horizontal
        // gap (in the first column).
        let first_w = rects[0].1.width();
        let expect = AREA.area() - gap * AREA.height() - gap * first_w;
        assert!((area - expect).abs() < 1.0, "{area} vs {expect}");
        for (i, (_, a)) in rects.iter().enumerate() {
            for (_, b) in &rects[i + 1..] {
                assert!(!a.shrink(0.1).intersects(b.shrink(0.1)), "{a:?} {b:?}");
            }
            assert!(AREA.expand(0.01).contains_rect(*a));
        }
    }

    #[test]
    fn dragging_a_split_is_limited() {
        let mut g = Grid::default();
        g.insert(1, Place::NewColumn);
        g.insert(2, Place::NewColumn);
        let splits = g.splits(AREA, 8.0);
        assert_eq!(splits.len(), 1);
        g.drag(Split::Columns(0), Vec2::new(10_000.0, 0.0), AREA, 8.0);
        sums_are_one(&g);
        assert!((g.columns[1].width - MIN_SHARE).abs() < 1e-5);
        g.insert(3, Place::Below(1));
        g.drag(Split::Rows(0, 0), Vec2::new(0.0, -10_000.0), AREA, 8.0);
        sums_are_one(&g);
        assert!((g.columns[0].heights[0] - MIN_SHARE).abs() < 1e-5);
    }

    #[test]
    fn move_and_drop_targets() {
        let mut g = Grid::default();
        g.insert(1, Place::NewColumn);
        g.insert(2, Place::Right(1));
        let rects = g.rects(AREA, 0.0);
        // Near the bottom edge of tile 2 → below it.
        let (place, _) = drop_target(&rects, pos2(750.0, 590.0)).unwrap();
        assert_eq!(place, Place::Below(2));
        let (place, half) = drop_target(&rects, pos2(10.0, 300.0)).unwrap();
        assert_eq!(place, Place::Left(1));
        assert!(half.width() < 260.0);
        g.move_tile(1, Place::Below(2));
        sums_are_one(&g);
        assert_eq!(g.columns.len(), 1);
        assert_eq!(g.columns[0].tiles, [2, 1]);
        g.move_tile(1, Place::Above(1)); // onto itself: nothing
        assert_eq!(g.columns[0].tiles, [2, 1]);
        assert_eq!(g.last(), Some(1));
        assert_eq!(Grid::default().last(), None);
    }
}
