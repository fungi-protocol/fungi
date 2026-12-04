//! Comparing formal sums of curves on integer axes, and solving for where their order
//! changes.
//!
//! A sum is a straight line between adjacent breakpoints, and constant before the first and
//! after the last. So is anything compared like a sum, such as a constant less a sum: the
//! [`Piecewise`] functions. Their values are worked out only at breakpoints, and never
//! between them.
//!
//! A sum's value at an x is a [`Value`]: each curve's value there, rounded toward zero to
//! units of 2^-16 sat, added up exactly. At the curve's own breakpoints that is exact, but
//! at another curve's breakpoint a curve can be worth a fraction of a sat. Rounding toward
//! zero commutes with negation, and integer addition does not depend on the order of the
//! curves, so a sum's value depends only on the curves it holds. Each value is worked out
//! from its own function alone, so comparing values is exact, and comparisons are
//! consistent with each other: if `a` is below `b` and `b` below `c`, `a` is below `c`.
//!
//! Between two breakpoints nothing is evaluated: each function is taken to be the straight
//! line between its values at the two. Where two lines cross, the crossing is solved for on
//! the integer x axis, exactly: either they are equal at one integer, or they cross between
//! two adjacent integers.
//!
//! There are two kinds of query:
//!
//! - [`compare_at`] compares two functions at one x. [`first`] finds the smallest x, from a
//!   lower bound on, at which their ordering is in a given set of orderings. Both use only
//!   the breakpoints of the two functions.
//! - The order of several functions at one x: [`sort_at`]. Each pair of them has its own
//!   breakpoints, and lines through the values at different breakpoints need not order
//!   consistently between them. So the order goes by one interval that all of them share,
//!   between the breakpoints of any of them nearest to x.
//!
//! A comparison is `None` only when a sum of curves is worth more than an `i64` of sats
//! either side of zero, or a value or the difference of two reaches 2^64 sats, all far
//! beyond the bitcoin supply.
//!
//! The arithmetic is in integers. Rounding a curve's value needs its rise times the
//! distance along its run before dividing by the run, which takes 128 bits, as does a
//! value in units. The crossing needs a value times a distance along the x axis, which can
//! exceed 128 bits, so it divides in two steps instead.

use std::{
    cmp::Ordering,
    ops::Bound::{Excluded, Unbounded},
};

use super::FormalSum;
use crate::payoff::piecewise_linear::PiecewiseLinearCurve;

/// A curve on integer axes: whole nanoseconds and whole satoshis for payoffs.
type Curve = PiecewiseLinearCurve<i64, i64>;

/// A sat is 2^16 units of a [`Value`].
const UNIT_BITS: u32 = 16;

/// Every [`Value`] is less than 2^64 sats from zero, in units, so that the difference of
/// any two amounts of an `i64` of sats is a value.
const LIMIT: u128 = 1 << (64 + UNIT_BITS);

/// A function's value at an x, to be compared with another's: a number of sats, rounded
/// toward zero to units of 2^-16 sat.
///
/// A value can only be compared. It never gives an amount, which may be a fraction of a
/// sat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Value(i128);

impl Value {
    /// A whole number of sats.
    pub(crate) fn sats(sats: i64) -> Self {
        Value(i128::from(sats) << UNIT_BITS)
    }

    /// `self` less `other`. `None` if that is 2^64 sats or more from zero.
    pub(crate) fn checked_sub(self, other: Value) -> Option<Self> {
        Value::new(self.0 - other.0)
    }

    /// A number of units. `None` if it is 2^64 sats or more from zero.
    fn new(units: i128) -> Option<Self> {
        (units.unsigned_abs() < LIMIT).then_some(Value(units))
    }
}

/// A function of an integer x that is a straight line between adjacent breakpoints, and
/// constant before the first and after the last: a formal sum of curves, or a constant less
/// one.
pub(crate) trait Piecewise {
    /// The last breakpoint at or before `x`.
    fn breakpoint_at_or_before(&self, x: i64) -> Option<i64>;

    /// The first breakpoint after `x`.
    fn breakpoint_after(&self, x: i64) -> Option<i64>;

    /// The value at `x`. `None` if it is out of the range this function's values may take.
    ///
    /// This is only asked for at breakpoints, of this function or of another it is
    /// compared with, or beyond every breakpoint.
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

    /// The sum of every curve's value at `x`, each rounded toward zero to units. `None`
    /// unless the sum lies between `i64::MIN` and `i64::MAX` sats, so that a constant less
    /// the sum is still a [`Value`].
    fn value_at(&self, x: i64) -> Option<Value> {
        // A sum of fewer than 2^48 curves, each less than 2^63 sats from zero, cannot
        // overflow.
        let units = self
            .terms()
            .try_fold(0_i128, |total, curve| total.checked_add(units_at(curve, x)))?;

        let range = Value::sats(i64::MIN).0..=Value::sats(i64::MAX).0;
        range.contains(&units).then_some(Value(units))
    }
}

/// A curve's value at `x`, in units, rounded toward zero, so that negating the curve
/// negates it exactly.
///
/// This is the one place where a fraction of a sat is rounded. At the curve's own
/// breakpoints, and beyond its ends, the value is a whole number of sats.
fn units_at(curve: &Curve, x: i64) -> i128 {
    let points = curve.breakpoints();
    let after = match points.binary_search_by_key(&x, |point| point.x) {
        Ok(at) => return Value::sats(points[at].y).0,
        Err(after) => after,
    };

    // Between two breakpoints, the line from the one before x to the one after it.
    let Some(line) = after
        .checked_sub(1)
        .and_then(|before| curve.lines().nth(before))
    else {
        // Beyond either end, the nearer breakpoint's y, and zero without breakpoints.
        let y = points
            .get(after)
            .or(points.last())
            .map_or(0, |point| point.y);

        return Value::sats(y).0;
    };

    // The value is `(y0 * (x1 - x) + y1 * (x - x0)) / (x1 - x0)`. The two distances add up
    // to the run, which is less than 2^64, so the numerator is less than 2^127 from zero.
    let (x0, y0) = (i128::from(line.start.x), i128::from(line.start.y));
    let (x1, y1) = (i128::from(line.end.x), i128::from(line.end.y));
    let x = i128::from(x);

    let numerator = y0 * (x1 - x) + y1 * (x - x0);
    let run = x1 - x0;

    // Both quotients round toward zero, and the remainder has the numerator's sign, so the
    // whole sats and the fraction have the same sign. The remainder is less than the run,
    // so shifting it fits.
    let whole = numerator / run;
    let fraction = ((numerator % run) << UNIT_BITS) / run;

    (whole << UNIT_BITS) + fraction
}

/// How `a` compares with `b` at `x`. `None` if a value is out of range.
///
/// A pairwise comparison may not be transitive since the comparison is not aware of the
/// breakpoints of curves other than the pair being compared.
pub(crate) fn compare_at(a: impl Piecewise, b: impl Piecewise, x: i64) -> Option<Ordering> {
    Some(Segment::of(&a, &b, x)?.ordering_at(x))
}

/// The first x, from `from` on, at which how `a` compares with `b` satisfies `target`, with
/// that comparison. `None` if no x does, or if a value is out of range.
///
/// The x before the first one whose comparison differs from the one at `from` is the last
/// x at which the two keep their order.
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

        // Past the last breakpoint both are constant, so no later x satisfies `target`.
        let (end, _) = segment.end?;

        // Each step moves to a later breakpoint, so the walk ends.
        assert!(end > x, "the next breakpoint is after x");
        x = end;
        segment = Segment::of(&a, &b, x)?;
    }
}

/// Sorts `items` by their values at `x`, lowest first. Where two are equal at `x`, the one
/// lower just after `x` comes first, and items equal on both stay in the order they came
/// in. `None` if a value is out of range, and `items` is left as it was.
///
/// The order goes by one interval that every item shares, between the breakpoints of any
/// of them nearest to `x`, with each item's value at both ends: from the last breakpoint
/// before `x` to the first after it, or from `x` to the next one where `x` is a
/// breakpoint. Each item is the straight line between its two values, and the lines are
/// compared at `x` exactly, so the order is consistent. Before every breakpoint, after the
/// last, or without any, every item is constant, and only its value at `x` counts.
pub(crate) fn sort_at<P: Piecewise>(items: &mut [P], x: i64) -> Option<()> {
    let start = items
        .iter()
        .filter_map(|item| item.breakpoint_at_or_before(x))
        .max();
    let end = items
        .iter()
        .filter_map(|item| item.breakpoint_after(x))
        .min();

    // The two values that each item's line goes through.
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

                // Ahead just after `x` is ahead at the interval's end, since the lines are
                // straight up to there.
                segment.ordering_at(x).then(after.cmp(&0))
            }
            _ => start_i.cmp(&start_j),
        }
    });

    // Moves the item that came in at `order[k]` to position `k`, for every `k`, keeping
    // track of where each item is now and which item is now at each position.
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
/// represented by the endpoints `(x, a(x) - b(x))` of their difference.
#[derive(Clone, Copy, Debug)]
struct Segment {
    start: (i64, i128),
    /// `None` when neither function has a breakpoint after `start`, so `a - b` stays
    /// constant.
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
    /// The stretch of `a` less `b` that `x` lies on, between the breakpoints of either
    /// that are nearest to `x`. `None` if a value is out of range.
    fn of(a: &impl Piecewise, b: &impl Piecewise, x: i64) -> Option<Self> {
        let start = a
            .breakpoint_at_or_before(x)
            .max(b.breakpoint_at_or_before(x));
        let end = [a.breakpoint_after(x), b.breakpoint_after(x)]
            .into_iter()
            .flatten()
            .min();

        // Both values are less than 2^64 sats from zero, so their difference fits.
        let difference = |x| Some(a.value_at(x)?.0 - b.value_at(x)?.0);

        Some(match (start, end) {
            (Some(start), Some(end)) => {
                Segment::new((start, difference(start)?), Some((end, difference(end)?)))
            }

            // Before the first breakpoint both are constant, at their values there.
            (None, Some(end)) => {
                let value = difference(end)?;
                Segment::new((x, value), Some((end, value)))
            }

            // After the last breakpoint both are constant, at their values there, and
            // without breakpoints both are constant everywhere.
            (start, None) => Segment::new((x, difference(start.unwrap_or(x))?), None),
        })
    }

    /// The segment between two differences, and where it crosses zero.
    fn new(start: (i64, i128), end: Option<(i64, i128)>) -> Self {
        Segment {
            start,
            end,
            crossing: end.and_then(|end| crossing(start, end)),
        }
    }

    /// How the difference compares with zero at `x`, from its signs at both ends and where
    /// it crosses zero in between.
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
            // The difference is zero at one end at most, and has the other end's sign
            // between them.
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

    /// The first x after `after`, up to the segment's end, at which the comparison
    /// satisfies `target`, with that comparison.
    ///
    /// The comparison can only change just after `after`, at the crossing or just after
    /// it, and at the end, so only those x are compared.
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

/// Where the line from one difference to another at a later x crosses zero, exactly. `None`
/// unless the two have opposite signs.
///
/// The crossing lies `before / (before + after)` of the way along the span, where `before`
/// and `after` are the two differences' distances from zero. Each is less than 2^81 units
/// and the span less than 2^64, so their product can exceed 128 bits. The span is split
/// into its high and low 32 bits, and the offset `span * before / (before + after)` is
/// divided in two steps, each of which fits:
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

    // `high * before` is less than 2^113, and the remainder less than `total`, below 2^82,
    // so `rest` is less than 2^115.
    let (quotient, remainder) = ((high * before) / total, (high * before) % total);
    let rest = (remainder << 32) + low * before;
    let (offset, remainder) = ((quotient << 32) + rest / total, rest % total);

    // `after` is at least one, so the crossing lies short of the end, as does the x it
    // gives, and the x after that is at most the end.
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

    /// A curve worth nothing until `start`, then through breakpoints given as a gap from
    /// the breakpoint before and a y.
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

    /// Two sums to compare, the first holding `left` and the second `right`.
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

    /// The last x with the comparison at `from`, that comparison, and the one after it.
    fn next_change(pair: &(Sum, Sum), from: i64) -> Option<(i64, Ordering, Ordering)> {
        let before = compare(pair, from)?;
        let (x, after) = first(&pair.0, &pair.1, from, |ordering| ordering != before)?;

        Some((x - 1, before, after))
    }

    mod unit {
        use super::*;

        #[test]
        fn an_intercept_is_not_yet_an_improvement() {
            let costs = pair([constant(5)], [curve(0, [(100, 100)])]);

            assert_eq!(first_below(&costs, 0), Some(6));
            assert_eq!(compare(&costs, 6), Some(Less));
            assert_eq!(first_below(&costs, 6), Some(6));
            assert_eq!(compare(&costs, 5), Some(Equal));
        }

        /// A constant has no breakpoint of its own, though it is given at an x.
        #[test]
        fn a_constant_adds_no_breakpoint() {
            let level = sum([Curve::new([(15, 7)]).expect("a single breakpoint")]);
            assert_eq!(level.breakpoint_at_or_before(i64::MAX), None);
            assert_eq!(level.breakpoint_after(i64::MIN), None);

            let costs = (sum([line((10, 2), (20, 12))]), level);
            assert_eq!(compare(&costs, 14), Some(Less));
            assert_eq!(compare(&costs, 15), Some(Equal));
            assert_eq!(compare(&costs, 16), Some(Greater));
        }

        /// Whole sats that cancel the lines between two breakpoints leave zero, exactly.
        #[test]
        fn whole_sats_and_lines_that_cancel_are_equal() {
            let half_down = line((0, 0), (2, -1));
            let costs = pair([constant(1), half_down.clone(), half_down], []);

            assert_eq!(compare(&costs, 0), Some(Greater));
            assert_eq!(compare(&costs, 1), Some(Equal));
            assert_eq!(compare(&costs, 2), Some(Less));
        }

        /// A query at any x is answered at that x, not rounded to a coarser one.
        #[test]
        fn a_query_is_answered_at_the_x_it_asks_about() {
            let costs = pair([constant(1)], [curve(0, [(1_000, 1_000)])]);

            assert_eq!(compare(&costs, 0), Some(Greater));
            assert_eq!(compare(&costs, 1), Some(Equal));
            assert_eq!(first_below(&costs, 0), Some(2));
            assert_eq!(first_below(&costs, 250), Some(250));
        }

        #[test]
        fn nearly_parallel_large_curves_cross_at_the_exact_strict_x() {
            let base = 1 << 50;
            let costs = pair(
                [curve(-1, [(1, base), (100, base + 8)])],
                [curve(-1, [(1, base - 2), (100, base + 9)])],
            );

            assert_eq!(first_below(&costs, 0), Some(67));
            assert_eq!(compare(&costs, 66), Some(Greater));
            assert_eq!(compare(&costs, 67), Some(Less));
        }

        #[test]
        fn future_steps_and_expiration_are_not_interpolated_across() {
            let costs = pair([constant(50)], [curve(99, [(1, 100), (100, 0)])]);

            assert_eq!(first_below(&costs, 0), Some(100));
            assert_eq!(next_change(&costs, 0), Some((99, Greater, Less)));
            assert_eq!(first_below(&costs, 200), None);
        }

        #[test]
        fn a_step_is_found_from_an_earlier_query() {
            let step = curve(999, [(1, 10)]);

            let falling = pair([constant(5)], [step.clone()]);
            assert_eq!(first_below(&falling, -234), Some(1_000));
            assert_eq!(next_change(&falling, -234), Some((999, Greater, Less)));

            let rising = pair([constant(-5), step], []);
            assert_eq!(first_below(&rising, -234), Some(-234));
            assert_eq!(next_change(&rising, -234), Some((999, Less, Greater)));
        }

        /// A curve split at a point on its own line is the same curve, so the two never
        /// compare differently.
        #[test]
        fn a_collinear_split_is_the_unsplit_curve() {
            let costs = pair([curve(0, [(200, 2)])], [curve(0, [(100, 1), (100, 2)])]);

            assert_eq!(costs.0, costs.1);
            assert_eq!(next_change(&costs, -10), None);
        }

        /// At 100 and 200 the last four curves are worth nothing together, but at 100 the
        /// first three are fractions of a sat, which round toward zero to one unit short.
        /// That moves the exact crossing at 101 to just before it.
        #[test]
        fn rounding_moves_a_crossing_by_less_than_one_x() {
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

        /// Each curve's value is rounded toward zero to a unit, 2^-16 sat, and only then
        /// added.
        #[test]
        fn a_value_is_rounded_toward_zero_to_units() {
            let unit = 1 << 16;

            // A breakpoint at 1 on both sides, so that the values there are compared.
            let at_one = line((1, 0), (2, 1));
            let with = |curves: &[Curve]| sum(curves.iter().cloned().chain([at_one.clone()]));

            // Half a unit rounds to none, and one unit does not.
            let half = (with(&[line((0, 0), (2 * unit, 1))]), with(&[]));
            assert_eq!(compare(&half, 1), Some(Equal));
            let one = (with(&[line((0, 0), (unit, 1))]), with(&[]));
            assert_eq!(compare(&one, 1), Some(Greater));
            assert_eq!(compare(&swapped(&one), 1), Some(Less));

            // 3.5 units rounds to 3, and 1 and 2 units add up to 3.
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

        /// At `a` both sides are a fraction short of 2 sats, which rounds to a unit short
        /// on both, though the left is about 2^-65 sat lower.
        #[test]
        fn nearly_cancelling_slopes_change_comparison_once_a_run_ends() {
            let a = 1 << 33;
            let costs = pair(
                [curve(0, [(a + 1, 2)])],
                [curve(0, [(a, 1)]), curve(0, [(a + 2, 1)])],
            );

            assert_eq!(next_change(&costs, 0), Some((a, Equal, Greater)));
            assert_eq!(next_change(&costs, a + 1), Some((a + 1, Greater, Equal)));
            assert_eq!(first_below(&costs, 0), None);
        }

        /// Fractions that add up to zero at a breakpoint tie there, and so does every x
        /// between that breakpoint and another at zero.
        #[test]
        fn fractions_that_cancel_at_a_breakpoint_tie() {
            // x/2 + x/3 against 5x/6, up to 2, where only the first curve has a
            // breakpoint.
            let sixths = pair(
                [line((0, 0), (2, 1)), line((0, 0), (3, 1))],
                [line((0, 0), (6, 5))],
            );
            assert_eq!(compare(&sixths, 1), Some(Equal));
            assert_eq!(compare(&sixths, 2), Some(Equal));
            assert_eq!(compare(&sixths, 3), Some(Less));
        }

        /// At 200, 1 + 2/3 + 1/3 sat is exactly 2, but the two fractions each round
        /// toward zero, which leaves the left a unit short.
        #[test]
        fn fractions_rounded_toward_zero_can_fall_a_unit_short() {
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

        /// Three curves each reaching 100,000 sats after runs that share no common factor.
        /// The left falls below the right about 60 ns after the exact crossing, at about
        /// 600,000,000,001.83: the fractions at the end of the first run are rounded, and
        /// the difference changes by about 2.5 * 10^-7 sat per nanosecond.
        #[test]
        fn long_runs_that_share_no_factor_are_compared() {
            let runs = [1_200_000_000_001_i64, 1_200_000_000_003, 1_200_000_000_007];
            let costs = pair(
                [constant(150_000)],
                runs.map(|run| curve(0, [(run, 100_000)])),
            );
            let first = 600_000_000_062;

            assert_eq!(first_below(&costs, 0), Some(first));
            assert_eq!(next_change(&costs, 0), Some((first - 1, Greater, Less)));
        }

        /// Ten intents worth 2 sats each at their peaks, a second apart, outweigh a cost of
        /// 10 or 12 sats near the peaks, though at every peak nine intents are worth a
        /// fraction of a sat short of 2.
        #[test]
        fn many_peaks_that_outweigh_a_cost_are_found() {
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

        #[test]
        fn staggered_equal_slopes_leave_an_exact_constant_offset() {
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
        fn a_falling_sum_that_stays_above_never_changes_its_comparison() {
            let costs = pair([constant(10)], [curve(0, [(100, 9)])]);

            assert_eq!(first_below(&costs, 0), None);
            assert_eq!(next_change(&costs, 0), None);
        }

        #[test]
        fn a_continuous_endpoint_reaches_a_tie_and_stays() {
            let costs = pair([constant(100)], [curve(0, [(100, 100)])]);

            assert_eq!(next_change(&costs, 50), Some((99, Greater, Equal)));
            assert_eq!(next_change(&costs, 100), None);
            assert_eq!(first_below(&costs, 0), None);
        }

        /// The search spans the whole axis without overflowing, though the distance between
        /// its ends does not fit in an `i64`.
        #[test]
        fn a_line_across_the_whole_axis_is_searched() {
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

        /// A crossing a year after a segment's start is found to the nanosecond between
        /// whole sats.
        #[test]
        fn a_crossing_a_year_away_is_found_to_the_nanosecond() {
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

            // One sat more from 7 on crosses a thousandth of a day earlier. At 7 the line
            // is rounded toward zero by almost a unit, which moves the crossing about
            // 0.6 ms earlier still: rising 1,000 sats a day, a unit takes about 1.3 ms.
            let fractional = pair([whole, line((0, 0), (7, 1))], []);
            let (x, ordering) =
                first(&fractional.0, &fractional.1, 0, |ordering| ordering != Less).unwrap();
            assert_eq!(x, 200 * day - day / 1_000 - 595_971);

            // A crossing next to a fraction lies between two x.
            assert_eq!(ordering, Greater);
            assert_eq!(compare(&fractional, x - 1), Some(Less));
        }

        /// The crossing is exact at the widest values and spans, without overflowing.
        #[test]
        fn crossings_at_the_widest_values_and_spans_are_exact() {
            // A start far larger than the end lies just before the end.
            assert_eq!(
                crossing((0, 1 << 76), (10, -(1 << 14))),
                Some(Crossing::Before(10))
            );

            // Differences of values up to 2^64 sats, across the whole axis.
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

        /// A segment whose ends have the same sign, or one of them zero, never crosses
        /// zero between them.
        #[test]
        fn ends_of_the_same_sign_never_cross() {
            for value in [1 << 16, -(1 << 16)] {
                assert_eq!(crossing((0, value), (2, value)), None);
                assert_eq!(crossing((0, 0), (2, value)), None);
                assert_eq!(crossing((0, value), (2, 0)), None);
            }

            // One sat at 0, 1 and 2, with breakpoints at both ends.
            let costs = pair([line((0, 1), (2, 3)), line((0, 0), (2, -2))], []);
            assert_eq!(compare(&costs, 1), Some(Greater));
            assert_eq!(compare(&swapped(&costs), 1), Some(Less));
        }

        /// -1 sat at 0, and a unit more than 1 sat at 2, so the crossing lies just short
        /// of 1.
        #[test]
        fn a_crossing_next_to_a_fraction_is_never_at_an_x() {
            let costs = pair([line((0, -1), (2, 1)), line((0, 0), (200_000, 2))], []);

            assert_eq!(compare(&costs, 0), Some(Less));
            assert_eq!(compare(&costs, 1), Some(Greater));
        }

        /// The whole bitcoin supply over 2^62 ns, about 146 years, crosses zero without
        /// overflowing, exactly between whole sats.
        #[test]
        fn the_whole_supply_over_a_century_is_compared() {
            let supply = 2_100_000_000_000_000;
            let longest = 1 << 62;
            let whole = line((0, -supply), (longest, supply));

            let costs = pair([whole.clone()], []);
            assert_eq!(
                first(&costs.0, &costs.1, 0, |ordering| ordering != Less),
                Some((longest / 2, Equal))
            );

            // One sat more, from 3 on, about 1,098 ns earlier.
            let fractional = pair([whole, line((0, 0), (3, 1))], []);
            assert_eq!(
                first(&fractional.0, &fractional.1, 0, |ordering| ordering != Less),
                Some((longest / 2 - 1_098, Greater))
            );
        }

        /// Within a segment, only x after the one asked about are candidates, even where
        /// the crossing comes before it.
        #[test]
        fn a_segment_offers_only_later_x() {
            let (a, b) = pair([constant(5)], [curve(0, [(100, 100)])]);
            let segment = Segment::of(&a, &b, 5).unwrap();

            assert_eq!(segment.first_after(5, |_| true), Some((6, Less)));
            assert_eq!(segment.first_after(50, |ordering| ordering == Equal), None);
            assert_eq!(first(&a, &b, 50, |ordering| ordering == Equal), None);
        }

        /// The last x has an answer too, though no x comes after it.
        #[test]
        fn a_query_at_the_last_x_is_answered() {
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

        /// The line from `(i64::MIN, i64::MIN)` to `(i64::MAX, i64::MAX)` is `y = x`, and
        /// its value is worked out exactly at every x, though its rise does not fit an
        /// `i64`.
        #[test]
        fn the_steepest_lines_are_worth_whole_sats_at_every_x() {
            let rising = line((i64::MIN, i64::MIN), (i64::MAX, i64::MAX));
            let falling = line((i64::MIN, i64::MAX), (i64::MAX, i64::MIN));

            for x in [i64::MIN, i64::MIN + 1, -1, 0, 1, i64::MAX - 1, i64::MAX] {
                assert_eq!(units_at(&rising, x), Value::sats(x).0);
                assert_eq!(units_at(&falling, x), Value::sats(-1 - x).0);
            }
        }

        /// A value is compared up to 2^64 sats from zero, beyond what an `i64` holds, and
        /// not from there on.
        #[test]
        fn values_from_2_to_the_64_sats_are_not_compared() {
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

            // A curve at `i64::MIN` has no negation, so `i64::MIN` sats is a sum of two curves.
            let ends = pair([constant(i64::MAX)], [constant(-i64::MAX), constant(-1)]);
            assert_eq!(compare(&ends, 0), Some(Greater));
            assert_eq!(compare(&swapped(&ends), 0), Some(Less));
        }

        /// A sum is compared while it lies between `i64::MIN` and `i64::MAX` sats, and not
        /// beyond, even where the curves in it each fit.
        #[test]
        fn sums_beyond_an_i64_of_sats_are_not_compared() {
            // A curve at `i64::MIN` has no negation, so `i64::MIN` sats is a sum of two curves.
            let (top, bottom) = (constant(i64::MAX), [constant(-i64::MAX), constant(-1)]);
            let (max, min) = (Value::sats(i64::MAX).0, Value::sats(i64::MIN).0);

            // At 1 each of these lines is worth one unit, a 2^16th of a sat, either side
            // of zero, and at 0 nothing.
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

            // Until 10 the sum is `i64::MAX` sats. From there on it is more, and it is not
            // compared on the line that leads there either.
            let over = pair([top, line((10, 0), (20, 1))], bottom);
            assert_eq!(compare(&over, 0), Some(Greater));
            assert_eq!(compare(&over, 15), None);
            assert_eq!(compare(&over, 20), None);
            assert_eq!(first_below(&over, 0), None);
        }

        /// Items equal at `x` and just after it stay in the order they came in.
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
        fn a_sort_goes_by_the_values_at_x() {
            for x in [-5, 0, 1] {
                sorted_at(x, [1, 0, 3, 2]);
            }
            for x in [9, 10, 20] {
                sorted_at(x, [2, 0, 3, 1]);
            }
        }

        /// At 5 all four are worth 3 sats. Just after it, the falling one is lower and the
        /// rising one higher, and the constants stay in order between them.
        #[test]
        fn a_tie_is_broken_by_which_is_lower_just_after_x() {
            sorted_at(5, [2, 0, 3, 1]);
        }

        /// At 1, `a` is above `b` and `b` above `c` where each pair is read at its own
        /// breakpoints, but `c` is above `a` on the line between theirs, since neither has
        /// one at 1. A sort reads them all at the breakpoints of any of them, and orders
        /// them consistently whatever order they come in.
        #[test]
        fn a_sort_is_consistent_where_pairs_cycle() {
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
        fn a_sort_that_cannot_compare_leaves_the_items_alone() {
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

        /// A curve with a few breakpoints at small x, so that sums share breakpoints and
        /// cross often.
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

        /// The ends of a line anywhere on the axis, at any heights, not level.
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

        /// `a * b`, as high and low 64-bit halves, for `a` below 2^128 and `b` below 2^64.
        fn product(a: u128, b: u64) -> (u128, u128) {
            let (b, mask) = (u128::from(b), u128::from(u64::MAX));
            let low = (a & mask) * b;
            let high = (a >> 64) * b + (low >> 64);

            (high, low & mask)
        }

        /// The exact value of `curve` at `x`, as a fraction with a positive denominator,
        /// worked out from the breakpoints alone.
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

        /// The sum's value at `x` in units, from the exact values of its curves, each
        /// rounded toward zero.
        fn rounded(sum: &Sum, x: i64) -> i128 {
            sum.terms()
                .map(|curve| {
                    let (numerator, denominator) = exact_value_at(curve, x);
                    (numerator << UNIT_BITS) / denominator
                })
                .sum()
        }

        /// The sign of the line through the two sums' differences at the breakpoints of
        /// either nearest to `x`, at `x`, worked out with exact rationals. Every x of a
        /// small sum lies below 2^6 from zero, so this fits.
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

        /// A sum, and its position before sorting.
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
            /// Comparing the other way round reverses every comparison, and every sum is
            /// equal to itself.
            #[test]
            fn swapping_reverses_every_comparison(
                a in small_sum(),
                b in small_sum(),
                x in -30i64..60,
            ) {
                let ordering = compare_at(&a, &b, x);

                prop_assert_eq!(compare_at(&b, &a, x), ordering.map(Ordering::reverse));
                prop_assert_eq!(compare_at(&a, &a, x), Some(Equal));
            }

            /// A comparison is that of the line between the rounded values at the
            /// breakpoints of either sum nearest to `x`, worked out exactly.
            #[test]
            fn a_comparison_is_exact_on_the_rounded_values(
                a in small_sum(),
                b in small_sum(),
                x in -30i64..60,
            ) {
                prop_assert_eq!(compare_at(&a, &b, x), Some(exact_comparison(&a, &b, x)));
            }

            /// The first x found is the first that a search of every x finds. Every
            /// generated breakpoint lies below 60, so the sums are constant from there on.
            #[test]
            fn first_agrees_with_a_brute_force_scan(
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

            /// A line's value is its exact value rounded toward zero to units, at any x and
            /// height, and negating the line negates it.
            #[test]
            fn a_value_is_exact_at_full_width(
                ((x0, y0), (x1, y1)) in wide_ends(),
                x in any::<i64>(),
            ) {
                let units = units_at(&line((x0, y0), (x1, y1)), x);

                let at = x.clamp(x0, x1);
                let numerator = i128::from(y0) * i128::from(x1.abs_diff(at))
                    + i128::from(y1) * i128::from(at.abs_diff(x0));
                let run = x1.abs_diff(x0);

                // `|units| * run <= |numerator| * 2^16 < (|units| + 1) * run`, and the
                // units have the numerator's sign.
                let scaled = product(numerator.unsigned_abs(), 1 << UNIT_BITS);
                prop_assert!(product(units.unsigned_abs(), run) <= scaled);
                prop_assert!(scaled < product(units.unsigned_abs() + 1, run));
                prop_assert!(units == 0 || units.signum() == numerator.signum());

                if let (Some(y0), Some(y1)) = (y0.checked_neg(), y1.checked_neg()) {
                    prop_assert_eq!(units_at(&line((x0, y0), (x1, y1)), x), -units);
                }
            }

            /// A crossing between differences of any size, across any span, is where the
            /// line between them is zero, or between the two x around that.
            #[test]
            fn a_crossing_is_exact_at_full_width(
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

                    // The line is proportional to `before * (end - x) - after * (x - start)`.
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

            /// A sort orders the items as a stable sort by their lines on the shared
            /// interval at `x`, then by their values at its end, worked out exactly, and
            /// sorting again changes nothing.
            #[test]
            fn a_sort_is_a_stable_sort_by_the_shared_lines(
                sums in prop::collection::vec(small_sum(), 0..6),
                x in -30i64..60,
            ) {
                let start = sums.iter().filter_map(|sum| sum.breakpoint_at_or_before(x)).max();
                let end = sums.iter().filter_map(|sum| sum.breakpoint_after(x)).min();

                // The line's value at `x`, times the interval's length, and its value at
                // the end.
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
