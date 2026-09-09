/// Lightweight rectangle representation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// Creates a new rectangle.
    #[must_use]
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect { x, y, width, height }
    }

    /// Return the center of the rectangle multiplied by two.
    #[must_use]
    pub fn center_times_two(self) -> (i64, i64) {
        (i64::from(self.x) * 2 + i64::from(self.width), i64::from(self.y) * 2 + i64::from(self.height))
    }

    /// The top and left edges are inclusive, the bottom and right edges exclusive.
    #[must_use]
    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && x.abs_diff(self.x) < self.width && y >= self.y && y.abs_diff(self.y) < self.height
    }

    /// Shrinks a rectangle inward by a specified amount on all four sides.
    #[must_use]
    pub fn inset(self, amount: u32) -> Rect {
        let removed_width = amount.saturating_mul(2).min(self.width);
        let removed_height = amount.saturating_mul(2).min(self.height);
        Rect {
            x: self.x.saturating_add(i32::try_from(amount.min(self.width / 2)).unwrap()),
            y: self.y.saturating_add(i32::try_from(amount.min(self.height / 2)).unwrap()),
            width: self.width - removed_width,
            height: self.height - removed_height,
        }
    }
}

/// Cardinal directions on a 2d grid.
#[derive(Clone, Copy, Debug)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// Returns the index of the most natural rectangle in direction.
#[must_use]
pub fn directional_neighbor(source: Rect, candidates: &[Rect], direction: Direction) -> Option<usize> {
    let source_center = source.center_times_two();
    candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| {
            let center = candidate.center_times_two();
            match direction {
                Direction::Left => center.0 < source_center.0,
                Direction::Right => center.0 > source_center.0,
                Direction::Up => center.1 < source_center.1,
                Direction::Down => center.1 > source_center.1,
            }
        })
        .min_by_key(|(index, candidate)| neighbor_score(source, **candidate, direction, *index))
        .map(|(index, _)| index)
}

/// Ranks a candidate rectangle relative to a source rectangle and direction, with lower scores being better.
fn neighbor_score(source: Rect, candidate: Rect, direction: Direction, index: usize) -> (u8, i64, i64, i64, usize) {
    let sx1 = i64::from(source.x);
    let sy1 = i64::from(source.y);
    let sx2 = sx1 + i64::from(source.width);
    let sy2 = sy1 + i64::from(source.height);
    let cx1 = i64::from(candidate.x);
    let cy1 = i64::from(candidate.y);
    let cx2 = cx1 + i64::from(candidate.width);
    let cy2 = cy1 + i64::from(candidate.height);

    let (source_start, source_end, candidate_start, candidate_end, primary_gap) = match direction {
        Direction::Left => (sy1, sy2, cy1, cy2, (sx1 - cx2).max(0)),
        Direction::Right => (sy1, sy2, cy1, cy2, (cx1 - sx2).max(0)),
        Direction::Up => (sx1, sx2, cx1, cx2, (sy1 - cy2).max(0)),
        Direction::Down => (sx1, sx2, cx1, cx2, (cy1 - sy2).max(0)),
    };
    let overlap = interval_overlap(source_start, source_end, candidate_start, candidate_end);
    let perpendicular_gap = interval_gap(source_start, source_end, candidate_start, candidate_end);
    let source_center = source.center_times_two();
    let candidate_center = candidate.center_times_two();
    let dx = source_center.0 - candidate_center.0;
    let dy = source_center.1 - candidate_center.1;
    (u8::from(overlap == 0), primary_gap, perpendicular_gap, dx * dx + dy * dy, index)
}

/// Compute the size of the intersection of two intervals.
fn interval_overlap(a1: i64, a2: i64, b1: i64, b2: i64) -> i64 {
    (a2.min(b2) - a1.max(b1)).max(0)
}

/// Compute the size of the gap between two intervals.
fn interval_gap(a1: i64, a2: i64, b1: i64, b2: i64) -> i64 {
    (b1 - a2).max(a1 - b2).max(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbor_prefers_projection_overlap() {
        let source = Rect::new(0, 0, 100, 100);
        let candidates = [Rect::new(110, 150, 100, 100), Rect::new(300, 20, 40, 40)];
        assert_eq!(directional_neighbor(source, &candidates, Direction::Right), Some(1));
    }

    #[test]
    fn inset_saturates_tiny_rectangles() {
        assert_eq!(Rect::new(1, 2, 3, 2).inset(5), Rect::new(2, 3, 0, 0));
    }
}
