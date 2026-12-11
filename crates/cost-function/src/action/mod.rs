//! Steps the wallet takes to construct a transaction.

use bitcoin::{Amount, OutPoint, SignedAmount, TxOut};

use crate::self_spend::OutputWithoutScriptpubkey;
use crate::wallet::Utxo;

/// One step in constructing a transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Spend a coin the wallet holds.
    // TODO: nsequence must match wallet preferences and should be consistent across the
    // whole collaborative session.
    Input(Utxo),
    /// Add an output to the transaction.
    Output(TxOut),
    /// Add an output that pays back to the wallet.
    SelfSpendOutput(OutputWithoutScriptpubkey),
    /// Sign the input that spends this coin.
    #[allow(dead_code, reason = "nothing constructs a sign action yet")]
    Sign(OutPoint),
    /// Broadcast the signed transaction.
    #[allow(dead_code, reason = "nothing constructs a broadcast action yet")]
    Broadcast,
}

/// Actions without a known time of execution
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnSequencedActions(pub(crate) Vec<Action>);

/// What the payments and the fee take out of the wallet. I.e. the value of the coins
/// spent, minus the value of the self-spend outputs paid back.
///
/// # Errors
///
/// [`Overflow`] if any value, or a sum of them, overflows a [`SignedAmount`].
pub(crate) fn objective_cost(
    spent: &[Utxo],
    self_spend_outputs: &[OutputWithoutScriptpubkey],
) -> Result<SignedAmount, Overflow> {
    let spent = sum(spent.iter().map(|coin| coin.value))?;
    let self_spend_outputs = sum(self_spend_outputs.iter().map(|output| output.value))?;
    spent.checked_sub(self_spend_outputs).ok_or(Overflow)
}

/// An amount, or a sum of amounts, overflows a [`SignedAmount`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Overflow;

fn sum(mut values: impl Iterator<Item = Amount>) -> Result<SignedAmount, Overflow> {
    values.try_fold(SignedAmount::ZERO, |sum, value| {
        sum.checked_add(value.to_signed().map_err(|_| Overflow)?)
            .ok_or(Overflow)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::{OutPoint, Txid, Weight, hashes::Hash};

    /// A coin of each value in `spent` and a self-spend output of each value in
    /// `self_spend_outputs`, priced.
    fn cost(spent: &[u64], self_spend_outputs: &[u64]) -> Result<SignedAmount, Overflow> {
        let spent: Vec<Utxo> = spent
            .iter()
            .zip(0..)
            .map(|(&sats, vout)| {
                Utxo::new(
                    OutPoint::new(Txid::all_zeros(), vout),
                    Amount::from_sat(sats),
                    Weight::ZERO,
                )
            })
            .collect();
        let self_spend_outputs: Vec<OutputWithoutScriptpubkey> = self_spend_outputs
            .iter()
            .map(|&sats| OutputWithoutScriptpubkey {
                value: Amount::from_sat(sats),
                weight: Weight::ZERO,
                satisfaction_weight: Weight::ZERO,
                dust: Amount::ZERO,
            })
            .collect();
        objective_cost(&spent, &self_spend_outputs)
    }

    #[test]
    fn nothing_spent_and_nothing_returned_costs_nothing() {
        assert_eq!(cost(&[], &[]), Ok(SignedAmount::ZERO));
    }

    /// A 100,000 sat coin pays 30,000 sat to someone else and 1,000 sat to the miner,
    /// and 69,000 sat comes back as a self-spend output.
    #[test]
    fn cost_is_what_the_spent_coins_were_worth_less_the_self_spend_outputs() {
        assert_eq!(
            cost(&[100_000], &[69_000]),
            Ok(SignedAmount::from_sat(31_000))
        );
    }

    /// Two coins together are worth more than a [`SignedAmount`] holds.
    #[test]
    fn spent_coins_worth_more_than_a_signed_amount_holds_cannot_be_priced() {
        assert_eq!(cost(&[1 << 62, 1 << 62], &[]), Err(Overflow));
    }
}
