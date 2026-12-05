//! Geometry of the ribbon that joins a removed block (left) to its replacement (right).
//!
//! A change chunk is `left_len` rows tall on the left edge of the gutter and
//! `right_len` rows tall on the right edge; both start on the same row, so the
//! top edge is flat and the bottom edge is an S-curve between the two heights.
//! Rows are separate list items, so each one paints only its own horizontal slice.

use revu_core::Funnel;

/// Width of the gutter the ribbon crosses, in pixels.
pub const GUTTER: f32 = 56.0;

/// Horizontal samples per slice; the curve is drawn as a polyline through them.
pub const SAMPLES: usize = 16;

/// Smoothstep: an S-curve with horizontal tangents at both ends, so the ribbon
/// leaves each block flush instead of at an angle.
fn s_curve(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// The ribbon's bottom edge within this row, sampled left to right, as a depth
/// below the row's top in `0..=row_h`. `None` when the ribbon doesn't touch this row.
pub fn bottom_edge(f: Funnel, row_h: f32) -> Option<Vec<f32>> {
    let top = f.row as f32 * row_h;
    let bottom = top + row_h;
    let (left, right) = (f.left_len as f32 * row_h, f.right_len as f32 * row_h);
    let ys: Vec<f32> = (0..=SAMPLES)
        .map(|i| {
            let t = i as f32 / SAMPLES as f32;
            (left + (right - left) * s_curve(t)).clamp(top, bottom) - top
        })
        .collect();
    ys.iter().any(|&y| y > 0.01).then_some(ys)
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: f32 = 20.0;

    fn funnel(row: usize, left_len: usize, right_len: usize) -> Funnel {
        Funnel { row, left_len, right_len }
    }

    #[test]
    fn equal_heights_fill_every_row_completely() {
        // 2 removed lines replaced by 2 added: a plain rectangle across the gutter.
        for row in 0..2 {
            let ys = bottom_edge(funnel(row, 2, 2), H).unwrap();
            assert!(ys.iter().all(|&y| (y - H).abs() < 0.001), "row {row}: {ys:?}");
        }
        assert!(bottom_edge(funnel(2, 2, 2), H).is_none(), "nothing below the chunk");
    }

    #[test]
    fn pure_addition_fans_out_of_a_point() {
        let ys = bottom_edge(funnel(0, 0, 3), H).unwrap();
        assert!(ys[0] < 0.01, "starts as a point at the left edge");
        assert!(ys.windows(2).all(|w| w[1] >= w[0]), "only widens going right");
        assert!((ys[SAMPLES] - H).abs() < 0.001, "first row is full by the right edge");
        // And the ribbon keeps widening through later rows.
        assert!(bottom_edge(funnel(2, 0, 3), H).unwrap()[SAMPLES] > 0.99 * H);
    }

    #[test]
    fn pure_removal_narrows_to_a_point() {
        let ys = bottom_edge(funnel(0, 2, 0), H).unwrap();
        assert!((ys[0] - H).abs() < 0.001, "full height where it leaves the left block");
        assert!(ys[SAMPLES] < 0.01, "gone by the right edge");
        assert!(ys.windows(2).all(|w| w[1] <= w[0]), "only narrows going right");
    }

    #[test]
    fn rows_join_without_a_gap_at_their_boundary() {
        // 1 removed line becomes 3: where the first row's curve leaves the bottom
        // of its row, the second row's must be entering from the top.
        let (a, b) = (bottom_edge(funnel(0, 1, 3), H).unwrap(), bottom_edge(funnel(1, 1, 3), H).unwrap());
        assert!(a.iter().all(|&y| (y - H).abs() < 0.001), "row 0 is full: the left block is 1 row, the right 3");
        assert!(b[0] < 0.01 && b[SAMPLES] >= H - 0.001, "row 1 opens from a point to full height");
    }
}
