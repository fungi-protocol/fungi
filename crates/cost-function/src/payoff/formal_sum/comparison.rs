//! Pointwise comparison, threshold-crossing search, and sorting for [`FormalSum`]s and
//! related [`Piecewise`] functions on `(i64, i64)` axes.
//!
//! Functions are evaluated only at breakpoints, never at arbitrary `x` coordinates:
//!
//! - At a breakpoint `x`, a [`FormalSum`] evaluates each term in units of `2^-16` sat
//!   rounded toward zero and sums the results into an `i128` [`Value`]. Rounding toward
//!   zero commutes with curve negation, and integer addition is independent of term
//!   order, so a sum's [`Value`] at `x` depends only on its terms.
//! - Between adjacent breakpoints, each function is treated as the exact line connecting
//!   its endpoint [`Value`]s. Where the difference of two functions changes sign across
//!   an interval, the crossing is solved exactly on the integer `x` axis (either at an
//!   integer coordinate or strictly between two adjacent integers).
//!
//! This module provides three operations:
//!
//! - [`compare_at`] compares two functions at `x` using only their own nearest
//!   breakpoints.
//! - [`first`] finds the smallest `x >= from` at which `compare_at(a, b, x)` is in a
//!   target set of orderings.
//! - [`sort_at`] stably sorts a slice of functions at `x`. Because pairwise [`compare_at`]
//!   interpolates each pair over that pair's own breakpoints, it is not transitive across
//!   three or more functions; [`sort_at`] restores transitivity by interpolating every
//!   item across a single interval bounded by the nearest breakpoints of the whole slice.
//!
//! Operations return `None` if a [`FormalSum`] falls outside `i64::MIN..=i64::MAX`
//! satoshis or a [`Value`] reaches `2^64` satoshis in magnitude.

use std::{
    cmp::Ordering,
    ops::Bound::{Excluded, Unbounded},
};

use super::FormalSum;
use crate::payoff::piecewise_linear::PiecewiseLinearCurve;

type Curve = PiecewiseLinearCurve<i64, i64>;

/// Fixed-point fractional precision of [`Value`]: `1` satoshi equals `2^16` units.
const UNIT_BITS: u32 = 16;

/// Exclusive upper bound on `|Value|` (`2^64` satoshis in `2^-16`-sat units), wide enough
/// to hold the difference between an `i64` satoshi amount and a [`FormalSum`] in
/// `i64::MIN..=i64::MAX` satoshis.
const LIMIT: u128 = 1 << (64 + UNIT_BITS);

/// A function's value at a breakpoint, in signed fixed-point units of `2^-16` sat.
///
/// `Value` exposes only comparisons (`Eq`, `Ord`) and checked subtraction, keeping the
/// fractional approximation internal to this module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Value(i128);

impl Value {
    /// Converts an exact integer satoshi count to [`Value`].
    pub(crate) fn sats(sats: i64) -> Self {
        Value(i128::from(sats) << UNIT_BITS)
    }

    /// Returns `self - other`, or `None` if the magnitude reaches `2^64` satoshis.
    pub(crate) fn checked_sub(self, other: Value) -> Option<Self> {
        Value::new(self.0 - other.0)
    }

    /// Wraps `units` if `|units| < LIMIT` (`2^64` satoshis).
    fn new(units: i128) -> Option<Self> {
        (units.unsigned_abs() < LIMIT).then_some(Value(units))
    }
}

/// A piecewise linear function on integer `x` coordinates that is linear between adjacent
/// breakpoints and constant before its first and after its last breakpoint (such as a
/// [`FormalSum`] or a constant minus a [`FormalSum`]).
pub(crate) trait Piecewise {
    /// Returns the greatest breakpoint `<= x`, if any.
    fn breakpoint_at_or_before(&self, x: i64) -> Option<i64>;

    /// Returns the least breakpoint `> x`, if any.
    fn breakpoint_after(&self, x: i64) -> Option<i64>;

    /// Evaluates the function at `x`, returning `None` if the value is out of range.
    ///
    /// Callers in this module invoke `value_at` only at breakpoints (of `self` or of
    /// another function being compared or sorted with `self`) or on constant tails where
    /// `self` has no breakpoints to one side of `x`.
    fn value_at(&self, x: i64) -> Option<Value>;
}

impl<P: Piecewise + ?Sized> Piecewise for &P {
    fn breakpoint_at_or_before(&self, x: i64) -> Option<i64> {
        P::breakpoint_at_or_before(self, x)
    }

    fn breakpoint_after(&self, x: i64) -> Option<i64> {
        P::breakpoint_after(self, x)
    }

    fn value_at(&self, x: i64) -> Option<Value> {
        P::value_at(self, x)
    }
}

impl Piecewise for FormalSum<i64, i64> {
    fn breakpoint_at_or_before(&self, x: i64) -> Option<i64> {
        self.breakpoints.range(..=x).next_back().map(|(&x, _)| x)
    }

    fn breakpoint_after(&self, x: i64) -> Option<i64> {
        self.breakpoints
            .range((Excluded(x), Unbounded))
            .next()
            .map(|(&x, _)| x)
    }

    /// Sums each term's value at `x` (rounded toward zero to `2^-16` sat), returning
    /// `None` if the total falls outside `i64::MIN..=i64::MAX` satoshis. Bounding sums to
    /// `i64` satoshis ensures that subtracting a sum from an `i64` constant fits in
    /// [`Value`].
    fn value_at(&self, x: i64) -> Option<Value> {
        // Each `units_at` result has magnitude `<= 2^63 * 2^16 = 2^79`, so `checked_add`
        // cannot overflow `i128` for fewer than `2^48` terms.
        let units = self
            .terms()
            .try_fold(0_i128, |total, curve| total.checked_add(units_at(curve, x)))?;

        let range = Value::sats(i64::MIN).0..=Value::sats(i64::MAX).0;
        range.contains(&units).then_some(Value(units))
    }
}

/// Evaluates `curve` at `x` in units of `2^-16` sat, rounded toward zero.
///
/// Rounding toward zero ensures `units_at(&curve.negated(), x) == -units_at(curve, x)`.
/// At `curve`'s own breakpoints and on its constant tails, the result is an exact
/// multiple of `2^16` units (a whole number of satoshis).
fn units_at(curve: &Curve, x: i64) -> i128 {
    let points = curve.breakpoints();
    let after = match points.binary_search_by_key(&x, |point| point.x) {
        Ok(at) => return Value::sats(points[at].y).0,
        Err(after) => after,
    };

    let Some(line) = after
        .checked_sub(1)
        .and_then(|before| curve.lines().nth(before))
    else {
        // `x` precedes the first breakpoint (`after == 0`), follows the last, or `points` is empty.
        let y = points
            .get(after)
            .or(points.last())
            .map_or(0, |point| point.y);

        return Value::sats(y).0;
    };

    // Interpolate `(y0 * (x1 - x) + y1 * (x - x0)) / (x1 - x0)`. Since `x0 < x < x1`,
    // `(x1 - x) + (x - x0) = x1 - x0 < 2^64` and `|y0|, |y1| <= 2^63`, so
    // `|numerator| <= 2^63 * (2^64 - 1) < 2^127`.
    let (x0, y0) = (i128::from(line.start.x), i128::from(line.start.y));
    let (x1, y1) = (i128::from(line.end.x), i128::from(line.end.y));
    let x = i128::from(x);

    let numerator = y0 * (x1 - x) + y1 * (x - x0);
    let run = x1 - x0;

    // Integer division truncates toward zero and `%` preserves the dividend's sign, so
    // `whole` and `fraction` have the same sign (or are zero). Since
    // `|numerator % run| < run < 2^64`, shifting the remainder left by `UNIT_BITS` (16)
    // fits in `i128`.
    let whole = numerator / run;
    let fraction = ((numerator % run) << UNIT_BITS) / run;

    (whole << UNIT_BITS) + fraction
}

/// Compares `a` and `b` at `x`, returning `None` if either function's value is out of
/// range.
///
/// A pairwise comparison may not be transitive since the comparison is not aware of the
/// breakpoints of curves other than the pair being compared. Use [`sort_at`] to order a
/// slice transitively.
pub(crate) fn compare_at(a: impl Piecewise, b: impl Piecewise, x: i64) -> Option<Ordering> {
    Some(Segment::of(&a, &b, x)?.ordering_at(x))
}

/// Finds the smallest `x >= from` at which `compare_at(a, b, x)` is in the set of
/// orderings selected by `target`, returning `(x, ordering)`. Returns `None` if no
/// `x >= from` is in that set or if an evaluated value is out of range.
///
/// When `target` is false at `from`, any returned `x` satisfies `x > from`, so `x - 1` is
/// the last coordinate from `from` onward before `target` holds.
pub(crate) fn first(
    a: impl Piecewise,
    b: impl Piecewise,
    from: i64,
    target: impl Fn(Ordering) -> bool,
) -> Option<(i64, Ordering)> {
    let mut x = from;
    let mut segment = Segment::of(&a, &b, x)?;

    let ordering = segment.ordering_at(x);
    if target(ordering) {
        return Some((x, ordering));
    }

    loop {
        if let Some(found) = segment.first_after(x, &target) {
            return Some(found);
        }

        // Without an `end` breakpoint, both functions are constant past `x` and `x` was
        // already checked.
        let (end, _) = segment.end?;

        assert!(end > x, "the next breakpoint is after x");
        x = end;
        segment = Segment::of(&a, &b, x)?;
    }
}

/// Stably sorts `items` in ascending order of their values at `x`. Ties at `x` are broken
/// by the value immediately after `x` (lower slope first); items equal on both preserve
/// their original relative order. Returns `None` without modifying `items` if any
/// evaluated value is out of range.
///
/// Let `start` be the greatest breakpoint `<= x` across all `items` and `end` be the least
/// breakpoint `> x` across all `items`. When both exist, every item is linear on
/// `[start, end]`, so `sort_at` evaluates every item at `start` and `end` and compares
/// those linear segments at `x` (and at `end` to break ties). Using a single shared
/// interval `[start, end]` defines a total preorder (weak ordering). When `start` or `end`
/// is absent, every item is constant at and immediately after `x`, so items are compared
/// directly by `value_at(x)`.
pub(crate) fn sort_at<P: Piecewise>(items: &mut [P], x: i64) -> Option<()> {
    let start = items
        .iter()
        .filter_map(|item| item.breakpoint_at_or_before(x))
        .max();
    let end = items
        .iter()
        .filter_map(|item| item.breakpoint_after(x))
        .min();

    let interval = start.zip(end);
    let ends = items
        .iter()
        .map(|item| match interval {
            Some((start, end)) => Some((item.value_at(start)?.0, Some(item.value_at(end)?.0))),
            None => Some((item.value_at(x)?.0, None)),
        })
        .collect::<Option<Vec<_>>>()?;

    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&i, &j| {
        let ((start_i, end_i), (start_j, end_j)) = (ends[i], ends[j]);

        match (interval, end_i.zip(end_j)) {
            (Some((start, end)), Some((end_i, end_j))) => {
                let (before, after) = (start_i - start_j, end_i - end_j);
                let segment = Segment::new((start, before), Some((end, after)));

                // When equal at `x` (`start <= x < end`), the sign of `end_i - end_j`
                // gives the relative order on `(x, end]`.
                segment.ordering_at(x).then(after.cmp(&0))
            }
            _ => start_i.cmp(&start_j),
        }
    });

    // Permute `items` in place so the element originally at `order[k]` moves to index `k`.
    let mut position: Vec<usize> = (0..items.len()).collect();
    let mut item_at = position.clone();
    for (k, &item) in order.iter().enumerate() {
        let from = position[item];
        let displaced = item_at[k];

        items.swap(k, from);
        item_at.swap(k, from);
        position[displaced] = from;
        position[item] = k;
    }

    Some(())
}

/// An interval on which two [`Piecewise`] functions `a` and `b` are both linear,
/// represented by endpoint pairs `(x, a(x) - b(x))` in `2^-16`-sat units.
#[derive(Clone, Copy, Debug)]
struct Segment {
    start: (i64, i128),
    /// `None` when neither function has a breakpoint after `start.0`, so `a - b` stays
    /// constant from `start.0` onward.
    end: Option<(i64, i128)>,
    /// Where `a` and `b` cross strictly between `start` and `end`, present when `a - b`
    /// has opposite nonzero signs at the two endpoints.
    crossing: Option<Crossing>,
}

/// Where two linear segments intersect relative to integer x coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Crossing {
    /// `At(x)` means the segments intersect at the integer coordinate `x`.
    At(i64),
    /// `Before(x)` means the segments intersect strictly between `x - 1` and `x`, so
    /// `x` is the first integer coordinate after the crossing.
    Before(i64),
}

impl Segment {
    /// Constructs the linear difference segment `a - b` containing `x`, bounded by the
    /// nearest breakpoints of `a` and `b`. Returns `None` if an endpoint value is out of
    /// range.
    fn of(a: &impl Piecewise, b: &impl Piecewise, x: i64) -> Option<Self> {
        let start = a
            .breakpoint_at_or_before(x)
            .max(b.breakpoint_at_or_before(x));
        let end = [a.breakpoint_after(x), b.breakpoint_after(x)]
            .into_iter()
            .flatten()
            .min();

        // Both `Value`s have magnitude `< 2^80` (`LIMIT`), so their `i128` difference
        // cannot overflow.
        let difference = |x| Some(a.value_at(x)?.0 - b.value_at(x)?.0);

        Some(match (start, end) {
            (Some(start), Some(end)) => {
                Segment::new((start, difference(start)?), Some((end, difference(end)?)))
            }

            // Neither function has a breakpoint `<= x`, so both are constant up to `end`.
            (None, Some(end)) => {
                let value = difference(end)?;
                Segment::new((x, value), Some((end, value)))
            }

            // Neither function has a breakpoint `> x`, so both are constant from `start`
            // (if any) onward.
            (start, None) => Segment::new((x, difference(start.unwrap_or(x))?), None),
        })
    }

    /// Constructs a segment from endpoint differences and solves for any interior sign
    /// change.
    fn new(start: (i64, i128), end: Option<(i64, i128)>) -> Self {
        Segment {
            start,
            end,
            crossing: end.and_then(|end| crossing(start, end)),
        }
    }

    /// Returns `a(x).cmp(&b(x))` on this segment.
    fn ordering_at(&self, x: i64) -> Ordering {
        let (start, start_value) = self.start;
        let Some((end, end_value)) = self.end else {
            return start_value.cmp(&0);
        };

        if x == start {
            return start_value.cmp(&0);
        }
        if x == end {
            return end_value.cmp(&0);
        }

        let (before, after) = (start_value.cmp(&0), end_value.cmp(&0));
        match self.crossing {
            // Without an interior sign change, at most one endpoint is zero and the
            // interior has the nonzero endpoint's sign (or zero if both are zero).
            None => before.then(after),

            Some(Crossing::At(zero)) => match x.cmp(&zero) {
                Ordering::Less => before,
                Ordering::Equal => Ordering::Equal,
                Ordering::Greater => after,
            },

            Some(Crossing::Before(first_after)) => {
                if x < first_after {
                    before
                } else {
                    after
                }
            }
        }
    }

    /// Finds the smallest integer `x` in `(after, end]` at which `self.ordering_at(x)`
    /// satisfies `target`.
    ///
    /// Because `a - b` is monotone linear on `[start, end]`, its sign on `(after, end]`
    /// can take new values only at `after + 1`, at or immediately after an interior
    /// crossing, and at `end` (which may itself be zero).
    fn first_after(
        &self,
        after: i64,
        target: impl Fn(Ordering) -> bool,
    ) -> Option<(i64, Ordering)> {
        let (end, _) = self.end?;

        let crossing = match self.crossing {
            None => [None, None],
            Some(Crossing::At(zero)) => [Some(zero), zero.checked_add(1)],
            Some(Crossing::Before(first_after)) => [Some(first_after), None],
        };

        let mut candidates: Vec<i64> = [after.checked_add(1), Some(end)]
            .into_iter()
            .chain(crossing)
            .flatten()
            .filter(|x| after < *x && *x <= end)
            .collect();
        candidates.sort_unstable();

        candidates
            .into_iter()
            .map(|x| (x, self.ordering_at(x)))
            .find(|(_, ordering)| target(*ordering))
    }
}

/// Solves for where the line through `(start, start_value)` and `(end, end_value)`
/// (`start < end`) crosses zero, returning `None` unless `start_value` and `end_value`
/// have opposite nonzero signs.
///
/// With `before = |start_value|` and `after = |end_value|`, the exact zero crossing is at
/// `start + span * before / (before + after)` where `span = end - start`. Since
/// `before, after < 2^81` and `span < 2^64`, `span * before` can reach `2^145` and
/// overflow `u128`. Splitting `span` into 32-bit halves `(high, low)` keeps each division
/// step within `u128`:
///
/// ```text
/// span * before = (high * before) * 2^32 + low * before
/// high * before = quotient * total + remainder
/// offset = quotient * 2^32 + (remainder * 2^32 + low * before) / total
/// ```
fn crossing((start, start_value): (i64, i128), (end, end_value): (i64, i128)) -> Option<Crossing> {
    let sign = start_value.cmp(&0);
    if sign == Ordering::Equal || end_value.cmp(&0) != sign.reverse() {
        return None;
    }

    let (before, after) = (start_value.unsigned_abs(), end_value.unsigned_abs());
    let total = before + after;

    let span = end.abs_diff(start);
    let (high, low) = (
        u128::from(span >> 32),
        u128::from(span & u64::from(u32::MAX)),
    );

    // `high < 2^32` and `before < 2^81`, so `high * before < 2^113`. Since
    // `remainder < total < 2^82`, `(remainder << 32) + low * before < 2^114 + 2^113 < 2^115`.
    let (quotient, remainder) = ((high * before) / total, (high * before) % total);
    let rest = (remainder << 32) + low * before;
    let (offset, remainder) = ((quotient << 32) + rest / total, rest % total);

    // Since `before > 0` and `after > 0`, `0 <= offset < span`, so `start <= x < end` and
    // `x + 1 <= end`.
    let x = start.wrapping_add_unsigned(u64::try_from(offset).expect("within the span"));

    Some(if remainder == 0 {
        Crossing::At(x)
    } else {
        Crossing::Before(x + 1)
    })
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering::{Equal, Greater, Less};

    use super::*;

    type Sum = FormalSum<i64, i64>;

    /// Constructs a curve starting at `(start, 0)` followed by `(dx, y)` steps where each
    /// `dx > 0` is added to the previous breakpoint's `x`.
    fn curve(start: i64, points: impl IntoIterator<Item = (i64, i64)>) -> Curve {
        let mut x = start;
        let breakpoints = std::iter::once((start, 0)).chain(points.into_iter().map(|(gap, y)| {
            x += gap;
            (x, y)
        }));

        Curve::new(breakpoints).expect("every gap is positive")
    }

    fn constant(y: i64) -> Curve {
        Curve::new([(0, y)]).expect("a single breakpoint")
    }

    fn line(start: (i64, i64), end: (i64, i64)) -> Curve {
        Curve::new([start, end]).expect("increasing x")
    }

    fn sum(curves: impl IntoIterator<Item = Curve>) -> Sum {
        curves.into_iter().collect()
    }

    fn pair(
        left: impl IntoIterator<Item = Curve>,
        right: impl IntoIterator<Item = Curve>,
    ) -> (Sum, Sum) {
        (sum(left), sum(right))
    }

    fn compare((a, b): &(Sum, Sum), x: i64) -> Option<Ordering> {
        compare_at(a, b, x)
    }

    fn swapped((a, b): &(Sum, Sum)) -> (Sum, Sum) {
        (b.clone(), a.clone())
    }

    fn first_below((a, b): &(Sum, Sum), from: i64) -> Option<i64> {
        first(a, b, from, |ordering| ordering == Less).map(|(x, _)| x)
    }

    /// Finds the first `x >= from` where the ordering differs from
    /// `before = compare(pair, from)`, returning `(x - 1, before, after)`.
    fn next_change(pair: &(Sum, Sum), from: i64) -> Option<(i64, Ordering, Ordering)> {
        let before = compare(pair, from)?;
        let (x, after) = first(&pair.0, &pair.1, from, |ordering| ordering != before)?;

        Some((x - 1, before, after))
    }

    mod unit {
        use super::*;

        /// `5` vs `x` on `[0, 100]`: equal at `x = 5`, strictly less starting at `x = 6`.
        #[test]
        fn equal_intercept_precedes_strict_crossing() {
            let costs = pair([constant(5)], [curve(0, [(100, 100)])]);

            assert_eq!(first_below(&costs, 0), Some(6));
            assert_eq!(compare(&costs, 6), Some(Less));
            assert_eq!(first_below(&costs, 6), Some(6));
            assert_eq!(compare(&costs, 5), Some(Equal));
        }

        /// Even when constructed at `(15, 7)`, a constant curve canonicalizes to `(0, 7)`
        /// and contributes no breakpoints to a `FormalSum`.
        #[test]
        fn constant_term_contributes_no_breakpoints() {
            let level = sum([Curve::new([(15, 7)]).expect("a single breakpoint")]);
            assert_eq!(level.breakpoint_at_or_before(i64::MAX), None);
            assert_eq!(level.breakpoint_after(i64::MIN), None);

            let costs = (sum([line((10, 2), (20, 12))]), level);
            assert_eq!(compare(&costs, 14), Some(Less));
            assert_eq!(compare(&costs, 15), Some(Equal));
            assert_eq!(compare(&costs, 16), Some(Greater));
        }

        /// `1 + (-x/2) + (-x/2)` has breakpoints only at `0` (`+1` sat) and `2` (`-1` sat),
        /// so linear interpolation between them crosses zero at `x = 1`.
        #[test]
        fn interpolated_sum_crosses_zero_between_breakpoints() {
            let half_down = line((0, 0), (2, -1));
            let costs = pair([constant(1), half_down.clone(), half_down], []);

            assert_eq!(compare(&costs, 0), Some(Greater));
            assert_eq!(compare(&costs, 1), Some(Equal));
            assert_eq!(compare(&costs, 2), Some(Less));
        }

        /// When `target` already holds at `from` (`x = 250`), `first` returns `from`
        /// immediately.
        #[test]
        fn first_returns_from_when_target_already_holds() {
            let costs = pair([constant(1)], [curve(0, [(1_000, 1_000)])]);

            assert_eq!(compare(&costs, 0), Some(Greater));
            assert_eq!(compare(&costs, 1), Some(Equal));
            assert_eq!(first_below(&costs, 0), Some(2));
            assert_eq!(first_below(&costs, 250), Some(250));
        }

        /// On `[0, 100]`, `left - right` goes from `+2` sats at `x = 0` to `-1` sat at
        /// `x = 100`, crossing zero at `200/3` (`Greater` at `66`, `Less` from `67`
        /// onward).
        #[test]
        fn large_nearly_parallel_curves_cross_at_exact_coordinate() {
            let base = 1 << 50;
            let costs = pair(
                [curve(-1, [(1, base), (100, base + 8)])],
                [curve(-1, [(1, base - 2), (100, base + 9)])],
            );

            assert_eq!(first_below(&costs, 0), Some(67));
            assert_eq!(compare(&costs, 66), Some(Greater));
            assert_eq!(compare(&costs, 67), Some(Less));
        }

        /// `50` vs `(99, 0) -> (100, 100) -> (200, 0)` stays `Greater` through `99`, drops to
        /// `Less` at `100`, and returns to `Greater` from `200` onward.
        #[test]
        fn breakpoints_prevent_interpolating_across_future_segments() {
            let costs = pair([constant(50)], [curve(99, [(1, 100), (100, 0)])]);

            assert_eq!(first_below(&costs, 0), Some(100));
            assert_eq!(next_change(&costs, 0), Some((99, Greater, Less)));
            assert_eq!(first_below(&costs, 200), None);
        }

        /// Queries starting before the first breakpoint (`from = -234 < 999`) advance across
        /// the constant prefix to locate the crossing on `[999, 1_000]`.
        #[test]
        fn first_advances_across_constant_prefix_to_step() {
            let step = curve(999, [(1, 10)]);

            let falling = pair([constant(5)], [step.clone()]);
            assert_eq!(first_below(&falling, -234), Some(1_000));
            assert_eq!(next_change(&falling, -234), Some((999, Greater, Less)));

            let rising = pair([constant(-5), step], []);
            assert_eq!(first_below(&rising, -234), Some(-234));
            assert_eq!(next_change(&rising, -234), Some((999, Less, Greater)));
        }

        #[test]
        fn collinear_midpoint_canonicalizes_to_identical_sum() {
            let costs = pair([curve(0, [(200, 2)])], [curve(0, [(100, 1), (100, 2)])]);

            assert_eq!(costs.0, costs.1);
            assert_eq!(next_change(&costs, -10), None);
        }

        /// `base` compares `1` against a ramp from `(100, 0)` to `(200, 100)`, crossing at
        /// `x = 101` (`Equal` at `101`, `Less` from `102`). `cancelling` adds
        /// `x/200 + x/300 + x/600` on the left and `6x/600` (`= x/100`) on the right.
        /// Pointwise those added terms are equal, but at breakpoint `x = 100` the left
        /// terms `1/2 + 1/3 + 1/6` sat truncate in `2^-16`-sat units to
        /// `32_768 + 21_845 + 10_922 = 65_535` (`1` unit short of `1` sat), shifting the
        /// crossing from `101` into `(100, 101)` (`Less` already at `101`).
        #[test]
        fn sub_unit_truncation_shifts_crossing_by_at_most_one_x() {
            let base = pair([constant(1)], [curve(100, [(100, 100)])]);
            for from in [-250, 0, 50, 102] {
                assert_eq!(first_below(&base, from), Some(102));
            }
            assert_eq!(compare(&base, 101), Some(Equal));

            let cancelling = pair(
                [
                    constant(1),
                    curve(0, [(200, 1), (400, 3)]),
                    curve(0, [(300, 1), (300, 2)]),
                    curve(0, [(600, 1)]),
                ],
                [curve(100, [(100, 100)]), curve(0, [(600, 6)])],
            );
            for from in [-250, 0, 50, 100, 101] {
                assert_eq!(first_below(&cancelling, from), Some(101));
            }
            assert_eq!(compare(&cancelling, 100), Some(Greater));
            assert_eq!(first_below(&cancelling, 102), Some(102));
        }

        /// Each term's value at a breakpoint is truncated toward zero to `2^-16`-sat units
        /// before terms are summed.
        #[test]
        fn breakpoint_values_truncate_toward_zero_in_units() {
            let unit = 1 << 16;

            // Include `at_one` on both sides to force breakpoint evaluation at `x = 1`.
            let at_one = line((1, 0), (2, 1));
            let with = |curves: &[Curve]| sum(curves.iter().cloned().chain([at_one.clone()]));

            // At `x = 1`, `1 / (2 * 2^16)` sat is `0.5` units (truncates to `0`), whereas
            // `1 / 2^16` sat is `1` unit.
            let half = (with(&[line((0, 0), (2 * unit, 1))]), with(&[]));
            assert_eq!(compare(&half, 1), Some(Equal));
            let one = (with(&[line((0, 0), (unit, 1))]), with(&[]));
            assert_eq!(compare(&one, 1), Some(Greater));
            assert_eq!(compare(&swapped(&one), 1), Some(Less));

            // At `x = 1`, `7 / (2 * 2^16)` sat is `3.5` units (truncates to `3`), matching
            // `1 + 2 = 3` units.
            let rounded = (
                with(&[line((0, 0), (2 * unit, 7))]),
                with(&[line((0, 0), (unit, 3))]),
            );
            assert_eq!(compare(&rounded, 1), Some(Equal));
            let added = (
                with(&[line((0, 0), (unit, 3))]),
                with(&[line((0, 0), (unit, 1)), line((0, 0), (unit, 2))]),
            );
            assert_eq!(compare(&added, 1), Some(Equal));
        }

        /// With `a = 2^33`, at breakpoint `x = a` both `2a / (a + 1)` and `1 + a / (a + 2)`
        /// truncate to `2 * 2^16 - 1` units (`Equal`), at `x = a + 1` the left reaches `2`
        /// sats while the right is still `< 2` sats (`Greater`), and at `x = a + 2` both
        /// reach `2` sats (`Equal`).
        #[test]
        fn sub_unit_slope_difference_resolves_at_breakpoint() {
            let a = 1 << 33;
            let costs = pair(
                [curve(0, [(a + 1, 2)])],
                [curve(0, [(a, 1)]), curve(0, [(a + 2, 1)])],
            );

            assert_eq!(next_change(&costs, 0), Some((a, Equal, Greater)));
            assert_eq!(next_change(&costs, a + 1), Some((a + 1, Greater, Equal)));
            assert_eq!(first_below(&costs, 0), None);
        }

        /// Comparing `x/2 + x/3` (breakpoints at `2` and `3`) against `5x/6` (breakpoint
        /// at `6`): at `x = 0` both are `0` and at `x = 2` both `1 + 2/3` and `10/6`
        /// truncate to `109_226` units, so the two sums compare `Equal` throughout `[0, 2]`
        /// before `x/2` flattens and the left falls behind at `x = 3`.
        #[test]
        fn equal_truncated_unit_sums_tie_across_segment() {
            let sixths = pair(
                [line((0, 0), (2, 1)), line((0, 0), (3, 1))],
                [line((0, 0), (6, 5))],
            );
            assert_eq!(compare(&sixths, 1), Some(Equal));
            assert_eq!(compare(&sixths, 2), Some(Equal));
            assert_eq!(compare(&sixths, 3), Some(Less));
        }

        /// Comparing `x/200 + x/300 + x/600` against `6x/600` (`= x/100`): at breakpoint
        /// `x = 200`, `1 + 2/3 + 1/3` sat truncates term-by-term to
        /// `65_536 + 43_690 + 21_845 = 131_071` units, one unit below `2` sats (`131_072`
        /// units) on the right.
        #[test]
        fn sum_of_truncated_fractions_can_be_one_unit_below_exact_sum() {
            let costs = pair(
                [
                    line((0, 0), (200, 1)),
                    line((0, 0), (300, 1)),
                    line((0, 0), (600, 1)),
                ],
                [line((0, 0), (600, 6))],
            );

            assert_eq!(compare(&costs, 0), Some(Equal));
            assert_eq!(compare(&costs, 100), Some(Less));
            assert_eq!(compare(&costs, 200), Some(Less));
            assert_eq!(compare(&costs, 300), Some(Less));
        }

        /// Three ramps to `100_000` sats over coprime ~20-minute nanosecond durations vs a
        /// `150_000`-sat constant: exact rational crossing is at `~600_000_000_001.83`, and
        /// fixed-point truncation at the first breakpoint (`1_200_000_000_001`) shifts the
        /// crossing by ~60 ns (at ~`2.5e-7` sat/ns) to `600_000_000_062`.
        #[test]
        fn coprime_nanosecond_ramps_cross_within_rounding_bound() {
            let runs = [1_200_000_000_001_i64, 1_200_000_000_003, 1_200_000_000_007];
            let costs = pair(
                [constant(150_000)],
                runs.map(|run| curve(0, [(run, 100_000)])),
            );
            let first = 600_000_000_062;

            assert_eq!(first_below(&costs, 0), Some(first));
            assert_eq!(next_change(&costs, 0), Some((first - 1, Greater, Less)));
        }

        /// Ten triangle curves of height `2` sats peaking 1 ns apart around 1,800 s
        /// outweigh a constant `10`- or `12`-sat cost on approach and at every peak
        /// (`1_800s + i`), even though at each peak the other nine curves lie slightly off
        /// their own maxima.
        #[test]
        fn staggered_peaks_exceed_cost_threshold_at_every_peak() {
            let second = 1_000_000_000;
            let peaks = (0..10).map(|i| {
                Curve::new([(0, 0), (1_800 * second + i, 2), (3_600 * second + i, 0)]).unwrap()
            });

            for (cost, first) in [(10, 900_006_179_853), (12, 1_080_007_415_823)] {
                let costs = pair([constant(cost)], peaks.clone());

                assert_eq!(first_below(&costs, 0), Some(first));
                for i in 0..10 {
                    assert_eq!(compare(&costs, 1_800 * second + i), Some(Less));
                    assert_eq!(compare(&swapped(&costs), 1_800 * second + i), Some(Greater));
                }
            }
        }

        /// `1 + max(0, x - 100)` vs `x` on `[0, 1_000]` crosses at `x = 1` and maintains a
        /// `-99`-sat offset across `[100, 1_000]`.
        #[test]
        fn staggered_equal_slopes_maintain_constant_offset_on_overlap() {
            let costs = pair(
                [constant(1), curve(100, [(1_000, 1_000)])],
                [curve(0, [(1_000, 1_000)])],
            );

            assert_eq!(compare(&costs, 1), Some(Equal));
            assert_eq!(compare(&costs, 100), Some(Less));
            assert_eq!(first_below(&costs, 0), Some(2));
            assert_eq!(first_below(&costs, 100), Some(100));
        }

        #[test]
        fn non_crossing_curves_never_change_ordering() {
            let costs = pair([constant(10)], [curve(0, [(100, 9)])]);

            assert_eq!(first_below(&costs, 0), None);
            assert_eq!(next_change(&costs, 0), None);
        }

        /// `100` vs `x` on `[0, 100]` reaches `Equal` at `x = 100` and stays `Equal`
        /// thereafter without crossing to `Less`.
        #[test]
        fn ramp_reaching_constant_ties_from_endpoint_onward() {
            let costs = pair([constant(100)], [curve(0, [(100, 100)])]);

            assert_eq!(next_change(&costs, 50), Some((99, Greater, Equal)));
            assert_eq!(next_change(&costs, 100), None);
            assert_eq!(first_below(&costs, 0), None);
        }

        /// A line from `(i64::MIN, -1)` to `(i64::MAX, 1)` has `span = u64::MAX`
        /// (`> i64::MAX` and odd, so zero is crossed strictly between `-1` and `0`),
        /// exercising full-range `x` span handling without overflow.
        #[test]
        fn full_i64_span_crossing_does_not_overflow() {
            let costs = pair([line((i64::MIN, -1), (i64::MAX, 1))], []);

            assert_eq!(
                first(&costs.0, &costs.1, i64::MIN, |ordering| ordering != Less),
                Some((0, Greater))
            );
            assert_eq!(
                first(&costs.0, &costs.1, 1, |ordering| ordering == Less),
                None
            );
            assert_eq!(compare(&costs, -1), Some(Less));
        }

        /// A 365-day ramp from `-200_000` to `+165_000` sats (`1,000` sats/day) crosses
        /// zero at exact nanosecond `200 * day`.
        #[test]
        fn year_scale_nanosecond_crossing_is_exact() {
            let day = 86_400_000_000_000_i64;
            let whole = line((0, -200_000), (365 * day, 165_000));
            let costs = pair([whole.clone()], []);

            assert_eq!(compare(&costs, 200 * day - 1), Some(Less));
            assert_eq!(compare(&costs, 200 * day), Some(Equal));
            assert_eq!(compare(&costs, 200 * day + 1), Some(Greater));
            assert_eq!(
                first(&costs.0, &costs.1, 0, |ordering| ordering == Greater),
                Some((200 * day + 1, Greater))
            );

            // Adding `(0, 0) -> (7, 1)` adds `1` sat from `x = 7` onward, shifting the
            // exact crossing earlier by `0.001` day (`day / 1_000`), plus `595_971` ns
            // (~0.6 ms) from truncating `-200_000 + 7_000 / day` toward zero at `x = 7`.
            let fractional = pair([whole, line((0, 0), (7, 1))], []);
            let (x, ordering) =
                first(&fractional.0, &fractional.1, 0, |ordering| ordering != Less).unwrap();
            assert_eq!(x, 200 * day - day / 1_000 - 595_971);

            // The crossing on `[7, 365 * day]` falls strictly between `x - 1` and `x`.
            assert_eq!(ordering, Greater);
            assert_eq!(compare(&fractional, x - 1), Some(Less));
        }

        /// Exercises `crossing` at maximum `Value`-difference magnitudes (`2^81 - 1` units)
        /// and full `u64::MAX` `x` spans.
        #[test]
        fn crossing_handles_max_value_differences_and_u64_max_span() {
            // Large magnitude ratio on `[0, 10]` places the crossing in `(9, 10)`.
            assert_eq!(
                crossing((0, 1 << 76), (10, -(1 << 14))),
                Some(Crossing::Before(10))
            );

            // Near-maximum difference magnitudes (`2^81 - 1` units) across
            // `[i64::MIN, i64::MAX]`.
            let widest = (1 << 81) - 1;
            assert_eq!(
                crossing((i64::MIN, widest), (i64::MAX, -widest)),
                Some(Crossing::Before(0))
            );
            assert_eq!(
                crossing((i64::MIN, widest), (i64::MAX, -1)),
                Some(Crossing::Before(i64::MAX))
            );
            assert_eq!(
                crossing((i64::MIN, -1), (i64::MAX, widest)),
                Some(Crossing::Before(i64::MIN + 1))
            );
            assert_eq!(
                crossing((i64::MIN, -widest), (i64::MAX, widest - 1)),
                Some(Crossing::Before(0))
            );
            assert_eq!(crossing((-3, -widest), (3, widest)), Some(Crossing::At(0)));
        }

        /// `crossing` returns `None` unless the two endpoints have opposite nonzero signs.
        #[test]
        fn crossing_returns_none_without_strict_sign_change() {
            for value in [1 << 16, -(1 << 16)] {
                assert_eq!(crossing((0, value), (2, value)), None);
                assert_eq!(crossing((0, 0), (2, value)), None);
                assert_eq!(crossing((0, value), (2, 0)), None);
            }

            // `(1 + x) + (-x) = 1` sat at both `x = 0` and `x = 2`, so the segment stays
            // positive at `x = 1`.
            let costs = pair([line((0, 1), (2, 3)), line((0, 0), (2, -2))], []);
            assert_eq!(compare(&costs, 1), Some(Greater));
            assert_eq!(compare(&swapped(&costs), 1), Some(Less));
        }

        /// `(0, -1) -> (2, 1)` plus `(0, 0) -> (200_000, 2)` has endpoints `(0, -1 sat)`
        /// and `(2, 1 sat + 1 unit)`, placing the zero crossing in `(0, 1)` (`Less` at `0`,
        /// `Greater` at `1`).
        #[test]
        fn single_unit_asymmetry_shifts_crossing_off_integer_x() {
            let costs = pair([line((0, -1), (2, 1)), line((0, 0), (200_000, 2))], []);

            assert_eq!(compare(&costs, 0), Some(Less));
            assert_eq!(compare(&costs, 1), Some(Greater));
        }

        /// A ramp from `-21M` BTC to `+21M` BTC over `2^62` ns (~146 years) crosses zero at
        /// `2^61` ns without overflow.
        #[test]
        fn max_supply_ramp_over_century_crosses_without_overflow() {
            let supply = 2_100_000_000_000_000;
            let longest = 1 << 62;
            let whole = line((0, -supply), (longest, supply));

            let costs = pair([whole.clone()], []);
            assert_eq!(
                first(&costs.0, &costs.1, 0, |ordering| ordering != Less),
                Some((longest / 2, Equal))
            );

            // Adding `1` sat from `x = 3` onward shifts the crossing `1_098` ns earlier.
            let fractional = pair([whole, line((0, 0), (3, 1))], []);
            assert_eq!(
                first(&fractional.0, &fractional.1, 0, |ordering| ordering != Less),
                Some((longest / 2 - 1_098, Greater))
            );
        }

        /// `Segment::first_after(after, ...)` considers only coordinates strictly greater
        /// than `after`, ignoring an earlier crossing on the same segment.
        #[test]
        fn first_after_ignores_crossings_at_or_before_query() {
            let (a, b) = pair([constant(5)], [curve(0, [(100, 100)])]);
            let segment = Segment::of(&a, &b, 5).unwrap();

            assert_eq!(segment.first_after(5, |_| true), Some((6, Less)));
            assert_eq!(segment.first_after(50, |ordering| ordering == Equal), None);
            assert_eq!(first(&a, &b, 50, |ordering| ordering == Equal), None);
        }

        /// Querying `first` with `from = i64::MAX` checks `i64::MAX` and terminates cleanly
        /// without overflowing `after + 1`.
        #[test]
        fn first_at_i64_max_terminates_without_overflow() {
            let (zero, one) = pair([], [constant(1)]);

            assert_eq!(
                first(&zero, &zero, i64::MAX, |ordering| ordering == Equal),
                Some((i64::MAX, Equal))
            );
            assert_eq!(
                first(&one, &zero, i64::MAX, |ordering| ordering == Less),
                None
            );
        }

        /// Full-range diagonals `y = x` and `y = -1 - x` across `[i64::MIN, i64::MAX]` have
        /// rise `+-u64::MAX` (`> i64::MAX`) and evaluate without `i128` overflow.
        #[test]
        fn full_range_diagonals_evaluate_without_overflow() {
            let rising = line((i64::MIN, i64::MIN), (i64::MAX, i64::MAX));
            let falling = line((i64::MIN, i64::MAX), (i64::MAX, i64::MIN));

            for x in [i64::MIN, i64::MIN + 1, -1, 0, 1, i64::MAX - 1, i64::MAX] {
                assert_eq!(units_at(&rising, x), Value::sats(x).0);
                assert_eq!(units_at(&falling, x), Value::sats(-1 - x).0);
            }
        }

        /// `Value` accepts magnitudes strictly below `LIMIT` (`2^64` satoshis), wide enough
        /// for `Value::sats(i64::MAX) - Value::sats(i64::MIN)`.
        #[test]
        fn value_enforces_2_pow_64_sat_magnitude_limit() {
            let limit = i128::try_from(LIMIT).unwrap();
            assert_eq!(Value::new(limit - 1), Some(Value(limit - 1)));
            assert_eq!(Value::new(1 - limit), Some(Value(1 - limit)));
            assert_eq!(Value::new(limit), None);
            assert_eq!(Value::new(-limit), None);

            let (top, bottom) = (Value::sats(i64::MAX), Value::sats(i64::MIN));
            assert_eq!(top.checked_sub(bottom), Some(Value(limit - (1 << 16))));
            assert_eq!(bottom.checked_sub(top), Some(Value((1 << 16) - limit)));
            assert_eq!(
                top.checked_sub(bottom).unwrap().checked_sub(Value(-1)),
                Some(Value(limit - (1 << 16) + 1))
            );
            assert_eq!(Value(limit - 1).checked_sub(Value(-1)), None);

            // `-i64::MIN` overflows `i64`, so `i64::MIN` sats is formed as `-i64::MAX + (-1)`.
            let ends = pair([constant(i64::MAX)], [constant(-i64::MAX), constant(-1)]);
            assert_eq!(compare(&ends, 0), Some(Greater));
            assert_eq!(compare(&swapped(&ends), 0), Some(Less));
        }

        /// `FormalSum::value_at` returns `None` once the rounded unit total falls outside
        /// `Value::sats(i64::MIN)..=Value::sats(i64::MAX)` (even by a single `2^-16`-sat
        /// unit).
        #[test]
        fn sum_value_at_rejects_totals_outside_i64_sats() {
            // `-i64::MIN` overflows `i64`, so `i64::MIN` sats is formed as `-i64::MAX + (-1)`.
            let (top, bottom) = (constant(i64::MAX), [constant(-i64::MAX), constant(-1)]);
            let (max, min) = (Value::sats(i64::MAX).0, Value::sats(i64::MIN).0);

            // At `x = 1`, `up` and `down` equal `+1` and `-1` unit (`+-2^-16` sat); at
            // `x = 0` both are `0`.
            let up = line((0, 0), (1 << UNIT_BITS, 1));
            let down = line((0, 0), (1 << UNIT_BITS, -1));

            let high = |unit: &Curve, x| sum([top.clone(), unit.clone()]).value_at(x);
            assert_eq!(high(&up, 0), Some(Value(max)));
            assert_eq!(high(&down, 1), Some(Value(max - 1)));
            assert_eq!(high(&up, 1), None);

            let low =
                |unit: &Curve, x| sum(bottom.iter().cloned().chain([unit.clone()])).value_at(x);
            assert_eq!(low(&down, 0), Some(Value(min)));
            assert_eq!(low(&up, 1), Some(Value(min + 1)));
            assert_eq!(low(&down, 1), None);

            // On `[10, 20]`, evaluating the right endpoint `x = 20` exceeds `i64::MAX`
            // sats, so queries at `15` and `20` (and `first_below` walking past `10`)
            // return `None`.
            let over = pair([top, line((10, 0), (20, 1))], bottom);
            assert_eq!(compare(&over, 0), Some(Greater));
            assert_eq!(compare(&over, 15), None);
            assert_eq!(compare(&over, 20), None);
            assert_eq!(first_below(&over, 0), None);
        }

        /// `[3, 1 + 2x/5, 5 - 2x/5, 3]` on `[0, 10]`; indices `0` and `3` are identical
        /// constants to test sort stability.
        fn items() -> [Sum; 4] {
            [
                sum([constant(3)]),
                sum([line((0, 1), (10, 5))]),
                sum([line((0, 5), (10, 1))]),
                sum([constant(3)]),
            ]
        }

        fn sorted_at(x: i64, order: [usize; 4]) {
            let mut sorted = items();
            assert_eq!(sort_at(&mut sorted, x), Some(()));
            assert_eq!(sorted, order.map(|i| items()[i].clone()), "at {x}");
        }

        #[test]
        fn sort_at_orders_by_value_and_preserves_equal_order() {
            for x in [-5, 0, 1] {
                sorted_at(x, [1, 0, 3, 2]);
            }
            for x in [9, 10, 20] {
                sorted_at(x, [2, 0, 3, 1]);
            }
        }

        /// At `x = 5`, all four items equal `3` sats; immediately after `5`, item `2`
        /// falls, items `0` and `3` stay flat (preserving `[0, 3]` order), and item `1`
        /// rises.
        #[test]
        fn sort_at_breaks_ties_by_right_hand_slope() {
            sorted_at(5, [2, 0, 3, 1]);
        }

        /// Pairwise `compare_at` at `x = 1` cycles (`a > b > c > a`): `b` has a breakpoint
        /// at `1`, forcing `a` (`2` units) and `c` (`0` units, five sub-unit fractions) to
        /// be evaluated against `b` (`1` unit) at `x = 1`, whereas `compare_at(&a, &c, 1)`
        /// interpolates between `0` and `32_000` where `c > a`. `sort_at` uses `b`'s
        /// breakpoint `start = 1` for the whole slice, ordering `[c, b, a]` regardless of
        /// input permutation.
        #[test]
        fn sort_at_is_transitive_when_pairwise_compare_at_cycles() {
            let a = sum([line((0, 0), (32_000, 1))]);
            let b = sum([line((0, 0), (1, 1)), line((0, -1), (65_536, 0))]);
            let c = sum((0..5).map(|i| line((0, 0), (65_537 + i, 1))));

            assert_eq!(compare_at(&a, &b, 1), Some(Greater));
            assert_eq!(compare_at(&b, &c, 1), Some(Greater));
            assert_eq!(compare_at(&a, &c, 1), Some(Less));

            let expected = [c.clone(), b.clone(), a.clone()];
            for mut items in [
                [a.clone(), b.clone(), c.clone()],
                [b.clone(), c.clone(), a.clone()],
                [c.clone(), a.clone(), b.clone()],
                [c.clone(), b.clone(), a.clone()],
            ] {
                assert_eq!(sort_at(&mut items, 1), Some(()));
                assert_eq!(items, expected);
            }
        }

        #[test]
        fn sort_at_leaves_slice_unchanged_on_out_of_range_sum() {
            let top = constant(i64::MAX);
            let original = [
                sum([constant(1)]),
                sum([top.clone(), top.clone(), top]),
                sum([constant(-1)]),
            ];

            let mut items = original.clone();
            assert_eq!(sort_at(&mut items, 0), None);
            assert_eq!(items, original);
        }
    }

    mod property {
        use proptest::prelude::*;

        use super::*;

        /// Generates curves over small coordinates so sums frequently share breakpoints and
        /// cross.
        fn small_curve() -> impl Strategy<Value = Curve> {
            (
                -20i64..20,
                prop::collection::vec((1i64..8, -30i64..30), 1..4),
            )
                .prop_map(|(start, points)| curve(start, points))
        }

        fn small_sum() -> impl Strategy<Value = Sum> {
            prop::collection::vec(small_curve(), 0..4).prop_map(sum)
        }

        /// Generates non-horizontal segments `(x0, y0) -> (x1, y1)` (`x0 < x1`, `y0 != y1`)
        /// across the full `i64` range.
        fn wide_ends() -> impl Strategy<Value = ((i64, i64), (i64, i64))> {
            (any::<i64>(), any::<i64>(), any::<i64>(), any::<i64>()).prop_filter_map(
                "distinct x and y",
                |(x0, y0, x1, y1)| {
                    let ends = if x0 < x1 {
                        ((x0, y0), (x1, y1))
                    } else {
                        ((x1, y1), (x0, y0))
                    };
                    (x0 != x1 && y0 != y1).then_some(ends)
                },
            )
        }

        /// Computes the exact 192-bit product `a * u128::from(b)` as `(high_128, low_64)`.
        fn product(a: u128, b: u64) -> (u128, u128) {
            let (b, mask) = (u128::from(b), u128::from(u64::MAX));
            let low = (a & mask) * b;
            let high = (a >> 64) * b + (low >> 64);

            (high, low & mask)
        }

        /// Returns the exact rational value `numerator / denominator` (`denominator > 0`)
        /// of `curve` at `x`.
        fn exact_value_at(curve: &Curve, x: i64) -> (i128, i128) {
            let points: Vec<(i128, i128)> = curve
                .breakpoints()
                .iter()
                .map(|point| (point.x.into(), point.y.into()))
                .collect();
            let x = i128::from(x);

            match points.iter().position(|&(at, _)| x <= at) {
                None => (points.last().map_or(0, |&(_, y)| y), 1),
                Some(0) => (points[0].1, 1),
                Some(after) => {
                    let ((x0, y0), (x1, y1)) = (points[after - 1], points[after]);
                    (y0 * (x1 - x0) + (y1 - y0) * (x - x0), x1 - x0)
                }
            }
        }

        /// Reference implementation of `FormalSum` breakpoint evaluation in `2^-16`-sat
        /// units.
        fn rounded(sum: &Sum, x: i64) -> i128 {
            sum.terms()
                .map(|curve| {
                    let (numerator, denominator) = exact_value_at(curve, x);
                    (numerator << UNIT_BITS) / denominator
                })
                .sum()
        }

        /// Reference comparison of `a` and `b` at `x` by exact cross-multiplication on the
        /// nearest-breakpoint interval (for `small_sum` coordinates, `end - start < 100`,
        /// so `i128` does not overflow).
        fn exact_comparison(a: &Sum, b: &Sum, x: i64) -> Ordering {
            let start = a
                .breakpoint_at_or_before(x)
                .max(b.breakpoint_at_or_before(x));
            let end = [a.breakpoint_after(x), b.breakpoint_after(x)]
                .into_iter()
                .flatten()
                .min();
            let difference = |x| rounded(a, x) - rounded(b, x);

            match (start, end) {
                (Some(start), Some(end)) => {
                    let line = difference(start) * i128::from(end - x)
                        + difference(end) * i128::from(x - start);
                    line.cmp(&0)
                }
                (None, Some(at)) | (Some(at), None) => difference(at).cmp(&0),
                (None, None) => difference(x).cmp(&0),
            }
        }

        /// Pairs a `Sum` with its initial index to verify that `sort_at` is stable.
        #[derive(Clone, Debug)]
        struct Tagged((usize, Sum));

        impl Piecewise for Tagged {
            fn breakpoint_at_or_before(&self, x: i64) -> Option<i64> {
                self.0.1.breakpoint_at_or_before(x)
            }

            fn breakpoint_after(&self, x: i64) -> Option<i64> {
                self.0.1.breakpoint_after(x)
            }

            fn value_at(&self, x: i64) -> Option<Value> {
                self.0.1.value_at(x)
            }
        }

        proptest! {
            /// `compare_at` is antisymmetric and reflexive.
            #[test]
            fn compare_at_is_antisymmetric_and_reflexive(
                a in small_sum(),
                b in small_sum(),
                x in -30i64..60,
            ) {
                let ordering = compare_at(&a, &b, x);

                prop_assert_eq!(compare_at(&b, &a, x), ordering.map(Ordering::reverse));
                prop_assert_eq!(compare_at(&a, &a, x), Some(Equal));
            }

            /// `compare_at` matches exact linear interpolation between rounded endpoint
            /// values.
            #[test]
            fn compare_at_matches_exact_interpolation_of_rounded_endpoints(
                a in small_sum(),
                b in small_sum(),
                x in -30i64..60,
            ) {
                prop_assert_eq!(compare_at(&a, &b, x), Some(exact_comparison(&a, &b, x)));
            }

            /// `first` matches a linear scan over `from..=60` (all `small_sum` breakpoints
            /// are `< 44`, so both sums are constant past `60`).
            #[test]
            fn first_matches_linear_scan(
                a in small_sum(),
                b in small_sum(),
                from in -30i64..60,
                wanted in prop::sample::select(vec![Less, Equal, Greater]),
            ) {
                let expected = (from..=60)
                    .map(|x| (x, compare_at(&a, &b, x).unwrap()))
                    .find(|&(_, ordering)| ordering == wanted);

                prop_assert_eq!(first(&a, &b, from, |ordering| ordering == wanted), expected);
                prop_assert_eq!(
                    first(&a, &b, from, |_| true),
                    Some((from, compare_at(&a, &b, from).unwrap()))
                );
            }

            /// Across the full `(i64, i64)` range, `units_at` equals the exact rational
            /// interpolation truncated toward zero to `2^-16`-sat units, and commutes with
            /// negation.
            #[test]
            fn units_at_truncates_toward_zero_and_commutes_with_negation(
                ((x0, y0), (x1, y1)) in wide_ends(),
                x in any::<i64>(),
            ) {
                let units = units_at(&line((x0, y0), (x1, y1)), x);

                let at = x.clamp(x0, x1);
                let numerator = i128::from(y0) * i128::from(x1.abs_diff(at))
                    + i128::from(y1) * i128::from(at.abs_diff(x0));
                let run = x1.abs_diff(x0);

                // Verify `|units| * run <= |numerator| * 2^16 < (|units| + 1) * run` in
                // 192-bit arithmetic, with matching sign.
                let scaled = product(numerator.unsigned_abs(), 1 << UNIT_BITS);
                prop_assert!(product(units.unsigned_abs(), run) <= scaled);
                prop_assert!(scaled < product(units.unsigned_abs() + 1, run));
                prop_assert!(units == 0 || units.signum() == numerator.signum());

                if let (Some(y0), Some(y1)) = (y0.checked_neg(), y1.checked_neg()) {
                    prop_assert_eq!(units_at(&line((x0, y0), (x1, y1)), x), -units);
                }
            }

            /// Across full `i64` `x` spans and `Value`-difference magnitudes (`< 2^81`
            /// units), `crossing` locates the exact root or the unit interval `(x - 1, x)`
            /// bracketing it.
            #[test]
            fn crossing_locates_exact_root_or_unit_interval_at_full_width(
                start in any::<i64>(),
                end in any::<i64>(),
                before in 1u128..1 << 81,
                after in 1u128..1 << 81,
            ) {
                prop_assume!(start < end);
                let value = |magnitude: u128, negative: bool| {
                    let value = i128::try_from(magnitude).unwrap();
                    if negative { -value } else { value }
                };

                for negative in [false, true] {
                    let found = crossing(
                        (start, value(before, negative)),
                        (end, value(after, !negative)),
                    );

                    // Along the line, the zero crossing occurs where
                    // `before * (end - x) == after * (x - start)`.
                    let sides = |x: i64| (product(before, end.abs_diff(x)), product(after, x.abs_diff(start)));
                    match found {
                        Some(Crossing::At(x)) => {
                            prop_assert!(start < x && x < end);
                            let (left, right) = sides(x);
                            prop_assert_eq!(left, right);
                        }
                        Some(Crossing::Before(x)) => {
                            prop_assert!(start < x && x <= end);
                            let (left, right) = sides(x - 1);
                            prop_assert!(left > right);
                            let (left, right) = sides(x);
                            prop_assert!(left < right);
                        }
                        None => prop_assert!(false, "opposite signs cross"),
                    }
                }
            }

            /// `sort_at` matches `slice::sort_by_key` on exact shared-interval
            /// `(value_at_x * span, value_at_end)` keys, and is idempotent.
            #[test]
            fn sort_at_matches_shared_interval_key_sort_and_is_idempotent(
                sums in prop::collection::vec(small_sum(), 0..6),
                x in -30i64..60,
            ) {
                let start = sums.iter().filter_map(|sum| sum.breakpoint_at_or_before(x)).max();
                let end = sums.iter().filter_map(|sum| sum.breakpoint_after(x)).min();

                let key = |sum: &Sum| match start.zip(end) {
                    Some((start, end)) => (
                        rounded(sum, start) * i128::from(end - x)
                            + rounded(sum, end) * i128::from(x - start),
                        rounded(sum, end),
                    ),
                    None => (rounded(sum, x), 0),
                };

                let mut sorted: Vec<_> = sums.iter().cloned().enumerate().map(Tagged).collect();
                let mut expected = sorted.clone();
                expected.sort_by_key(|item| key(&item.0.1));

                prop_assert_eq!(sort_at(&mut sorted, x), Some(()));
                let tags = |items: &[Tagged]| items.iter().map(|item| item.0.0).collect::<Vec<_>>();
                prop_assert_eq!(tags(&sorted), tags(&expected));

                let mut again = sorted.clone();
                prop_assert_eq!(sort_at(&mut again, x), Some(()));
                prop_assert_eq!(tags(&again), tags(&sorted));
            }
        }
    }
}
