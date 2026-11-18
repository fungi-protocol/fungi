//! Formal sums of piecewise linear curves.

use std::{collections::BTreeMap, ops::Neg};

use super::piecewise_linear::{Coordinate, PiecewiseLinearCurve};

pub(crate) mod comparison;

/// A formal sum of piecewise linear curves with x coordinates of type `X` and y coordinates
/// of type `Y`. It represents a pointwise sum of the given curves.
///
/// Piecewise linear curves with integer coordinates are not closed under pointwise sum.
/// For example: $[(0, 0), (2, 1)] + [(0, 0), (1, 1), (2, 1)] = [(0, 0), (1, 1.5), (2, 2)]$,
/// cannot be represented with integer coordinates, even though the summands can.
///
/// This formal sum representation avoids computing the rational y coordinates of these
/// breakpoints, which respects associativity (which floats lack) and commutativity without
/// relying on bigints or bigrats. Internally, approximation of the y coordinates is still
/// used to support certain operations, but not for the representation, and these
/// approximations are not exposed in the public API.
///
/// Instead of evaluation at a particular x coordinate, the supported operations are:
/// - Sorting a list of items according to the evaluation, at some x coordinate, of
///   associated formal sums. At every x coordinate there is always a well defined
///   weak ordering. Note that pairwise comparison at a point is not sufficient
///   because the relation defined by pairwise comparison is not guaranteed to
///   respect transitivity. [`sort_at`](comparison::sort_at) does this.
/// - For a pair of formal sums $f$ and $g$, a lower bound $\underline{x}$, and a set of
///   orderings (a subset of less, equal and greater), solving for the smallest x coordinate
///   satisfying $\underline{x} \leq x$ at which the ordering of $f(x)$ and $g(x)$ is in that set.
///
/// When adding a curve and its negation (the curve with every y coordinate negated), these
/// terms cancel. Adding a curve whose negation is already a term in the formal sum removes
/// the negation instead. The additive identity is $f(x) = 0$, which is represented as an
/// empty formal sum.
///
/// Although [`PiecewiseLinearCurve`] are canonicalized, their formal sums are not, for
/// example let $f(x) = 1$, $g(x) = 2$, and $h(x) = 3$, although $f + g = h$, the formal sum
/// $f \oplus g$ is distinct from $h$, and merely equivalent to it.
///
/// The implementation assumes that a sum holds only a small number of terms, and is not
/// intended to scale to many terms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FormalSum<X, Y> {
    /// The [`PiecewiseLinearCurve`] terms of the sum.
    ///
    /// Sorted, based on `PiecewiseLinearCurve`'s `Ord`. No term is zero, and no term is the
    /// negation of another term.
    terms: Vec<PiecewiseLinearCurve<X, Y>>,

    /// The multiset union of the x coordinates of the breakpoints of the non-constant
    /// terms, represented as a multiplicity function.
    breakpoints: BTreeMap<X, usize>,
}

impl<X: Coordinate + Default, Y: Coordinate<Product = X::Product> + Default + Neg<Output = Y>>
    FormalSum<X, Y>
{
    pub(crate) fn zero() -> Self {
        FormalSum {
            terms: Vec::new(),
            breakpoints: BTreeMap::new(),
        }
    }

    /// Whether the sum is a formal 0. A nonzero formal sum can still be equivalent to
    /// $f(x) = 0$, for example $[(0, 0), (2, 2)] + [(0, 0), (1, -1)] + [(1, 0), (2, -1)]$.
    pub(crate) fn is_zero(&self) -> bool {
        self.terms.is_empty()
    }

    /// The curves which are the terms of the sum, in no particular order.
    pub(crate) fn terms(&self) -> impl Iterator<Item = &PiecewiseLinearCurve<X, Y>> {
        self.terms.iter()
    }

    /// The x coordinates of the sum's breakpoints, in increasing order.
    pub(crate) fn breakpoints(&self) -> impl Iterator<Item = X> + '_ {
        self.breakpoints.keys().copied()
    }

    /// Adds `curve` to the sum, or removes its negation if that is present.
    pub(crate) fn add_curve(&mut self, curve: PiecewiseLinearCurve<X, Y>) {
        if curve.is_zero() {
            return;
        }

        if let Ok(index) = self.terms.binary_search(&curve.negated()) {
            let removed = self.terms.remove(index);
            self.count_breakpoints(&removed, Removed);

            return;
        }

        self.count_breakpoints(&curve, Added);
        let index = self.terms.partition_point(|held| *held <= curve);
        self.terms.insert(index, curve);
    }

    /// Adds every curve of `other`, cancelling terms that differ only in their sign.
    pub(crate) fn add_sum(&mut self, other: FormalSum<X, Y>) {
        for curve in other.terms {
            self.add_curve(curve);
        }
    }

    /// Counts the breakpoints of a curve that was added or removed. A constant has none
    /// to count.
    fn count_breakpoints(&mut self, curve: &PiecewiseLinearCurve<X, Y>, change: Change) {
        let points = curve.breakpoints();
        if points.len() < 2 {
            return;
        }

        for point in points {
            match change {
                Added => *self.breakpoints.entry(point.x).or_default() += 1,

                Removed => {
                    let count = self
                        .breakpoints
                        .get_mut(&point.x)
                        .expect("a curve the sum held counted its breakpoints");
                    *count -= 1;
                    if *count == 0 {
                        self.breakpoints.remove(&point.x);
                    }
                }
            }
        }
    }
}

/// Whether a curve's breakpoints are being counted in or out.
#[derive(Clone, Copy)]
enum Change {
    Added,
    Removed,
}
use Change::{Added, Removed};

/// The sum of one curve.
impl<X: Coordinate + Default, Y: Coordinate<Product = X::Product> + Default + Neg<Output = Y>>
    From<PiecewiseLinearCurve<X, Y>> for FormalSum<X, Y>
{
    fn from(curve: PiecewiseLinearCurve<X, Y>) -> Self {
        let mut sum = FormalSum::zero();
        sum.add_curve(curve);

        sum
    }
}

impl<X: Coordinate + Default, Y: Coordinate<Product = X::Product> + Default + Neg<Output = Y>>
    FromIterator<PiecewiseLinearCurve<X, Y>> for FormalSum<X, Y>
{
    fn from_iter<I: IntoIterator<Item = PiecewiseLinearCurve<X, Y>>>(curves: I) -> Self {
        let mut sum = FormalSum::zero();
        for curve in curves {
            sum.add_curve(curve);
        }

        sum
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A curve on integer axes, as for whole nanoseconds and whole satoshis.
    type Curve = PiecewiseLinearCurve<i64, i64>;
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

    fn sum_of(curves: impl IntoIterator<Item = Curve>) -> Sum {
        curves.into_iter().collect()
    }

    fn sorted(sum: &Sum) -> Vec<Curve> {
        let mut curves: Vec<_> = sum.terms().cloned().collect();
        curves.sort();

        curves
    }

    /// Recomputes the breakpoint multiplicities from the non-constant terms of `sum`.
    fn counted(sum: &Sum) -> BTreeMap<i64, usize> {
        let mut counts = BTreeMap::new();
        for curve in sum.terms().filter(|curve| curve.breakpoints().len() > 1) {
            for point in curve.breakpoints() {
                *counts.entry(point.x).or_default() += 1;
            }
        }

        counts
    }

    mod unit {
        use super::*;

        #[test]
        fn addition_is_commutative_and_associative() {
            let [a, b, c] = [
                curve(0, [(10, 4)]),
                curve(3, [(1, -2), (5, 7)]),
                constant(-6),
            ];

            assert_eq!(
                sum_of([a.clone(), b.clone()]),
                sum_of([b.clone(), a.clone()])
            );

            let mut left = sum_of([a.clone(), b.clone()]);
            left.add_curve(c.clone());
            let mut right = Sum::from(a.clone());
            right.add_sum(sum_of([b.clone(), c.clone()]));
            assert_eq!(left, right);
        }

        /// Curves are collected, never combined: `1 + 2` is not the sum of the single
        /// constant 3.
        #[test]
        fn a_sum_keeps_every_curve_it_adds() {
            let sum = sum_of([constant(2), constant(1), constant(2)]);

            assert_eq!(sorted(&sum), [constant(1), constant(2), constant(2)]);
            assert_ne!(sum_of([constant(1), constant(2)]), Sum::from(constant(3)));
        }

        /// The order the curves are added in is forgotten: only which curves, and how often.
        #[test]
        fn sums_are_equal_when_they_hold_the_same_curves_as_often() {
            let [one, two] = [constant(1), constant(2)];

            assert_eq!(
                sum_of([one.clone(), two.clone(), one.clone()]),
                sum_of([two.clone(), one.clone(), one.clone()])
            );
            assert_ne!(
                sum_of([one.clone(), one.clone(), two.clone()]),
                sum_of([one.clone(), two.clone(), two.clone()])
            );
            assert_ne!(sum_of([one.clone(), one.clone()]), Sum::from(one));
        }

        #[test]
        fn a_curve_and_its_negation_cancel() {
            let [f, g] = [curve(0, [(2, 1)]), curve(3, [(1, -2), (5, 7)])];

            assert_eq!(
                sum_of([f.clone(), g.clone(), g.negated()]),
                Sum::from(f.clone())
            );
            assert_eq!(
                sum_of([f.negated(), g.clone(), f.clone()]),
                Sum::from(g.clone())
            );
            assert_eq!(sum_of([f.clone(), f.negated()]), Sum::zero());

            // Only one copy cancels each time.
            let mut twice = sum_of([f.clone(), f.clone()]);
            twice.add_curve(f.negated());
            assert_eq!(twice, Sum::from(f.clone()));
            twice.add_curve(f.negated());
            assert!(twice.is_zero());
        }

        #[test]
        fn adding_zero_changes_nothing() {
            let sum = sum_of([constant(4), constant(5)]);

            let mut more = sum.clone();
            more.add_sum(Sum::zero());
            more.add_curve(Curve::new([]).unwrap());
            more.add_curve(Curve::new([(1, 0), (5, 0)]).unwrap());
            assert_eq!(more, sum);

            assert!(Sum::zero().is_zero());
            assert!(Sum::from(Curve::new([]).unwrap()).is_zero());
            assert!(!sum.is_zero());
        }

        /// A constant's breakpoint is at x = 0 whatever x it was given at, so constants
        /// given at different x cancel.
        #[test]
        fn constants_given_at_different_x_cancel() {
            let one = Curve::new([(3, 1)]).unwrap();
            let minus_one = Curve::new([(5, -1), (7, -1)]).unwrap();

            assert!(sum_of([one, minus_one]).is_zero());
        }

        /// `[(0, 0), (2, 2)] + [(0, 0), (1, -1)] + [(1, 0), (2, -1)]` is zero everywhere, but
        /// no term is the negation of another, so it is not a formal 0.
        #[test]
        fn a_sum_can_be_zero_everywhere_without_being_a_formal_zero() {
            let sum = sum_of([
                Curve::new([(0, 0), (2, 2)]).unwrap(),
                Curve::new([(0, 0), (1, -1)]).unwrap(),
                Curve::new([(1, 0), (2, -1)]).unwrap(),
            ]);

            assert!(!sum.is_zero());
            assert_eq!(sum.terms().count(), 3);
        }

        /// `[(1, 0), (3, 1)] + [(1, 0), (2, 1)]` is worth 1.5 at 2, which no integer
        /// breakpoint can say, so the sum keeps both curves, and its breakpoints are where
        /// either curve has one. A constant adds none.
        #[test]
        fn a_sum_has_breakpoints_where_any_of_its_curves_does() {
            let one = Curve::new([(1, 0), (3, 1)]).unwrap();
            let other = Curve::new([(1, 0), (2, 1)]).unwrap();
            let mut sum = sum_of([one.clone(), other.clone()]);

            assert_eq!(sum.breakpoints().collect::<Vec<_>>(), [1, 2, 3]);
            assert_eq!(sorted(&sum), [other.clone(), one.clone()]);

            sum.add_curve(constant(4));
            assert_eq!(sum.breakpoints().collect::<Vec<_>>(), [1, 2, 3]);

            sum.add_curve(one.negated());
            assert_eq!(sum.breakpoints().collect::<Vec<_>>(), [1, 2]);

            sum.add_curve(other.negated());
            assert_eq!(sum.breakpoints().count(), 0);
            assert_eq!(sum, Sum::from(constant(4)));
        }
    }

    mod property {
        use proptest::prelude::*;

        use super::*;

        /// A curve with a few breakpoints, small enough that sums of them often share x
        /// coordinates, and often hold a curve and its negation.
        fn small_curve() -> impl Strategy<Value = Curve> {
            (-5..5i64, prop::collection::vec((1..3i64, -2..3i64), 0..3))
                .prop_map(|(start, points)| curve(start, points))
        }

        /// Curves to add, each marked to be negated or not.
        fn signed_curves() -> impl Strategy<Value = Vec<(Curve, bool)>> {
            prop::collection::vec((small_curve(), any::<bool>()), 0..8)
        }

        fn apply(curves: &[(Curve, bool)]) -> Sum {
            curves
                .iter()
                .map(|(curve, negate)| {
                    if *negate {
                        curve.negated()
                    } else {
                        curve.clone()
                    }
                })
                .collect()
        }

        proptest! {
            /// However curves are added and cancelled, the breakpoint counts are exactly
            /// those of the curves held, with no count of zero.
            #[test]
            fn breakpoints_follow_the_curves(curves in signed_curves()) {
                let sum = apply(&curves);

                prop_assert_eq!(&sum.breakpoints, &counted(&sum));
                prop_assert!(sum.breakpoints.values().all(|&count| count > 0));
            }

            /// No sum holds a curve together with its negation, or zero.
            #[test]
            fn a_sum_is_minimal(curves in signed_curves()) {
                let sum = apply(&curves);

                for curve in sum.terms() {
                    prop_assert!(!curve.is_zero());
                    prop_assert!(!sum.terms().any(|other| *other == curve.negated()));
                }
            }

            /// The order of addition is forgotten.
            #[test]
            fn adding_in_any_order_gives_the_same_sum(
                (curves, shuffled) in signed_curves().prop_flat_map(|curves| {
                    let shuffled = Just(curves.clone()).prop_shuffle();
                    (Just(curves), shuffled)
                })
            ) {
                prop_assert_eq!(apply(&curves), apply(&shuffled));
            }

            /// `f + g - g` is `f`, curve for curve, and its breakpoints are those of `f`.
            #[test]
            fn adding_and_cancelling_a_sum_changes_nothing(
                f in signed_curves(),
                g in signed_curves(),
            ) {
                let (f, g) = (apply(&f), apply(&g));

                let mut sum = f.clone();
                sum.add_sum(g.clone());
                for curve in g.terms() {
                    sum.add_curve(curve.negated());
                }

                prop_assert_eq!(sum, f);
            }
        }
    }
}
