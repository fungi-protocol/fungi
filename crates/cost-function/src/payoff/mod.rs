//! What something is worth over time, as a piecewise linear curve.
//!
//! An intent's payoff curve says what realizing it is worth. The privacy terms that the
//! wallet weighs against intents are curves of the same kind, so the curves live in their
//! own module.

use std::time::{Duration, SystemTime};

use bitcoin::Amount;

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the planner will add payoff curves")
)]
mod formal_sum;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "payoff curves will be piecewise linear curves")
)]
mod piecewise_linear;

use piecewise_linear::{Line, Point};

/// What realizing an intent is worth over time, as breakpoints on a piecewise linear
/// curve.
///
/// The curve is worth nothing at its start, and each breakpoint says how long after the
/// one before it the curve changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayoffCurve {
    start: SystemTime,
    breakpoints: Vec<(Duration, Amount)>,
}

/// Why [`PayoffCurve::new`] refused a curve: a mistake in the breakpoints the caller gave.
/// `index` counts the breakpoints from zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayoffCurveError {
    /// The breakpoint comes no time after the point before it, which would give one
    /// instant two amounts.
    ZeroGap { index: usize },
    /// The breakpoint falls beyond what a [`SystemTime`] can represent.
    Overflow { index: usize },
}

impl PayoffCurve {
    /// A curve worth nothing at `start`, each duration afterwards has some amount associated with it.
    /// At start `start` the payoff is [`Amount::ZERO`]. Each breakpoint is specified in terms of
    /// a [`Duration`] from the previous point, and a payoff `Amount` at that point. After the last
    /// breakpoint the payoff curve is continued with a constant function with the same value as
    /// the last breakpoint.
    ///
    /// Time is counted in whole nanoseconds, so every breakpoint must come strictly after
    /// the point before it: a gap of [`Duration::ZERO`] would give one instant two amounts.
    /// A step is a line one nanosecond long.
    ///
    /// Fails with a [`PayoffCurveError`] if a gap is zero, or if a breakpoint falls beyond
    /// what a [`SystemTime`] can represent.
    pub fn new(
        start: SystemTime,
        breakpoints: impl IntoIterator<Item = (Duration, Amount)>,
    ) -> Result<Self, PayoffCurveError> {
        let breakpoints: Vec<_> = breakpoints.into_iter().collect();

        let mut at = start;
        for (index, &(gap, _)) in breakpoints.iter().enumerate() {
            if gap.is_zero() {
                return Err(PayoffCurveError::ZeroGap { index });
            }

            at = at
                .checked_add(gap)
                .ok_or(PayoffCurveError::Overflow { index })?;
        }

        Ok(PayoffCurve { start, breakpoints })
    }

    /// The straight runs between the curve's breakpoints, in order.
    ///
    /// Before the first breakpoint the curve is worth nothing, and after the last it
    /// holds that line's end forever. Neither run is bounded, so neither is yielded
    /// here.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "comparisons will take the lines of payoff curves")
    )]
    pub(crate) fn lines(&self) -> impl Iterator<Item = Line<SystemTime, Amount>> + '_ {
        let mut point = Point {
            x: self.start,
            y: Amount::ZERO,
        };

        self.breakpoints.iter().map(move |&(gap, worth)| {
            let next = Point {
                x: point.x + gap,
                y: worth,
            };
            let line = Line {
                start: point,
                end: next,
            };

            point = next;

            line
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A curve rising to a peak and falling back to nothing: a payment the user gives up
    /// on once the deadline is past.
    fn single_peaked(start: SystemTime) -> PayoffCurve {
        PayoffCurve::new(
            start,
            vec![
                (Duration::from_secs(1800), Amount::from_sat(100_000)),
                (Duration::from_secs(1800), Amount::ZERO),
            ],
        )
        .expect("every gap is positive and the curve ends within the clock's range")
    }

    /// An intent nobody has decided about yet is worth nothing at every moment, which
    /// needs no breakpoints to say.
    #[test]
    fn a_curve_may_declare_nothing_at_all() {
        let curve = PayoffCurve::new(SystemTime::now(), vec![])
            .expect("every gap is positive and the curve ends within the clock's range");

        assert!(curve.breakpoints.is_empty());
    }

    /// The clock counts whole nanoseconds, so two amounts at one instant would make the
    /// curve discontinuous.
    #[test]
    fn a_curve_with_two_breakpoints_at_one_instant_is_refused() {
        let start = SystemTime::now();

        assert_eq!(
            PayoffCurve::new(start, [(Duration::ZERO, Amount::from_sat(100))]),
            Err(PayoffCurveError::ZeroGap { index: 0 })
        );
        assert_eq!(
            PayoffCurve::new(
                start,
                [
                    (Duration::from_secs(60), Amount::ZERO),
                    (Duration::ZERO, Amount::from_sat(100)),
                ],
            ),
            Err(PayoffCurveError::ZeroGap { index: 1 })
        );
    }

    #[test]
    fn a_curve_whose_end_the_clock_cannot_represent_is_refused() {
        let start = SystemTime::now();

        assert_eq!(
            PayoffCurve::new(start, [(Duration::MAX, Amount::ZERO)]),
            Err(PayoffCurveError::Overflow { index: 0 })
        );
        assert_eq!(
            PayoffCurve::new(
                start,
                [
                    (Duration::from_secs(60), Amount::ZERO),
                    (Duration::MAX, Amount::ZERO),
                ],
            ),
            Err(PayoffCurveError::Overflow { index: 1 })
        );
    }

    /// The lines a curve is made of, which is what a caller comparing two curves needs.
    #[test]
    fn a_curve_is_made_of_the_lines_between_its_breakpoints() {
        let start = SystemTime::now();
        let peak = start + Duration::from_secs(1800);
        let over = peak + Duration::from_secs(1800);

        let point = |x, y| Point { x, y };

        let lines: Vec<_> = single_peaked(start).lines().collect();

        assert_eq!(
            lines,
            [
                Line {
                    start: point(start, Amount::ZERO),
                    end: point(peak, Amount::from_sat(100_000)),
                },
                Line {
                    start: point(peak, Amount::from_sat(100_000)),
                    end: point(over, Amount::ZERO),
                },
            ]
        );
    }

    /// The flat ends run forever, so they are not lines the curve can hand out.
    #[test]
    fn a_curve_without_breakpoints_has_no_lines() {
        let curve = PayoffCurve::new(SystemTime::now(), vec![])
            .expect("every gap is positive and the curve ends within the clock's range");

        assert_eq!(curve.lines().count(), 0);
    }

    #[test]
    fn breakpoints_are_spaced_from_the_one_before_them() {
        let start = SystemTime::now();
        let curve = single_peaked(start);

        assert_eq!(
            curve.breakpoints,
            [
                (Duration::from_secs(1800), Amount::from_sat(100_000)),
                (Duration::from_secs(1800), Amount::ZERO),
            ]
        );
        assert_eq!(curve.clone(), curve);
    }
}
