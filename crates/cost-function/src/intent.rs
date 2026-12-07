//! Defines what the user wants, and how much they care.

use bitcoin::{Amount, ScriptBuf, TxOut};

use crate::payoff::PayoffCurve;

/// The required information for an output creation intent.
///
/// Corresponds to just the on chain variant of `bitcoin-payment-instructions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixedPaymentInstructions {
    /// Output script the payment must pay to.
    pub script_pubkey: ScriptBuf,
    /// Exact amount the payment must carry.
    pub amount: Amount,
}

/// Something the user wants to happen, which can be realized in potentially more than
/// one way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Pay someone under instructions they supplied, out of band.
    OutputCreation(FixedPaymentInstructions),
}

/// An [`Outcome`] together with a [`PayoffCurve`] determined by the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    pub(crate) inner: Outcome,
    pub(crate) payoff_curve: PayoffCurve,
}

impl Intent {
    /// Build an intent with the payoff curve the user attached to it.
    pub fn new(inner: Outcome, payoff_curve: PayoffCurve) -> Self {
        Intent {
            inner,
            payoff_curve,
        }
    }

    /// What the user wants to happen.
    pub fn outcome(&self) -> &Outcome {
        &self.inner
    }

    /// The output that pays for this intent.
    pub(crate) fn payment_output(&self) -> TxOut {
        match &self.inner {
            Outcome::OutputCreation(instructions) => TxOut {
                value: instructions.amount,
                script_pubkey: instructions.script_pubkey.clone(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn request() -> FixedPaymentInstructions {
        FixedPaymentInstructions {
            script_pubkey: ScriptBuf::from_bytes(vec![0x51]),
            amount: Amount::from_sat(50_000),
        }
    }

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
        .unwrap()
    }

    #[test]
    fn payment_instructions_carry_a_script_and_an_amount() {
        let instructions = request();

        assert_eq!(instructions.amount, Amount::from_sat(50_000));
        assert_eq!(instructions.clone(), instructions);
    }

    #[test]
    fn an_intent_keeps_its_outcome_and_payoff_curve() {
        let start = SystemTime::now();
        let intent = Intent::new(Outcome::OutputCreation(request()), single_peaked(start));

        assert_eq!(intent.outcome(), &Outcome::OutputCreation(request()));
        assert_eq!(intent.payoff_curve, single_peaked(start));
        assert_eq!(intent.clone(), intent);
    }
}
