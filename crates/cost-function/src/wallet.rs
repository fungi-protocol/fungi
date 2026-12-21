//! What the wallet owns, and what it has been asked to do.

use bitcoin::{Amount, FeeRate, OutPoint, TxOut, Weight};
use rand::RngCore;
use std::collections::{BTreeMap, HashSet};

use crate::action::UnSequencedActions;
use crate::decision_space::DecisionSpace;
use crate::decision_tree::{DecisionTree, Leaf};
use crate::intent::Intent;
use crate::queue::Queue;
use crate::selection::{CoinSelector, FundingRequest};
use crate::self_spend::{ScriptpubkeyAssigner, SelfSpendSelector, SelfSpendStrategy};

/// A coin the wallet can spend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Utxo {
    pub(crate) outpoint: OutPoint,
    pub(crate) value: Amount,
    pub(crate) satisfaction_weight: Weight,
}

impl Utxo {
    /// `satisfaction_weight` is the weight of the scriptSig and witness that spend this
    /// coin, excluding the outpoint and nsequence.
    ///
    /// It must account for the witness element count, even for a legacy input, whose empty
    /// witness still consumes 1 weight unit in a segwit transaction.
    /// [`bitcoin::transaction::InputWeightPrediction::weight`] leaves that count out for
    /// legacy inputs, so 1 WU should be added to those estimates.
    pub fn new(outpoint: OutPoint, value: Amount, satisfaction_weight: Weight) -> Self {
        Utxo {
            outpoint,
            value,
            satisfaction_weight,
        }
    }
}

/// The coins a wallet holds, as it reports them.
pub trait UtxoSnapshot {
    /// Every coin, in no particular order. No validation on the utxos
    /// returned from the wallet. Call [`Self::iter_deduped`] to get the unspent coins with duplicates removed.
    fn iter(&self) -> impl Iterator<Item = Utxo>;

    /// Every unspent output, in no particular order. With duplicates removed.
    fn iter_deduped(&self) -> impl Iterator<Item = Utxo> {
        let mut seen = HashSet::new();
        self.iter().filter(move |utxo| seen.insert(utxo.outpoint))
    }
}

/// What the wallet owns and what it has been asked to do, at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalletStateSnapshot<Q, U> {
    utxo_snapshot: U,
    queue: Q,
}

impl<Q: Queue, U: UtxoSnapshot> WalletStateSnapshot<Q, U> {
    /// The coins the wallet holds, together with the queue of intents it has yet to satisfy.
    pub fn new(utxo_snapshot: U, queue: Q) -> Self {
        WalletStateSnapshot {
            utxo_snapshot,
            queue,
        }
    }

    /// The actions that realize the queue: funded by `selector`, with self-spend outputs from
    /// `self_spend_strategy`. `None` if there is nothing to pay or spend.
    pub fn best_plan<S, C, A, R>(
        &self,
        feerate: FeeRate,
        selector: &S,
        rng: &mut R,
        self_spend_strategy: &SelfSpendStrategy<C, A>,
    ) -> PlanResult<S::Error, C::Error>
    where
        S: CoinSelector,
        C: SelfSpendSelector,
        A: ScriptpubkeyAssigner,
        R: RngCore,
    {
        // MVP: the decision space yields only the trivial partition: with one batch with all intents
        let Some(plan_intent) = DecisionSpace::new(&self.queue).iter().next() else {
            return Ok(None);
        };
        // shortcut: funds only the first batch, fund each batch once plans have more than one.
        let batch = plan_intent.batches.first().expect("a plan has a batch");

        // In id order, so the same queue always yields the same actions.
        let intents: BTreeMap<Q::Id, &Intent> = self.queue.iter().collect();
        let payments: Vec<TxOut> = batch
            .intents
            .iter()
            // Panics on an id missing from this second queue read, since a plan omitting a
            // payment would still look valid.
            .flat_map(|id| intents[id].payment_outputs())
            .collect();

        // Deduplicate the utxos before funding the request
        let available_utxos = self.utxo_snapshot.iter_deduped().collect::<Vec<_>>();

        // Look up the inputs that have to be spent to satisfy the intents, each once.
        let mut spent = HashSet::new();
        let must_spend_inputs: Vec<Utxo> = batch
            .intents
            .iter()
            .flat_map(|id| intents[id].must_spend_inputs())
            .filter(|outpoint| spent.insert(**outpoint))
            .map(|outpoint| {
                available_utxos
                    .iter()
                    .find(|utxo| utxo.outpoint == *outpoint)
                    .cloned()
                    .ok_or(PlanError::MissingInput(*outpoint))
            })
            .collect::<Result<_, _>>()?;
        if payments.is_empty() && must_spend_inputs.is_empty() {
            return Ok(None);
        }

        // Fund the request.
        let selection = selector
            .select(
                FundingRequest {
                    available: &available_utxos,
                    must_spend_inputs: &must_spend_inputs,
                    outputs: &payments,
                    feerate,
                },
                rng,
            )
            .map_err(PlanError::Selection)?;
        let self_spend_outputs = self_spend_strategy
            .self_spend_outputs(&selection, feerate)
            .map_err(PlanError::SelfSpend)?;

        let tree = DecisionTree::Leaf(Leaf {
            inputs: selection.selected_inputs,
            payments,
            self_spend_outputs,
        });

        // TODO: this returns the first leaf, which is not necessarily the best plan.
        // Future work should iterate over leaves, simulate the wallet diff, and score the results.
        Ok(tree
            .iter_leaves()
            .next()
            .map(|leaf| leaf.to_sequence_of_actions(rng)))
    }
}

/// The actions of the best plan, `None` if there is nothing to do.
pub type PlanResult<S, C> = Result<Option<UnSequencedActions>, PlanError<S, C>>;

/// Why a plan could not be built.
#[derive(Debug, PartialEq, Eq)]
pub enum PlanError<S, C> {
    /// The coins could not fund the payments.
    Selection(S),
    /// The surplus could not be split into self-spend outputs.
    SelfSpend(C),
    /// An intent must spend this coin, but the UTXO snapshot does not hold it.
    MissingInput(OutPoint),
}

#[cfg(test)]
mod tests {
    use crate::action::Action;
    use crate::intent::{FixedPaymentInstructions, OnChainOperation, Outcome};
    use crate::payoff::PayoffCurve;
    use crate::queue::InMemoryQueue;
    use crate::selection::random::{RandomSelectionError, RandomSelector};
    use crate::self_spend::OutputWithoutScriptpubkey;
    use crate::self_spend::single_output::SingleOutputSelfSpendSelector;
    use crate::self_spend::tests::DummySPKAssigner;

    use super::*;
    use bitcoin::{ScriptBuf, Txid, hashes::Hash};
    use rand::{SeedableRng, rngs::StdRng};
    use std::convert::Infallible;
    use std::time::SystemTime;

    fn utxo(vout: u32, sats: u64) -> Utxo {
        Utxo::new(
            OutPoint::new(Txid::all_zeros(), vout),
            Amount::from_sat(sats),
            Weight::ZERO,
        )
    }

    fn intent(start: SystemTime, sats: u64) -> Intent {
        Intent::new(
            Outcome::OnChainOperation(
                FixedPaymentInstructions {
                    script_pubkey: ScriptBuf::from_bytes(vec![0x51]),
                    amount: Amount::from_sat(sats),
                }
                .into(),
            ),
            PayoffCurve::new(start, []).unwrap(),
        )
    }

    struct DummyUtxoSnapshot(Vec<Utxo>);
    impl UtxoSnapshot for DummyUtxoSnapshot {
        fn iter(&self) -> impl Iterator<Item = Utxo> {
            self.0.iter().cloned()
        }
    }

    type Plan = PlanResult<RandomSelectionError, Infallible>;

    fn best_plan(utxos: impl IntoIterator<Item = Utxo>, intents: &[u64]) -> Plan {
        let start = SystemTime::now();
        plan(utxos, intents.iter().map(|&sats| intent(start, sats)))
    }

    fn plan(
        utxos: impl IntoIterator<Item = Utxo>,
        intents: impl IntoIterator<Item = Intent>,
    ) -> Plan {
        let queue = InMemoryQueue::new(intents);

        WalletStateSnapshot::new(DummyUtxoSnapshot(utxos.into_iter().collect()), queue).best_plan(
            FeeRate::from_sat_per_vb(1).unwrap(),
            &RandomSelector,
            &mut StdRng::seed_from_u64(0),
            &SelfSpendStrategy::new(SingleOutputSelfSpendSelector, DummySPKAssigner),
        )
    }

    fn op_true_output(sats: u64) -> TxOut {
        TxOut {
            value: Amount::from_sat(sats),
            script_pubkey: ScriptBuf::from_bytes(vec![0x51]),
        }
    }

    #[test]
    fn an_empty_queue_has_no_plan() {
        assert_eq!(best_plan([utxo(0, 10_000)], &[]), Ok(None));
    }

    #[test]
    fn the_best_plan_spends_the_coin_pays_every_intent_and_creates_a_self_spend_output() {
        // At 1 sat/vB the coin's input costs 40 sats, each payment 10 sats, the transaction
        // overhead 11 sats and the self-spend output 10 sats: 10,000 - 40 - 2,000 - 20 - 11 - 10.
        // The two payments are identical, and both are registered.
        assert_eq!(
            best_plan([utxo(0, 10_000)], &[1_000, 1_000]),
            Ok(Some(UnSequencedActions(vec![
                Action::Input(utxo(0, 10_000)),
                Action::Output(op_true_output(1_000)),
                Action::Output(op_true_output(1_000)),
                Action::SelfSpendOutput(OutputWithoutScriptpubkey {
                    value: Amount::from_sat(7_919),
                    weight: Weight::from_wu(40),
                    satisfaction_weight: Weight::ZERO,
                    dust: Amount::from_sat(474),
                }),
            ])))
        );
    }

    #[test]
    fn a_plan_the_coins_cannot_fund_is_an_error() {
        assert_eq!(
            best_plan([utxo(0, 1_000)], &[1_000]),
            Err(PlanError::Selection(
                RandomSelectionError::NoCombinationCovers
            ))
        );
    }

    /// An intent spending the coin at `vout` and paying 1,000 sats.
    fn on_chain_operation(vout: u32) -> Intent {
        Intent::new(
            Outcome::OnChainOperation(OnChainOperation {
                spent_inputs: vec![OutPoint::new(Txid::all_zeros(), vout)],
                created_outputs: vec![op_true_output(1_000)],
            }),
            PayoffCurve::new(SystemTime::now(), []).unwrap(),
        )
    }

    #[test]
    fn an_empty_on_chain_operation_has_no_plan() {
        let empty = Intent::new(
            Outcome::OnChainOperation(OnChainOperation {
                spent_inputs: vec![],
                created_outputs: vec![],
            }),
            PayoffCurve::new(SystemTime::now(), []).unwrap(),
        );
        assert_eq!(plan([utxo(0, 10_000)], [empty]), Ok(None));
    }

    #[test]
    fn a_must_spend_input_is_spent_as_the_snapshot_reports_it() {
        let UnSequencedActions(actions) =
            plan([utxo(0, 10_000), utxo(1, 50_000)], [on_chain_operation(1)])
                .unwrap()
                .unwrap();

        assert!(actions.contains(&Action::Input(utxo(1, 50_000))));
        assert!(!actions.contains(&Action::Input(utxo(0, 10_000))));
    }

    #[test]
    fn a_must_spend_input_missing_from_the_snapshot_is_an_error() {
        assert_eq!(
            plan([utxo(0, 10_000)], [on_chain_operation(1)]),
            Err(PlanError::MissingInput(OutPoint::new(Txid::all_zeros(), 1)))
        );
    }

    #[test]
    fn two_intents_sharing_an_outpoint_spend_it_once_and_create_both_outputs() {
        let UnSequencedActions(actions) = plan(
            [utxo(0, 10_000), utxo(1, 50_000)],
            [on_chain_operation(1), on_chain_operation(1)],
        )
        .unwrap()
        .unwrap();

        assert_eq!(
            actions
                .iter()
                .filter(|a| **a == Action::Input(utxo(1, 50_000)))
                .count(),
            1
        );
        assert_eq!(
            actions
                .iter()
                .filter(|a| **a == Action::Output(op_true_output(1_000)))
                .count(),
            2
        );
        assert!(!actions.contains(&Action::Input(utxo(0, 10_000))));
    }

    #[test]
    fn a_coin_reported_twice_funds_the_plan_once() {
        // Counted twice, coin 0 would cover the payment; counted once, it cannot. The copy's
        // weight differs, so only its outpoint marks it a duplicate.
        let copy = Utxo {
            satisfaction_weight: Weight::from_wu(1),
            ..utxo(0, 1_000)
        };
        assert_eq!(
            best_plan([utxo(0, 1_000), utxo(1, 10), copy], &[1_500]),
            Err(PlanError::Selection(
                RandomSelectionError::NoCombinationCovers
            ))
        );
    }
}
