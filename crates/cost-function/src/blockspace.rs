//! The weight a coin or output adds to a transaction, and the fee for it.

use bitcoin::{Amount, FeeRate, TxOut, Weight};

use crate::wallet::Utxo;

/// The non-witness fields every input carries: a 36 byte outpoint and a 4 byte nsequence.
const OUTPOINT_AND_SEQUENCE: Weight = Weight::from_vb_unchecked(40);

/// Anything that knows the weight it will take up in a transaction, such as a coin spent as
/// an input or an output created.
pub trait KnowsWeight {
    /// Weight it adds to the transaction.
    fn weight(&self) -> Weight;

    /// Fee for [`KnowsWeight::weight`] at `feerate`, rounded up.
    ///
    /// # Panics
    ///
    /// If [`FeeRate::fee_wu`] overflows.
    fn fee(&self, feerate: FeeRate) -> Amount {
        feerate.fee_wu(self.weight()).expect("fee overflows")
    }
}

/// # Panics
///
/// If the satisfaction weight is so large that adding the outpoint and nsequence
/// overflows.
impl KnowsWeight for Utxo {
    fn weight(&self) -> Weight {
        self.satisfaction_weight
            .checked_add(OUTPOINT_AND_SEQUENCE)
            .expect("satisfaction weight fits in a block")
    }
}

impl KnowsWeight for TxOut {
    fn weight(&self) -> Weight {
        TxOut::weight(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::absolute::LockTime;
    use bitcoin::transaction::{InputWeightPrediction, Version};
    use bitcoin::{OutPoint, ScriptBuf, Sequence, Transaction, TxIn, Txid, Witness, hashes::Hash};
    use proptest::prelude::*;

    struct Fixed(Weight);

    impl KnowsWeight for Fixed {
        fn weight(&self) -> Weight {
            self.0
        }
    }

    #[test]
    fn fee_is_weight_times_feerate() {
        let feerate = FeeRate::from_sat_per_vb(10).unwrap();

        assert_eq!(
            Fixed(Weight::from_vb(43).unwrap()).fee(feerate),
            Amount::from_sat(430)
        );
    }

    #[test]
    #[should_panic(expected = "fee overflows")]
    fn a_fee_that_overflows_panics() {
        Fixed(Weight::MAX).fee(FeeRate::MAX);
    }

    /// The witness element count of a legacy input in a segwit transaction, which
    /// [`InputWeightPrediction::weight`] leaves out.
    const EMPTY_WITNESS: Weight = Weight::from_wu(1);

    fn coin(sats: u64, satisfaction_wu: u64) -> Utxo {
        Utxo::new(
            OutPoint::new(Txid::all_zeros(), 0),
            Amount::from_sat(sats),
            Weight::from_wu(satisfaction_wu),
        )
    }

    /// Weight a transaction gains from one more input, with a scriptSig of `script_sig_len`
    /// bytes and witness elements of `witness_lens` bytes.
    fn input_weight(script_sig_len: usize, witness_lens: &[usize]) -> Weight {
        let input = |script_sig_len: usize, witness_lens: &[usize]| TxIn {
            previous_output: OutPoint::null(),
            script_sig: ScriptBuf::from_bytes(vec![0; script_sig_len]),
            sequence: Sequence::MAX,
            witness: Witness::from_slice(
                &witness_lens
                    .iter()
                    .map(|&len| vec![0; len])
                    .collect::<Vec<_>>(),
            ),
        };
        // The first input has a witness, so the transaction is segwit.
        let mut tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![input(0, &[64])],
            output: vec![],
        };
        let before = tx.weight();
        tx.input.push(input(script_sig_len, witness_lens));

        tx.weight() - before
    }

    fn txout(script_len: usize) -> TxOut {
        TxOut {
            value: Amount::from_sat(30_000),
            script_pubkey: ScriptBuf::from_bytes(vec![0xab; script_len]),
        }
    }

    /// Up to 1,000,000 sat/vB.
    fn sane_feerate_sat_kwu() -> impl Strategy<Value = u64> {
        0..=250_000_000u64
    }

    #[test]
    fn a_taproot_key_spend_costs_its_input() {
        let satisfaction = InputWeightPrediction::P2TR_KEY_DEFAULT_SIGHASH.weight();
        let coin = coin(100_000, satisfaction.to_wu());
        assert_eq!(coin.weight(), input_weight(0, &[64]));

        let feerate = FeeRate::from_sat_per_vb(10).unwrap();
        assert_eq!(coin.fee(feerate), Amount::from_sat(575));
    }

    #[test]
    fn a_p2pkh_spend_costs_its_input_and_empty_witness() {
        let satisfaction = InputWeightPrediction::P2PKH_COMPRESSED_MAX.weight() + EMPTY_WITNESS;
        let coin = coin(100_000, satisfaction.to_wu());
        assert_eq!(coin.weight(), input_weight(107, &[]));
    }

    #[test]
    #[should_panic(expected = "satisfaction weight fits in a block")]
    fn a_coin_too_heavy_to_spend_panics() {
        coin(0, u64::MAX).weight();
    }

    #[test]
    fn a_taproot_output_costs_its_bytes() {
        // 8 value + 1 length + 34 script = 43 vB.
        let txout = txout(34);
        assert_eq!(KnowsWeight::weight(&txout), Weight::from_vb(43).unwrap());

        let feerate = FeeRate::from_sat_per_vb(10).unwrap();
        assert_eq!(txout.fee(feerate), Amount::from_sat(430));
    }

    proptest! {
        /// scriptSig and witness element lengths are > 252 bytes, where their length
        /// prefix grows from 1 to 3 bytes.
        #[test]
        fn a_coin_weighs_what_its_input_adds_to_a_transaction(
            script_sig_len in 0..=300usize,
            witness_lens in proptest::collection::vec(0..=300usize, 0..=4),
            sat_per_kwu in sane_feerate_sat_kwu(),
        ) {
            let mut satisfaction =
                InputWeightPrediction::new(script_sig_len, &witness_lens).weight();
            if witness_lens.is_empty() {
                satisfaction += EMPTY_WITNESS;
            }
            let coin = coin(0, satisfaction.to_wu());
            let weight = input_weight(script_sig_len, &witness_lens);

            prop_assert_eq!(coin.weight(), weight);
            prop_assert_eq!(
                coin.fee(FeeRate::from_sat_per_kwu(sat_per_kwu)),
                Amount::from_sat((sat_per_kwu * weight.to_wu()).div_ceil(1000))
            );
        }

        /// Script lengths are drawn from either side of 252 and 65,535 bytes, where the
        /// length prefix grows from 1 to 3 and from 3 to 5 bytes.
        #[test]
        fn an_output_weighs_its_value_length_prefix_and_script(
            len in prop_oneof![0..=300usize, 0xfff0..=0x1_0010usize],
            sat_per_kwu in sane_feerate_sat_kwu(),
        ) {
            // Compact size: 1 byte up to 0xfc, otherwise a marker byte and a 2 or 4 byte
            // length.
            let prefix = match len {
                0..=0xfc => 1,
                0xfd..=0xffff => 3,
                _ => 5,
            };
            // An 8 byte value, then the length prefix and the script. Outputs are non-witness
            // data, so each byte weighs 4 WU.
            let weight_wu = 4 * (8 + prefix + len as u64);
            let txout = txout(len);

            prop_assert_eq!(KnowsWeight::weight(&txout), Weight::from_wu(weight_wu));
            prop_assert_eq!(
                txout.fee(FeeRate::from_sat_per_kwu(sat_per_kwu)),
                Amount::from_sat((sat_per_kwu * weight_wu).div_ceil(1000))
            );
        }
    }
}
