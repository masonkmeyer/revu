//! Geometry of the ribbon joining a removed block to its replacement.
//!
//! Every row draws the same cubic, translated into row coordinates and clipped
//! during painting. Clamping curve samples per row changes its slope at the seams.

use revu_core::Funnel;

/// Width of the gutter the ribbon crosses, in pixels.
pub const GUTTER: f32 = 56.0;

/// Bottom-edge Bézier points, left to right, relative to this row's top.
/// X is normalized to the gutter width; Y deliberately extends outside the row.
pub fn bottom_edge(f: Funnel, row_h: f32) -> Option<[(f32, f32); 4]> {
    if f.row >= f.left_len.max(f.right_len) {
        return None;
    }
    let top = f.row as f32 * row_h;
    let left = f.left_len as f32 * row_h - top;
    let right = f.right_len as f32 * row_h - top;
    Some([(0., left), (1. / 3., left), (2. / 3., right), (1., right)])
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: f32 = 20.;

    fn edge(row: usize, left_len: usize, right_len: usize) -> [(f32, f32); 4] {
        bottom_edge(Funnel { row, left_len, right_len }, H).unwrap()
    }

    fn at(points: [(f32, f32); 4], t: f32) -> (f32, f32) {
        let u = 1. - t;
        let weights = [u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t];
        points.into_iter().zip(weights).fold((0., 0.), |(x, y), ((px, py), w)| (x + px * w, y + py * w))
    }

    #[test]
    fn equal_heights_form_a_rectangle() {
        for row in 0..2 {
            assert!(edge(row, 2, 2).iter().all(|&(_, y)| y == (2 - row) as f32 * H));
        }
        assert!(bottom_edge(Funnel { row: 2, left_len: 2, right_len: 2 }, H).is_none());
    }

    #[test]
    fn additions_and_removals_have_horizontal_endpoint_tangents() {
        for (left, right) in [(0, 34), (34, 0), (1, 3), (3, 1)] {
            let points = edge(0, left, right);
            assert_eq!(points[0].1, left as f32 * H);
            assert_eq!(points[3].1, right as f32 * H);
            assert_eq!(points[0].1, points[1].1);
            assert_eq!(points[2].1, points[3].1);
            for i in 0..=100 {
                let t = i as f32 / 100.;
                let (x, y) = at(points, t);
                let expected = H * (left as f32 + (right as f32 - left as f32) * t * t * (3. - 2. * t));
                assert!((x - t).abs() < 0.00001);
                assert!((y - expected).abs() < 0.001);
            }
        }
    }

    #[test]
    fn tall_ribbons_use_the_same_unclamped_curve_in_every_row() {
        for (left, right) in [(0, 34), (34, 0), (2, 34), (34, 2)] {
            let global = edge(0, left, right);
            for row in 1..left.max(right) {
                let local = edge(row, left, right);
                for i in 0..=100 {
                    let t = i as f32 / 100.;
                    let (x, y) = at(local, t);
                    let (gx, gy) = at(global, t);
                    assert!((x - gx).abs() < 0.00001);
                    assert!((y + row as f32 * H - gy).abs() < 0.001, "row {row}, t={t}");
                }
            }
        }
    }
}
