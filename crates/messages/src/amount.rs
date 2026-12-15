//! Bitcoin amount validation and serialization.

use std::io;

use fungi_transport::tlv::{AsyncWriteAll, EncodableValue, KnownSizeValue, TypedSlice};

use crate::{DecodableValue, Error, fields};

/// An amount of bitcoin, at most [`bitcoin_units::Amount::MAX_MONEY`], encoded
/// as a big-endian `u64` of satoshis.
///
/// A larger amount cannot be created, so decoding refuses one as invalid input,
/// and encoding writes any amount.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Amount(bitcoin_units::Amount);

impl Amount {
    /// Returns an amount of `satoshis`, or `None` if it is larger than
    /// [`bitcoin_units::Amount::MAX_MONEY`].
    pub fn from_sat(satoshis: u64) -> Option<Self> {
        let amount = bitcoin_units::Amount::from_sat(satoshis);

        (amount <= bitcoin_units::Amount::MAX_MONEY).then_some(Self(amount))
    }

    /// Returns the amount in satoshis.
    pub fn to_sat(self) -> u64 {
        self.0.to_sat()
    }
}

impl From<Amount> for bitcoin_units::Amount {
    fn from(amount: Amount) -> Self {
        amount.0
    }
}

impl KnownSizeValue for Amount {
    fn value_length(&self) -> usize {
        size_of::<u64>()
    }
}

impl EncodableValue for Amount {
    async fn async_write_value(&self, out: &mut impl AsyncWriteAll) -> io::Result<()> {
        out.write_all(&self.to_sat().to_be_bytes()).await
    }
}

impl DecodableValue for Amount {
    fn decode(field: TypedSlice<&[u8]>) -> Result<Self, Error> {
        let satoshis = u64::from_be_bytes(fields::array(field)?);

        Self::from_sat(satoshis).ok_or(Error::AmountTooLarge { amount: satoshis })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use fungi_transport::tlv::TypedSlice;
    use proptest::prelude::*;

    use super::Amount;
    use crate::testing::value_bytes;
    use crate::{DecodableValue, Error, fields};

    /// Decodes `bytes` as the value of an amount field.
    fn decode(bytes: &[u8]) -> Result<Amount, Error> {
        Amount::decode(TypedSlice {
            ty: 2,
            value: bytes,
        })
    }

    /// 21 million BTC, in satoshis.
    const MAX: u64 = 2_100_000_000_000_000;

    #[test]
    fn decodes_21_million_btc() {
        assert_eq!(
            decode(&MAX.to_be_bytes()),
            Ok(Amount::from_sat(MAX).unwrap())
        );
    }

    #[test]
    fn decoding_refuses_more_than_21_million_btc() {
        assert_eq!(
            decode(&(MAX + 1).to_be_bytes()),
            Err(Error::AmountTooLarge { amount: MAX + 1 })
        );
    }

    #[test]
    fn creating_more_than_21_million_btc_fails() {
        assert_eq!(Amount::from_sat(MAX + 1), None);
        assert_eq!(Amount::from_sat(u64::MAX), None);
    }

    #[test]
    fn converts_to_a_bitcoin_amount() {
        let amount = Amount::from_sat(1_000).unwrap();

        assert_eq!(
            bitcoin_units::Amount::from(amount),
            bitcoin_units::Amount::from_sat(1_000)
        );
    }

    #[test]
    fn refuses_another_length() {
        for len in [7, 9] {
            assert_eq!(
                decode(&[0; 9][..len]),
                Err(fields::WrongLength {
                    ty: 2,
                    expected: 8,
                    len
                }
                .into())
            );
        }
    }

    proptest! {
        #[test]
        fn decodes_what_was_encoded(satoshis in 0..=MAX) {
            let amount = Amount::from_sat(satoshis).unwrap();
            let value = value_bytes(&amount);

            prop_assert_eq!(decode(&value), Ok(amount));
        }
    }
}
