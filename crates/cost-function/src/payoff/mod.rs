//! Piecewise linear payoff curves over time.
//!
//! Time-dependent terms in the cost function—such as the payoff of realizing an
//! [`Intent`](crate::intent::Intent) and time-dependent privacy terms—are modeled as
//! piecewise linear functions of time.

use std::time::{Duration, SystemTime};

use bitcoin::Amount;

/// A continuous piecewise linear function from [`SystemTime`] to [`Amount`].
///
/// Payoff is [`Amount::ZERO`] at and before `start`, interpolates linearly from
/// `(start, Amount::ZERO)` through each breakpoint, and remains constant at the last
/// breakpoint's amount thereafter (or [`Amount::ZERO`] everywhere if there are no
/// breakpoints).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayoffCurve {
    start: SystemTime,
    breakpoints: Vec<(Duration, Amount)>,
}

/// Error returned by [`PayoffCurve::new`], with the zero-based `index` of the offending
/// breakpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayoffCurveError {
    /// The breakpoint at `index` has a [`Duration::ZERO`] gap.
    ZeroGap { index: usize },
    /// Adding the gap at `index` overflows [`SystemTime`].
    Overflow { index: usize },
}

impl PayoffCurve {
    /// Constructs a curve anchored at `(start, Amount::ZERO)`.
    ///
    /// Each item in `breakpoints` gives a strictly positive [`Duration`] after the
    /// previous point (`start` for the first item) and the [`Amount`] at that timestamp.
    ///
    /// Every `Duration` must be non-zero so breakpoint timestamps are strictly
    /// increasing and the curve is continuous. Because [`Duration`] has 1-nanosecond
    /// resolution, a step change can be represented with a gap of
    /// `Duration::from_nanos(1)`.
    ///
    /// # Errors
    ///
    /// Returns [`PayoffCurveError::ZeroGap`] if any gap is [`Duration::ZERO`], or
    /// [`PayoffCurveError::Overflow`] if adding a gap overflows [`SystemTime`].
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

    /// Returns the line segments of the curve in chronological order, starting from
    /// `(start, Amount::ZERO)`.
    ///
    /// A curve with `k` breakpoints yields `k` segments. The constant `Amount::ZERO` ray
    /// before `start` and the constant ray after the last breakpoint are unbounded and
    /// are not yielded.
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
}

/// A timestamped payoff on a [`PayoffCurve`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    at: SystemTime,
    worth: Amount,
}

/// A line segment between two points in chronological order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line(Point, Point);

impl Line {
    /// Returns the line segment connecting `a` and `b`, ordered from earlier to later.
    pub fn new(a: Point, b: Point) -> Self {
        if a.at <= b.at { Line(a, b) } else { Line(b, a) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn single_peaked(start: SystemTime) -> PayoffCurve {
        PayoffCurve::new(
            start,
            vec![
                (Duration::from_secs(1800), Amount::from_sat(100_000)),
                (Duration::from_secs(1800), Amount::ZERO),
            ],
        )
        .unwrap()
    }

    #[test]
    fn empty_breakpoints_produce_empty_curve() {
        let curve = PayoffCurve::new(SystemTime::now(), []).unwrap();

        assert!(curve.breakpoints.is_empty());
        assert_eq!(curve.lines().count(), 0);
    }

    #[test]
    fn zero_gap_is_rejected_with_breakpoint_index() {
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
    fn overflowing_timestamp_is_rejected_with_breakpoint_index() {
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

    #[test]
    fn lines_start_at_zero_and_connect_breakpoints() {
        let start = SystemTime::now();
        let peak = start + Duration::from_secs(1800);
        let over = peak + Duration::from_secs(1800);

        let curve = single_peaked(start);
        let lines: Vec<Line> = curve.lines().collect();

        assert_eq!(
            lines,
            [
                Line(
                    Point {
                        at: start,
                        worth: Amount::ZERO,
                    },
                    Point {
                        at: peak,
                        worth: Amount::from_sat(100_000),
                    },
                ),
                Line(
                    Point {
                        at: peak,
                        worth: Amount::from_sat(100_000),
                    },
                    Point {
                        at: over,
                        worth: Amount::ZERO,
                    },
                ),
            ]
        );
        assert_eq!(curve.clone(), curve);
    }

    #[test]
    fn line_new_orders_endpoints_chronologically() {
        let start = SystemTime::now();
        let early = Point {
            at: start,
            worth: Amount::ZERO,
        };
        let late = Point {
            at: start + Duration::from_secs(60),
            worth: Amount::from_sat(100),
        };
        assert_eq!(Line::new(late, early), Line::new(early, late));
    }
}
