//! Defines what the user wants, and how much they care.

use bitcoin::{Amount, OutPoint, ScriptBuf, TxOut};

use crate::payoff::PayoffCurve;

/// A payment to a single output.
///
/// Corresponds to just the on chain variant of `bitcoin-payment-instructions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixedPaymentInstructions {
    /// Output script the payment must pay to.
    pub script_pubkey: ScriptBuf,
    /// Exact amount the payment must carry.
    pub amount: Amount,
}

/// Coins the user wants spent and outputs they want created, as part of whatever
/// transaction realizes the intent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OnChainOperation {
    /// Inputs that have to be spent to perform the operation.
    pub spent_inputs: Vec<OutPoint>,
    /// Outputs that have to be created.
    pub created_outputs: Vec<TxOut>,
}

impl From<FixedPaymentInstructions> for OnChainOperation {
    fn from(instructions: FixedPaymentInstructions) -> Self {
        OnChainOperation {
            spent_inputs: vec![],
            created_outputs: vec![TxOut {
                value: instructions.amount,
                script_pubkey: instructions.script_pubkey,
            }],
        }
    }
}

/// Something the user wants to happen, which can be realized in potentially more than
/// one way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Spend some inputs and create some outputs.
    OnChainOperation(OnChainOperation),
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

    /// The outputs this intent creates.
    pub(crate) fn payment_outputs(&self) -> Vec<TxOut> {
        let Outcome::OnChainOperation(operation) = &self.inner;
        operation.created_outputs.clone()
    }

    /// Inputs that have to be spent to satisfy the intent.
    pub(crate) fn must_spend_inputs(&self) -> &[OutPoint] {
        let Outcome::OnChainOperation(operation) = &self.inner;
        &operation.spent_inputs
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
    fn payment_instructions_convert_into_an_operation_creating_their_output() {
        assert_eq!(
            OnChainOperation::from(request()),
            OnChainOperation {
                spent_inputs: vec![],
                created_outputs: vec![TxOut {
                    value: Amount::from_sat(50_000),
                    script_pubkey: ScriptBuf::from_bytes(vec![0x51]),
                }],
            }
        );
    }

    #[test]
    fn an_intent_keeps_its_outcome_and_payoff_curve() {
        let start = SystemTime::now();
        let outcome = Outcome::OnChainOperation(request().into());
        let intent = Intent::new(outcome.clone(), single_peaked(start));

        assert_eq!(intent.outcome(), &outcome);
        assert_eq!(intent.payoff_curve, single_peaked(start));
        assert_eq!(intent.clone(), intent);
    }
}
