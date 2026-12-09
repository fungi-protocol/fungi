//! Self-spend strategy.

use bitcoin::{Amount, FeeRate, ScriptBuf, TxOut, Weight};
pub mod single_output;

use crate::blockspace::KnowsWeight;
use crate::selection::InputSelection;

/// The values of the self-spend outputs a `SelfSpendSelector` decided to create.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelfSpendSelection(Vec<Amount>);

/// Self-spend selection strategy.
pub trait SelfSpendSelector: crate::sealed::Sealed {
    type Error;

    fn select(&self, request: &InputSelection) -> Result<SelfSpendSelection, Self::Error>;
}

/// The wallet's source of self-spend scriptpubkeys.
///
/// Reports what a self-spend output will cost before any scriptpubkey is assigned, so it can
/// be priced without deriving an address for a transaction that may never be broadcast.
pub trait ScriptpubkeyAssigner {
    type Error;
    /// Weight a self-spend output adds to a transaction.
    fn output_weight(&self) -> Weight;

    /// Weight of the scriptSig and witness that will spend a self-spend output.
    fn satisfaction_weight(&self) -> Weight;

    /// Smallest value relay policy accepts for a self-spend output.
    fn dust(&self) -> Amount;

    /// Assign a scriptpubkey to each self-spend output.
    fn assign_scriptpubkey(
        &self,
        outputs: &[OutputWithoutScriptpubkey],
    ) -> Result<Vec<ScriptBuf>, Self::Error>;

    fn to_txouts(&self, outputs: &[OutputWithoutScriptpubkey]) -> Result<Vec<TxOut>, Self::Error> {
        let scriptpubkeys = self.assign_scriptpubkey(outputs)?;
        assert_eq!(outputs.len(), scriptpubkeys.len());
        Ok(scriptpubkeys
            .into_iter()
            .zip(outputs)
            .map(|(scriptpubkey, output)| TxOut {
                value: output.value,
                script_pubkey: scriptpubkey,
            })
            .collect())
    }
}

/// A self-spend output, with everything but its scriptpubkey.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputWithoutScriptpubkey {
    pub(crate) value: Amount,
    /// Weight the output adds to the transaction.
    pub(crate) weight: Weight,
    /// Weight of the scriptSig and witness that will spend it.
    pub(crate) satisfaction_weight: Weight,
    /// Smallest value relay policy accepts for it.
    pub(crate) dust: Amount,
}

impl KnowsWeight for OutputWithoutScriptpubkey {
    fn weight(&self) -> Weight {
        self.weight
    }
}

/// Turns an [`InputSelection`]'s surplus into self-spend outputs, priced by a
/// [`ScriptpubkeyAssigner`] without assigning scriptpubkeys.
///
/// Each self-spend output pays the fee for its own blockspace out of its value. A self-spend
/// output left below its dust value is dropped, so its value goes to the fee.
pub struct SelfSpendStrategy<S, A> {
    selector: S,
    assigner: A,
}

impl<S: SelfSpendSelector, A: ScriptpubkeyAssigner> SelfSpendStrategy<S, A> {
    pub fn new(selector: S, assigner: A) -> Self {
        Self { selector, assigner }
    }

    pub(crate) fn self_spend_outputs(
        &self,
        request: &InputSelection,
        feerate: FeeRate,
    ) -> Result<Vec<OutputWithoutScriptpubkey>, S::Error> {
        let SelfSpendSelection(values) = self.selector.select(request)?;

        Ok(values
            .into_iter()
            .filter_map(|value| {
                let mut output = OutputWithoutScriptpubkey {
                    value,
                    weight: self.assigner.output_weight(),
                    satisfaction_weight: self.assigner.satisfaction_weight(),
                    dust: self.assigner.dust(),
                };
                output.value = value
                    .checked_sub(output.fee(feerate))
                    .filter(|value| *value >= output.dust)?;
                Some(output)
            })
            .collect())
    }

    /// Gives `outputs` their scriptpubkeys, once the transaction is going ahead.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "nothing assigns self-spend scriptpubkeys yet")
    )]
    pub(crate) fn assign(
        &self,
        outputs: &[OutputWithoutScriptpubkey],
    ) -> Result<Vec<TxOut>, A::Error> {
        self.assigner.to_txouts(outputs)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use bitcoin::{ScriptBuf, TxOut};
    use std::convert::Infallible;

    fn op_true() -> ScriptBuf {
        ScriptBuf::from_bytes(vec![0x51])
    }

    /// Prices self-spend outputs as if paid to [`op_true`]: 40 WU, so 10 sats to create at
    /// 1 sat/vB, a dust value of 474 sats, and nothing to satisfy.
    pub(crate) struct DummySPKAssigner;

    impl ScriptpubkeyAssigner for DummySPKAssigner {
        type Error = Infallible;

        fn output_weight(&self) -> Weight {
            let output = TxOut {
                value: Amount::ZERO,
                script_pubkey: op_true(),
            };
            output.weight()
        }

        fn satisfaction_weight(&self) -> Weight {
            Weight::ZERO
        }

        fn dust(&self) -> Amount {
            op_true().minimal_non_dust()
        }

        fn assign_scriptpubkey(
            &self,
            outputs: &[OutputWithoutScriptpubkey],
        ) -> Result<Vec<ScriptBuf>, Infallible> {
            Ok(vec![op_true(); outputs.len()])
        }
    }

    /// A self-spend output priced by [`DummySPKAssigner`], worth `sats`.
    fn output(sats: u64) -> OutputWithoutScriptpubkey {
        OutputWithoutScriptpubkey {
            value: Amount::from_sat(sats),
            weight: Weight::from_wu(40),
            satisfaction_weight: Weight::ZERO,
            dust: Amount::from_sat(474),
        }
    }

    fn self_spend_outputs(surplus: u64) -> Result<Vec<OutputWithoutScriptpubkey>, Infallible> {
        let strategy = SelfSpendStrategy::new(
            single_output::SingleOutputSelfSpendSelector,
            DummySPKAssigner,
        );
        let request = InputSelection {
            selected_inputs: vec![],
            surplus: Amount::from_sat(surplus),
        };

        strategy.self_spend_outputs(&request, FeeRate::from_sat_per_vb(1).unwrap())
    }

    #[test]
    fn a_self_spend_output_left_at_its_dust_value_after_its_fee_is_kept() {
        assert_eq!(self_spend_outputs(484), Ok(vec![output(474)]));
    }

    #[test]
    fn a_self_spend_output_pushed_below_its_dust_value_by_its_fee_is_dropped() {
        assert_eq!(self_spend_outputs(483), Ok(vec![]));
    }

    #[test]
    fn assigning_pays_each_output_its_value_at_its_scriptpubkey() {
        let strategy = SelfSpendStrategy::new(
            single_output::SingleOutputSelfSpendSelector,
            DummySPKAssigner,
        );
        let txout = |sats| TxOut {
            value: Amount::from_sat(sats),
            script_pubkey: op_true(),
        };

        assert_eq!(
            strategy.assign(&[output(474), output(500)]),
            Ok(vec![txout(474), txout(500)])
        );
    }
}
