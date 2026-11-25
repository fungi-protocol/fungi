//! The state machine `fungid` drives.

use bitcoin::{Amount, FeeRate, OutPoint, ScriptBuf, TxOut, Txid, Weight, hashes::Hash};
use cost_function::action::UnSequencedActions;
use cost_function::change::single_output::SingleOutputChangeSelector;
use cost_function::change::{ChangeStrategy, OutputWithoutScriptpubkey, ScriptpubkeyAssigner};
use cost_function::queue::InMemoryQueue;
use cost_function::selection::random::RandomSelector;
use cost_function::wallet::{Utxo, UtxoSnapshot, WalletStateSnapshot};
use fungi_core::persist::PersistActions;
use fungi_core::state_machine::{Decision, StateMachine};
use std::convert::Infallible;

// TODO: replace with the real session state machine.
/// A session that plans every queue it is given with the wallet's batteries, settles the plan,
/// and never closes.
pub struct StubSession<U, A> {
    utxos: U,
    change: ChangeStrategy<SingleOutputChangeSelector, A>,
    feerate: FeeRate,
}

impl<U, A: ScriptpubkeyAssigner> StubSession<U, A> {
    pub fn new(utxos: U, change_assigner: A, feerate: FeeRate) -> Self {
        Self {
            utxos,
            change: ChangeStrategy::new(SingleOutputChangeSelector, change_assigner),
            feerate,
        }
    }
}

pub enum Input {
    /// The queue as it stands after it changed.
    Queue(InMemoryQueue),
    Settled,
}

#[derive(Clone)]
pub enum Event {
    Planned(
        #[expect(dead_code, reason = "recorded for replay; the stub reads nothing back")]
        UnSequencedActions,
    ),
    Settled,
}

pub enum Effect {
    Settle(UnSequencedActions),
}

impl<U: UtxoSnapshot + Clone, A: ScriptpubkeyAssigner> StateMachine for StubSession<U, A> {
    type Input = Input;
    type Event = Event;
    type Effect = Effect;

    fn decide(&self, input: Input) -> Decision<Event, Effect> {
        match input {
            Input::Queue(queue) => {
                let plan = WalletStateSnapshot::new(self.utxos.clone(), queue).best_plan(
                    self.feerate,
                    &RandomSelector,
                    &mut rand::rng(),
                    &self.change,
                );
                match plan {
                    Ok(Some(actions)) => Decision {
                        persist: PersistActions::Save(Event::Planned(actions.clone())),
                        effects: vec![Effect::Settle(actions)],
                    },
                    Ok(None) => nothing(),
                    Err(err) => {
                        tracing::warn!(?err, "cannot plan the queue");
                        nothing()
                    }
                }
            }
            Input::Settled => Decision {
                persist: PersistActions::Save(Event::Settled),
                effects: vec![],
            },
        }
    }

    fn apply(self, _event: &Event) -> Self {
        self
    }

    fn is_closed(&self) -> bool {
        false
    }
}

fn nothing() -> Decision<Event, Effect> {
    Decision {
        persist: PersistActions::NoOp,
        effects: vec![],
    }
}

/// Run an effect. Settling only logs the plan.
pub async fn run_effect(effect: Effect) -> Input {
    match effect {
        Effect::Settle(actions) => {
            tracing::info!(?actions, "settling");
            Input::Settled
        }
    }
}

// shortcut: fake batteries so the daemon runs end to end; plug in a wallet's coins and change
// addresses once one is wired up.
/// One made-up coin of 1 BTC.
#[derive(Clone)]
pub struct StubUtxos;

impl UtxoSnapshot for StubUtxos {
    fn iter(&self) -> impl Iterator<Item = Utxo> {
        std::iter::once(Utxo::new(
            OutPoint::new(Txid::all_zeros(), 0),
            Amount::ONE_BTC,
            Weight::ZERO,
        ))
    }
}

/// Pays change to `OP_TRUE`.
pub struct StubChangeAssigner;

impl ScriptpubkeyAssigner for StubChangeAssigner {
    type Error = Infallible;

    fn output_weight(&self) -> Weight {
        TxOut {
            value: Amount::ZERO,
            script_pubkey: op_true(),
        }
        .weight()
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

fn op_true() -> ScriptBuf {
    ScriptBuf::from_bytes(vec![0x51])
}
