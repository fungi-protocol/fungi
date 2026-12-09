//! Continuous piecewise linear curves.

use std::ops::{Mul, Neg};

/// A point `(x, y)` on a curve.
///
/// Derived [`Ord`] compares `x` and then `y` lexicographically to give
/// [`PiecewiseLinearCurve`] a canonical ordering; it has no geometric meaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Point<X, Y> {
    pub(crate) x: X,
    pub(crate) y: Y,
}

/// A directed line segment from `start` to `end` (`start.x < end.x` when yielded by
/// `lines`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Line<X, Y> {
    pub(crate) start: Point<X, Y>,
    pub(crate) end: Point<X, Y>,
}

/// An ordered coordinate type with exact distances and overflow-free distance products for
/// slope comparisons.
pub(crate) trait Coordinate: Ord + Copy {
    /// Non-negative distance between two coordinates (for example, `u64` for `i64`),
    /// convertible without loss into [`Self::Product`].
    type Distance: Into<Self::Product>;

    /// Type wide enough to multiply any two `Distance` values (including cross-axis
    /// `Y::Distance * X::Distance` when axes share `Product`) without overflow.
    type Product: Eq + Mul<Output = Self::Product>;

    /// Returns `|self - other|` without overflow.
    fn distance(self, other: Self) -> Self::Distance;
}

impl Coordinate for i64 {
    type Distance = u64;
    type Product = u128;

    fn distance(self, other: Self) -> u64 {
        self.abs_diff(other)
    }
}

/// A continuous piecewise linear curve with breakpoint coordinates in `(X, Y)`, stored in
/// canonical form.
///
/// Between consecutive breakpoints the curve interpolates linearly along a [`Line`]. Before
/// the first breakpoint it is constant at the first breakpoint's `y`, and after the last
/// breakpoint it is constant at the last breakpoint's `y`. When there are no breakpoints,
/// the curve is `Y::default()` everywhere.
///
/// [`PiecewiseLinearCurve::new`] canonicalizes the breakpoint list so that every
/// representable function has a unique representation:
///
/// - Breakpoints have strictly ascending `x` coordinates.
/// - No three consecutive breakpoints are collinear.
/// - Neither the first two nor the last two breakpoints have equal `y` coordinates, since
///   the curve is already constant beyond its endpoints.
/// - A nonzero constant function `f(x) = c` has the single breakpoint `(X::default(), c)`.
/// - The constant zero function `f(x) = Y::default()` has no breakpoints.
///
/// Because the representation is unique, derived [`Eq`] tests whether two curves represent
/// the same function. Derived [`Ord`] compares breakpoint lists lexicographically; it does
/// not reflect pointwise dominance, and is used only to give collections such as formal
/// sums a canonical term order.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PiecewiseLinearCurve<X, Y> {
    breakpoints: Vec<Point<X, Y>>,
}

impl<X: Coordinate + Default, Y: Coordinate<Product = X::Product> + Default>
    PiecewiseLinearCurve<X, Y>
{
    /// Constructs the canonical curve through `breakpoints`, given as `(x, y)` pairs.
    ///
    /// Returns `None` if the breakpoints' `x` coordinates are not distinct and strictly
    /// ascending.
    ///
    /// Breakpoints that have no effect on the slope are omitted and a nonzero constant's
    /// breakpoint is placed at `X::default()`, canonicalizing the representation.
    pub(crate) fn new(breakpoints: impl IntoIterator<Item = (X, Y)>) -> Option<Self> {
        let breakpoints: Vec<_> = breakpoints
            .into_iter()
            .map(|(x, y)| Point { x, y })
            .collect();

        if breakpoints.windows(2).any(|pair| pair[0].x >= pair[1].x) {
            return None;
        }

        // Normalize the representation by removing redundant midpoints.
        let mut kept: Vec<Point<X, Y>> = Vec::with_capacity(breakpoints.len());
        for point in breakpoints {
            // Popping at most once suffices: `before` and `point` have the same slope as
            // `before` and `middle`, so `point` cannot become collinear with an earlier
            // segment in `kept`.
            if let [.., before, middle] = kept[..]
                && on_one_line(before, middle, point)
            {
                kept.pop();
            }

            kept.push(point);
        }

        // Drop flat leading or trailing segments, which repeat the constant value already
        // held beyond the endpoints. Because collinear runs were already collapsed to at
        // most two points, removing at most one point from each end suffices; a two-point
        // constant collapses to a single point here.
        if let [.., before, last] = kept[..]
            && before.y == last.y
        {
            kept.pop();
        }
        if let [first, after, ..] = kept[..]
            && first.y == after.y
        {
            kept.remove(0);
        }

        // A single breakpoint defines a constant curve, so its `x` coordinate does not
        // affect its value: represent `Y::default()` with `[]` and other constants at
        // `X::default()`.
        if let [only] = kept[..]
            && only.y == Y::default()
        {
            kept.clear();
        }

        if let [only] = &mut kept[..] {
            only.x = X::default();
        }

        Some(PiecewiseLinearCurve { breakpoints: kept })
    }

    /// Returns the canonical breakpoints in strictly ascending `x` order.
    pub(crate) fn breakpoints(&self) -> &[Point<X, Y>] {
        &self.breakpoints
    }

    /// Returns whether the curve is `Y::default()` everywhere.
    pub(crate) fn is_zero(&self) -> bool {
        self.breakpoints.is_empty()
    }

    /// Returns an iterator over the [`Line`] segments between consecutive breakpoints, in
    /// ascending `x` order.
    ///
    /// The unbounded constant rays before the first breakpoint and after the last
    /// breakpoint are not included; curves with fewer than two breakpoints yield no lines.
    pub(crate) fn lines(&self) -> impl Iterator<Item = Line<X, Y>> + '_ {
        self.breakpoints.windows(2).map(|pair| Line {
            start: pair[0],
            end: pair[1],
        })
    }
}

impl<X: Coordinate + Default, Y: Coordinate<Product = X::Product> + Default + Neg<Output = Y>>
    PiecewiseLinearCurve<X, Y>
{
    /// Returns the curve `-f(x)` with every `y` coordinate negated.
    ///
    /// The caller must ensure negating each breakpoint's `y` coordinate does not overflow
    /// (for `i64`, `y != i64::MIN`).
    pub(crate) fn negated(&self) -> Self {
        let breakpoints = self.breakpoints().iter().map(|point| (point.x, -point.y));

        PiecewiseLinearCurve::new(breakpoints)
            .expect("negating keeps the x coordinates in increasing order")
    }
}

/// Returns whether `middle` is collinear with `before` and `after`, assuming
/// `before.x < middle.x < after.x`.
///
/// Because [`Coordinate::distance`] is non-negative, comparing `y` orderings first ensures
/// both segments have the same slope direction (rising, flat, or falling) before
/// `same_ratio` compares their unsigned magnitudes `|Δy| / Δx`.
fn on_one_line<X: Coordinate, Y: Coordinate<Product = X::Product>>(
    before: Point<X, Y>,
    middle: Point<X, Y>,
    after: Point<X, Y>,
) -> bool {
    before.y.cmp(&middle.y) == middle.y.cmp(&after.y)
        && same_ratio(
            before.y.distance(middle.y).into(),
            before.x.distance(middle.x).into(),
            middle.y.distance(after.y).into(),
            middle.x.distance(after.x).into(),
        )
}

/// Returns whether `a / b == c / d` for nonzero `b` and `d`, assuming `a * d` and `c * b`
/// do not overflow `P`.
fn same_ratio<P: Eq + Mul<Output = P>>(a: P, b: P, c: P, d: P) -> bool {
    a * d == c * b
}

#[cfg(test)]
mod tests {
    use super::*;

    type Curve = PiecewiseLinearCurve<i64, i64>;

    fn point(x: i64, y: i64) -> Point<i64, i64> {
        Point { x, y }
    }

    mod unit {
        use super::*;

        #[test]
        fn empty_input_produces_zero_curve() {
            let zero = Curve::new([]).unwrap();

            assert!(zero.breakpoints().is_empty());
            assert_eq!(zero.lines().count(), 0);
            assert!(zero.is_zero());
        }

        #[test]
        fn is_zero_holds_iff_curve_is_identically_zero() {
            // All-zero breakpoints canonicalize to `[]`, so `is_zero` is still true.
            assert!(Curve::new([(1, 0), (4, 0)]).unwrap().is_zero());
            assert!(!Curve::new([(1, 3)]).unwrap().is_zero());
            assert!(!Curve::new([(1, 0), (4, 1)]).unwrap().is_zero());
        }

        #[test]
        fn negated_flips_y_signs_and_is_an_involution() {
            let bent = Curve::new([(0, 0), (2, 3), (5, -1)]).unwrap();
            let zero = Curve::new([]).unwrap();

            assert_eq!(
                bent.negated().breakpoints(),
                [point(0, 0), point(2, -3), point(5, 1)]
            );
            assert_eq!(bent.negated().negated(), bent);
            assert_eq!(
                Curve::new([(3, 2)]).unwrap().negated(),
                Curve::new([(0, -2)]).unwrap()
            );
            assert_eq!(zero.negated(), zero);
        }

        #[test]
        fn non_ascending_x_coordinates_return_none() {
            assert_eq!(Curve::new([(1, 0), (1, 5)]), None);
            assert_eq!(Curve::new([(2, 0), (1, 5)]), None);
        }

        #[test]
        fn lines_connect_consecutive_breakpoints() {
            let curve = Curve::new([(0, 0), (10, 4), (15, -2)]).unwrap();

            assert_eq!(
                curve.breakpoints(),
                [point(0, 0), point(10, 4), point(15, -2)]
            );
            assert_eq!(
                curve.lines().collect::<Vec<_>>(),
                [
                    Line {
                        start: point(0, 0),
                        end: point(10, 4),
                    },
                    Line {
                        start: point(10, 4),
                        end: point(15, -2),
                    },
                ]
            );
            assert_eq!(Curve::new([(0, 5)]).unwrap().lines().count(), 0);
        }

        #[test]
        fn collinear_interior_breakpoints_are_removed() {
            let rising = Curve::new([(0, 0), (1, 10), (3, 30), (4, 25)]).unwrap();
            assert_eq!(
                rising.breakpoints(),
                [point(0, 0), point(3, 30), point(4, 25)]
            );

            // An interior flat run drops its midpoint `(5, 7)` but keeps both corners.
            let flat_interior = Curve::new([(0, 0), (1, 7), (5, 7), (6, 7), (8, 0)]).unwrap();
            assert_eq!(
                flat_interior.breakpoints(),
                [point(0, 0), point(1, 7), point(6, 7), point(8, 0)]
            );

            // Multiple consecutive collinear midpoints on `2x + 3y = 0` collapse to the
            // two outer endpoints in one pass.
            let falling = Curve::new([(-6, 4), (-3, 2), (0, 0), (3, -2)]).unwrap();
            assert_eq!(falling.breakpoints(), [point(-6, 4), point(3, -2)]);
        }

        /// A flat leading or trailing segment drops its outer endpoint, keeping the
        /// interior corner where the slope changes.
        #[test]
        fn flat_leading_and_trailing_segments_are_removed() {
            let rising_then_flat = Curve::new([(0, 0), (2, 4), (5, 4)]).unwrap();
            assert_eq!(rising_then_flat.breakpoints(), [point(0, 0), point(2, 4)]);

            let flat_then_falling = Curve::new([(0, 4), (2, 4), (5, 1)]).unwrap();
            assert_eq!(flat_then_falling.breakpoints(), [point(2, 4), point(5, 1)]);

            let flat_at_both_ends = Curve::new([(0, 4), (2, 4), (3, 6), (9, 6)]).unwrap();
            assert_eq!(flat_at_both_ends.breakpoints(), [point(2, 4), point(3, 6)]);
        }

        #[test]
        fn constant_curves_canonicalize_to_default_x_or_empty() {
            assert_eq!(
                Curve::new([(0, 5), (3, 5)]).unwrap().breakpoints(),
                [point(0, 5)]
            );
            assert_eq!(Curve::new([(3, -5)]).unwrap().breakpoints(), [point(0, -5)]);
            assert_eq!(Curve::new([(2, 5), (7, 5)]), Curve::new([(-4, 5)]));

            for zero in [
                Curve::new([(4, 0)]),
                Curve::new([(0, 0), (3, 0)]),
                Curve::new([(-1, 0), (0, 0), (1, 0)]),
            ] {
                assert_eq!(zero, Curve::new([]));
            }
        }

        #[test]
        fn non_collinear_breakpoints_are_preserved() {
            for breakpoints in [
                // Same slope direction, different integer slopes (10 vs 20).
                &[(0, 0), (1, 10), (2, 30)][..],
                // Distinct fractional slopes (1/2 vs 1/3) that both truncate to 0 in
                // integer division.
                &[(0, 0), (2, 1), (5, 2)],
                // Equal |Δy| / Δx magnitude (1), opposite slope directions (+1 vs -1).
                &[(0, 0), (1, 1), (2, 0)],
                // Interior flat segment at y = 1: both corners must be kept.
                &[(0, 0), (1, 1), (2, 1), (3, 0)],
                // Interior flat segment at y = 0: must not collapse like a constant zero
                // curve.
                &[(0, 1), (1, 0), (2, 0), (3, 1)],
                // Slopes 1 vs (2^63 - 2) / (2^63 - 1): equal in f64, distinct in u128.
                &[(i64::MIN, i64::MIN), (0, 0), (i64::MAX, i64::MAX - 1)],
            ] {
                let curve = Curve::new(breakpoints.iter().copied()).unwrap();
                let kept: Vec<_> = curve.breakpoints().iter().map(|p| (p.x, p.y)).collect();

                assert_eq!(kept, breakpoints);
            }
        }

        /// All three points lie on `y = -x - 1` (since `i64::MIN + i64::MAX == -1`),
        /// exercising `abs_diff` across the full `i64` range and `u128` cross-products
        /// (`2^63 * (2^63 - 1)`) that exceed `u64::MAX`.
        #[test]
        fn collinear_points_at_i64_bounds_do_not_overflow() {
            let line = Curve::new([(i64::MIN, i64::MAX), (0, -1), (i64::MAX, i64::MIN)]).unwrap();

            assert_eq!(
                line.breakpoints(),
                [point(i64::MIN, i64::MAX), point(i64::MAX, i64::MIN)]
            );
        }

        #[test]
        fn same_ratio_compares_exact_u128_cross_products() {
            let max = u128::from(u64::MAX);

            assert!(same_ratio(0u128, 3, 0, 7));
            assert!(same_ratio(2u128, 4, 1, 2));
            assert!(same_ratio(6u128, 4, 9, 6));
            assert!(same_ratio(max, max - 1, max, max - 1));

            assert!(!same_ratio(0u128, 3, 1, 7));
            assert!(!same_ratio(1u128, 2, 2, 5));
            assert!(!same_ratio(2u128, 5, 1, 2));
            assert!(!same_ratio(3u128, 2, 2, 1));
            // `(max)(max - 2) = (max - 1)^2 - 1`: products near u64::MAX^2 differing by 1.
            assert!(!same_ratio(max, max - 1, max - 1, max - 2));
        }
    }

    mod property {
        use proptest::prelude::*;

        use super::*;

        /// Generates strictly ascending breakpoints with small `x` steps (`1..4`) and a
        /// narrow `y` range (`-3..4`), so generated inputs frequently contain collinear
        /// triples, flat segments, and zero constants.
        fn breakpoints() -> impl Strategy<Value = Vec<(i64, i64)>> {
            (-20..20i64, prop::collection::vec((1..4i64, -3..4i64), 0..8)).prop_map(
                |(start, points)| {
                    let mut x = start;
                    points
                        .into_iter()
                        .map(|(gap, y)| {
                            x += gap;
                            (x, y)
                        })
                        .collect()
                },
            )
        }

        /// Evaluates the uncanonicalized piecewise linear curve through `breakpoints` at
        /// `x` as an exact rational `(numerator, denominator)` with `denominator > 0`.
        fn value_at(breakpoints: &[(i64, i64)], x: i64) -> (i128, i128) {
            let points: Vec<(i128, i128)> = breakpoints
                .iter()
                .map(|&(x, y)| (x.into(), y.into()))
                .collect();
            let x = i128::from(x);

            match points.iter().position(|&(at, _)| x <= at) {
                // After the last breakpoint, or 0 when `breakpoints` is empty.
                None => (points.last().map_or(0, |&(_, y)| y), 1),
                // At or before the first breakpoint.
                Some(0) => (points[0].1, 1),
                // Linearly interpolate between `(x0, y0)` and `(x1, y1)`:
                // `(y0 * (x1 - x) + y1 * (x - x0)) / (x1 - x0)`.
                Some(after) => {
                    let ((x0, y0), (x1, y1)) = (points[after - 1], points[after]);
                    (y0 * (x1 - x) + y1 * (x - x0), x1 - x0)
                }
            }
        }

        proptest! {
            /// Canonicalization preserves the exact rational curve value at every integer
            /// `x` across the generated breakpoint range (`-19..=40`) and both constant
            /// tails (`-25..60`).
            #[test]
            fn canonicalization_preserves_values(breakpoints in breakpoints()) {
                let curve = Curve::new(breakpoints.iter().copied()).unwrap();
                let kept: Vec<_> = curve.breakpoints().iter().map(|p| (p.x, p.y)).collect();

                for x in -25..60 {
                    let ((raw_num, raw_den), (canon_num, canon_den)) =
                        (value_at(&breakpoints, x), value_at(&kept, x));
                    prop_assert_eq!(raw_num * canon_den, canon_num * raw_den, "at {}", x);
                }
            }

            /// Every canonicalized curve satisfies the structural invariants: no three
            /// consecutive breakpoints are collinear, neither the first nor the last
            /// segment is flat, and a single breakpoint is nonzero and placed at `x = 0`.
            #[test]
            fn canonical_curves_satisfy_minimality_invariants(breakpoints in breakpoints()) {
                let curve = Curve::new(breakpoints).unwrap();
                let points = curve.breakpoints();

                for triple in points.windows(3) {
                    prop_assert!(!on_one_line(triple[0], triple[1], triple[2]));
                }
                if let [first, second, ..] = points {
                    prop_assert_ne!(first.y, second.y);
                }
                if let [.., before, last] = points {
                    prop_assert_ne!(before.y, last.y);
                }
                if let [only] = points {
                    prop_assert_ne!(only.y, 0);
                    prop_assert_eq!(only.x, 0);
                }
            }

            #[test]
            fn canonicalization_is_idempotent(breakpoints in breakpoints()) {
                let curve = Curve::new(breakpoints).unwrap();
                let again = Curve::new(curve.breakpoints().iter().map(|p| (p.x, p.y))).unwrap();

                prop_assert_eq!(again, curve);
            }
        }
    }
}
