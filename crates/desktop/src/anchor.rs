//! Pure scroll anchoring for a bounded, laid-out saved conversation.
//! The caller supplies a unique visit scope and stable local saved-row IDs;
//! neither selection nor transport state belongs to this model.

use std::{collections::BTreeMap, num::NonZeroU64, sync::Arc};

/// Above the 50,000-row M0 measurement target; reject a larger input before
/// allocating an index. A paged renderer can pass its smaller layout window.
pub const MAX_ROWS: usize = 65_536;
const MAX_LOGICAL_PX: f64 = 1_000_000_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RowId(NonZeroU64);

impl RowId {
    pub fn new(value: u64) -> Option<Self> {
        NonZeroU64::new(value).map(Self)
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }
}

/// Per rendered visit, not a chat ID. Reusing a row number in another
/// profile, conversation or selection must not authorize old scroll state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisitId(NonZeroU64);

impl VisitId {
    pub fn new(value: u64) -> Option<Self> {
        NonZeroU64::new(value).map(Self)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Row {
    pub id: RowId,
    pub top: f64,
    pub height: f64,
}

impl Row {
    fn bottom(self) -> f64 {
        self.top + self.height
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutError {
    TooManyRows,
    InvalidGeometry,
    DuplicateRow,
}

pub struct Layout {
    visit: VisitId,
    rows: Arc<[Row]>,
    indexes: BTreeMap<RowId, usize>,
    content_height: f64,
}

#[derive(Clone)]
pub struct Anchor {
    visit: VisitId,
    before: Arc<[Row]>,
    index: usize,
    offset: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    Exact,
    Neighbor,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Restore {
    pub row: RowId,
    pub scroll_top: f64,
    /// Actual row-top relative to the new viewport, after all clipping.
    pub offset: f64,
    pub matched: Match,
}

fn position(value: f64) -> bool {
    (0.0..=MAX_LOGICAL_PX).contains(&value)
}

fn dimension(value: f64) -> bool {
    value > 0.0 && position(value)
}

fn intersects(row: Row, scroll_top: f64, height: f64) -> bool {
    row.top < scroll_top + height && row.bottom() > scroll_top
}

impl Layout {
    /// The supplied rows follow their visual order. Gaps are allowed;
    /// overlapping, repeated, non-finite or out-of-content rows are not.
    pub fn new(visit: VisitId, rows: Vec<Row>, content_height: f64) -> Result<Self, LayoutError> {
        if rows.len() > MAX_ROWS {
            return Err(LayoutError::TooManyRows);
        }
        if !position(content_height) {
            return Err(LayoutError::InvalidGeometry);
        }
        let mut indexes = BTreeMap::new();
        let mut previous_bottom = 0.0;
        for (index, row) in rows.iter().copied().enumerate() {
            if !position(row.top)
                || !dimension(row.height)
                || !row.bottom().is_finite()
                || row.bottom() <= row.top
                || row.top < previous_bottom
                || row.bottom() > content_height
            {
                return Err(LayoutError::InvalidGeometry);
            }
            if indexes.insert(row.id, index).is_some() {
                return Err(LayoutError::DuplicateRow);
            }
            previous_bottom = row.bottom();
        }
        Ok(Self {
            visit,
            rows: rows.into(),
            indexes,
            content_height,
        })
    }

    /// Capture only the explicitly selected, actually visible saved row.
    /// The offset can be negative when its top is clipped above the pane.
    pub fn capture(&self, row: RowId, scroll_top: f64, viewport_height: f64) -> Option<Anchor> {
        if !dimension(viewport_height)
            || !position(scroll_top)
            || scroll_top > self.max_scroll(viewport_height)
        {
            return None;
        }
        let index = *self.indexes.get(&row)?;
        let row = self.rows[index];
        if !intersects(row, scroll_top, viewport_height) {
            return None;
        }
        Some(Anchor {
            visit: self.visit,
            before: self.rows.clone(),
            index,
            offset: row.top - scroll_top,
        })
    }

    fn max_scroll(&self, viewport_height: f64) -> f64 {
        (self.content_height - viewport_height).max(0.0)
    }

    /// Keep the exact saved row whenever it survives. Otherwise find the
    /// nearest surviving old neighbor in visual order, with the successor
    /// winning a tie. Newly loaded rows are never implicit fallback anchors.
    pub fn restore(&self, anchor: &Anchor, viewport_height: f64) -> Option<Restore> {
        if self.visit != anchor.visit || !dimension(viewport_height) {
            return None;
        }
        let (row, matched) = if let Some(index) = self.indexes.get(&anchor.before[anchor.index].id)
        {
            (self.rows[*index], Match::Exact)
        } else {
            let row = anchor.surviving_neighbor(self)?;
            (row, Match::Neighbor)
        };
        // Keep a logical pixel of the row visible where possible. A
        // smaller row/pane retains the smaller extent instead.
        let visible = 1.0_f64.min(row.height).min(viewport_height);
        let offset = if anchor.offset <= -row.height {
            -(row.height - visible)
        } else if anchor.offset >= viewport_height {
            viewport_height - visible
        } else {
            anchor.offset
        };
        let scroll_top = (row.top - offset).clamp(0.0, self.max_scroll(viewport_height));
        if !intersects(row, scroll_top, viewport_height) {
            return None;
        }
        Some(Restore {
            row: row.id,
            scroll_top,
            offset: row.top - scroll_top,
            matched,
        })
    }
}

impl Anchor {
    fn surviving_neighbor(&self, after: &Layout) -> Option<Row> {
        let range = self.index.max(self.before.len() - self.index - 1);
        for distance in 1..=range {
            let successor = self.before.get(self.index + distance);
            let predecessor = self
                .index
                .checked_sub(distance)
                .map(|index| &self.before[index]);
            for candidate in [successor, predecessor].into_iter().flatten() {
                if let Some(index) = after.indexes.get(&candidate.id) {
                    return Some(after.rows[*index]);
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: u64, top: f64, height: f64) -> Row {
        Row {
            id: RowId::new(id).unwrap(),
            top,
            height,
        }
    }

    fn layout(visit: u64, rows: &[(u64, f64, f64)], content: f64) -> Layout {
        Layout::new(
            VisitId::new(visit).unwrap(),
            rows.iter()
                .map(|&(id, top, height)| row(id, top, height))
                .collect(),
            content,
        )
        .unwrap()
    }

    #[test]
    fn exact_row_preserves_clipped_offset_across_prepend_and_resize() {
        let before = layout(1, &[(1, 0., 20.), (2, 20., 60.), (3, 80., 50.)], 130.);
        let anchor = before.capture(RowId::new(2).unwrap(), 45., 40.).unwrap();
        let after = layout(
            1,
            &[(4, 0., 80.), (1, 80., 35.), (2, 115., 85.), (3, 200., 50.)],
            250.,
        );
        assert_eq!(
            after.restore(&anchor, 70.),
            Some(Restore {
                row: RowId::new(2).unwrap(),
                scroll_top: 140.,
                offset: -25.,
                matched: Match::Exact
            }),
        );
    }

    #[test]
    fn partial_pixel_is_kept_when_still_visible() {
        let before = layout(1, &[(1, 0., 20.), (2, 20., 60.)], 80.);
        let old = before.capture(RowId::new(1).unwrap(), 19.75, 30.).unwrap();
        let after = layout(1, &[(3, 0., 50.), (1, 50., 20.), (2, 70., 80.)], 150.);
        assert_eq!(after.restore(&old, 30.).unwrap().offset, -19.75);
    }

    #[test]
    fn shrink_clips_to_old_row_or_viewport_and_end_of_content() {
        let before = layout(1, &[(1, 0., 80.), (2, 80., 30.), (3, 110., 50.)], 160.);
        let after = layout(1, &[(1, 0., 12.), (2, 12., 22.), (3, 34., 30.)], 64.);
        for (row, scroll, viewport, new_viewport, expected_scroll, expected_offset) in [
            (1, 60., 60., 20., 11., -11.),
            (2, 40., 70., 15., 0., 12.),
            (3, 95., 55., 50., 14., 20.),
        ] {
            let id = RowId::new(row).unwrap();
            let captured = before.capture(id, scroll, viewport).unwrap();
            let result = after.restore(&captured, new_viewport).unwrap();
            assert_eq!(
                (result.row, result.scroll_top, result.offset),
                (id, expected_scroll, expected_offset)
            );
        }
    }

    #[test]
    fn removed_anchor_uses_old_neighbors_and_successor_wins_ties() {
        let before = layout(
            1,
            &[
                (8, 0., 15.),
                (2, 15., 30.),
                (7, 45., 20.),
                (9, 65., 45.),
                (3, 110., 30.),
            ],
            140.,
        );
        let anchor = before.capture(RowId::new(7).unwrap(), 52., 35.).unwrap();
        for (rows, expected) in [
            (vec![(100, 0., 10.), (2, 10., 20.), (9, 30., 35.)], 9),
            (vec![(100, 0., 10.), (8, 10., 20.), (9, 30., 35.)], 9),
            (vec![(100, 0., 10.), (8, 10., 20.), (3, 30., 35.)], 3),
            (vec![(100, 0., 10.), (2, 10., 20.), (3, 30., 35.)], 2),
        ] {
            let restored = layout(1, &rows, 105.).restore(&anchor, 32.).unwrap();
            assert_eq!(restored.row, RowId::new(expected).unwrap());
            assert_eq!(restored.matched, Match::Neighbor);
            assert_eq!(restored.offset, -7.);
        }
        assert!(
            layout(1, &[(100, 0., 80.)], 100.)
                .restore(&anchor, 32.)
                .is_none()
        );
        assert!(
            layout(2, &[(7, 0., 70.)], 100.)
                .restore(&anchor, 32.)
                .is_none()
        );
    }

    #[test]
    fn invalid_dimensions_unseen_rows_and_oversized_lists_fail_closed() {
        let before = layout(1, &[(1, 0., 20.), (2, 30., 20.)], 100.);
        let visit = VisitId::new(1).unwrap();
        let one = RowId::new(1).unwrap();
        assert!(before.capture(one, 20., 30.).is_none());
        for (top, height) in [(f64::NAN, 10.), (-1., 10.), (1., f64::INFINITY), (0., 0.)] {
            assert!(before.capture(one, top, height).is_none());
        }
        assert!(matches!(
            Layout::new(visit, vec![row(1, 0., 3.), row(1, 3., 2.)], 10.),
            Err(LayoutError::DuplicateRow)
        ));
        assert!(matches!(
            Layout::new(visit, vec![row(1, 0., 3.), row(2, 2., 2.)], 10.),
            Err(LayoutError::InvalidGeometry)
        ));
        assert!(matches!(
            Layout::new(visit, vec![row(1, 0., 1.); MAX_ROWS + 1], 10.),
            Err(LayoutError::TooManyRows)
        ));
        let anchor = before.capture(one, 0., 10.).unwrap();
        assert!(before.restore(&anchor, f64::NAN).is_none());
    }
}
