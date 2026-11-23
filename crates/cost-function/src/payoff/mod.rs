//! What something is worth over time, as a piecewise linear curve.
//!
//! An intent's payoff curve says what realizing it is worth. The privacy terms that the
//! wallet weighs against intents are curves of the same kind, so the curves live in their
//! own module.

use std::time::{Duration, Instant};

use bitcoin::Amount;

/// What realizing an intent is worth over time, as breakpoints on a piecewise linear
/// curve.
///
/// The curve is worth nothing at its start, and each breakpoint says how long after the
/// one before it the curve changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayoffCurve {
    start: Instant,
    breakpoints: Vec<(Duration, Amount)>,
}

/// Why [`PayoffCurve::new`] refused a curve: a mistake in the breakpoints the caller gave.
/// `index` counts the breakpoints from zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayoffCurveError {
    /// The breakpoint comes no time after the point before it, which would give one
    /// instant two amounts.
    ZeroGap { index: usize },
    /// The breakpoint falls beyond what an [`Instant`] can represent.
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
    /// what an [`Instant`] can represent.
    pub fn new(
        start: Instant,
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
    pub fn lines(&self) -> impl Iterator<Item = Line> + '_ {
        let mut point = Point {
            at: self.start,
            worth: Amount::ZERO,
        };

        self.breakpoints.iter().map(move |&(gap, worth)| {
            let next = Point {
                at: point.at + gap,
                worth,
            };
            let line = Line(point, next);

            point = next;

            line
        })
    }

    /// What the intent is worth at `at`.
    pub fn payoff(&self, at: Instant) -> Amount {
        let mut worth = Amount::ZERO;

        for line in self.lines() {
            if at <= line.1.at {
                return line.interpolate(at);
            }

            worth = line.1.worth;
        }

        worth
    }
}

/// What a curve is worth at one instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    /// When the curve is worth this.
    at: Instant,
    /// What it is worth then.
    worth: Amount,
}

/// A straight run of a curve, from one point to the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line(Point, Point);

impl Line {
    /// The straight run between two points, in whichever order they arrive.
    pub fn new(a: Point, b: Point) -> Self {
        if a.at <= b.at { Line(a, b) } else { Line(b, a) }
    }

    /// Where the line sits at `at`, which holds at whichever end `at` lies beyond.
    pub fn interpolate(&self, at: Instant) -> Amount {
        let Line(start, end) = *self;

        // Clamp `at` to the span of the line.
        let at = at.clamp(start.at, end.at);

        let span = end.at.saturating_duration_since(start.at).as_nanos() as i128;
        if span == 0 {
            return end.worth;
        }

        let elapsed = at.saturating_duration_since(start.at).as_nanos() as i128;
        let climb = i128::from(end.worth.to_sat()) - i128::from(start.worth.to_sat());

        Amount::from_sat((i128::from(start.worth.to_sat()) + climb * elapsed / span) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A curve rising to a peak and falling back to nothing: a payment the user gives up
    /// on once the deadline is past.
    fn single_peaked(start: Instant) -> PayoffCurve {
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
        let curve = PayoffCurve::new(Instant::now(), vec![])
            .expect("every gap is positive and the curve ends within the clock's range");

        assert!(curve.breakpoints.is_empty());
    }

    /// The clock counts whole nanoseconds, so two amounts at one instant would make the
    /// curve discontinuous.
    #[test]
    fn a_curve_with_two_breakpoints_at_one_instant_is_refused() {
        let start = Instant::now();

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
        let start = Instant::now();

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

    #[test]
    fn payoff_climbs_and_falls_in_a_straight_line_between_breakpoints() {
        let start = Instant::now();
        let curve = single_peaked(start);

        assert_eq!(curve.payoff(start), Amount::ZERO);
        assert_eq!(
            curve.payoff(start + Duration::from_secs(900)),
            Amount::from_sat(50_000)
        );
        assert_eq!(
            curve.payoff(start + Duration::from_secs(1800)),
            Amount::from_sat(100_000)
        );
        assert_eq!(
            curve.payoff(start + Duration::from_secs(2700)),
            Amount::from_sat(50_000)
        );
    }

    /// Both ends hold, so every instant has an answer.
    #[test]
    fn payoff_outside_the_curve_holds_the_nearer_end() {
        let start = Instant::now();
        let curve = single_peaked(start);

        assert_eq!(curve.payoff(start - Duration::from_secs(600)), Amount::ZERO);
        assert_eq!(
            curve.payoff(start + Duration::from_secs(7200)),
            Amount::ZERO
        );
    }

    /// A curve nobody has decided about is worth nothing whenever you ask.
    #[test]
    fn a_curve_without_breakpoints_is_worth_nothing() {
        let start = Instant::now();
        let curve = PayoffCurve::new(start, vec![])
            .expect("every gap is positive and the curve ends within the clock's range");

        assert_eq!(curve.payoff(start + Duration::from_secs(600)), Amount::ZERO);
    }

    /// The lines a curve is made of, which is what a caller comparing two curves needs.
    #[test]
    fn a_curve_is_made_of_the_lines_between_its_breakpoints() {
        let start = Instant::now();
        let peak = start + Duration::from_secs(1800);
        let over = peak + Duration::from_secs(1800);

        let lines: Vec<Line> = single_peaked(start).lines().collect();

        assert_eq!(
            lines,
            [
                Line(
                    Point {
                        at: start,
                        worth: Amount::ZERO
                    },
                    Point {
                        at: peak,
                        worth: Amount::from_sat(100_000)
                    },
                ),
                Line(
                    Point {
                        at: peak,
                        worth: Amount::from_sat(100_000)
                    },
                    Point {
                        at: over,
                        worth: Amount::ZERO
                    },
                ),
            ]
        );
    }

    /// The flat ends run forever, so they are not lines the curve can hand out.
    #[test]
    fn a_curve_without_breakpoints_has_no_lines() {
        let curve = PayoffCurve::new(Instant::now(), vec![])
            .expect("every gap is positive and the curve ends within the clock's range");

        assert_eq!(curve.lines().count(), 0);
    }

    /// Which end of a line is named first says nothing about the curve it came from.
    #[test]
    fn a_line_runs_from_its_earlier_point_to_its_later_one() {
        let start = Instant::now();
        let early = Point {
            at: start,
            worth: Amount::ZERO,
        };
        let late = Point {
            at: start + Duration::from_secs(60),
            worth: Amount::from_sat(100),
        };
        let halfway = start + Duration::from_secs(30);

        assert_eq!(
            Line::new(early, late).interpolate(halfway),
            Amount::from_sat(50)
        );
        assert_eq!(
            Line::new(late, early).interpolate(halfway),
            Amount::from_sat(50)
        );
    }

    /// Asking past either end is answered by that end, rather than by running the line
    /// on to wherever it would have gone.
    #[test]
    fn a_line_holds_at_the_end_nearest_what_it_is_asked_about() {
        let start = Instant::now();
        let line = Line::new(
            Point {
                at: start,
                worth: Amount::from_sat(100),
            },
            Point {
                at: start + Duration::from_secs(60),
                worth: Amount::from_sat(200),
            },
        );

        assert_eq!(
            line.interpolate(start - Duration::from_secs(60)),
            Amount::from_sat(100)
        );
        assert_eq!(
            line.interpolate(start + Duration::from_secs(600)),
            Amount::from_sat(200)
        );
    }

    #[test]
    fn breakpoints_are_spaced_from_the_one_before_them() {
        let start = Instant::now();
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
