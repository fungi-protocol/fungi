#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

//! Fungi protocol messages and their encoding as Lightning BOLT #1 TLV records.
//!
//! Each message is one record. The record's type is the message type, and its
//! value is the message's fields, a TLV stream read with [`fields`]. Decoding
//! borrows from the record and returns an owned message.

mod amount;
mod fee_contribution;
pub mod fields;
mod non_zero_amount;
mod tlv_struct;
mod unique_id;

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod testing;

use std::io;

use fungi_transport::tlv::{
    AsyncWriteAll, EncodableValue, KnownSizeTlv, KnownSizeValue, Tlv, TypedSlice,
};

pub use amount::Amount;
pub use fee_contribution::FeeContribution;
pub use non_zero_amount::NonZeroAmount;
pub use unique_id::UniqueId;

/// Why a value could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The fields of the value could not be read.
    #[error(transparent)]
    Fields(#[from] fields::Error),
    /// A required field is absent.
    #[error("missing field type {ty}")]
    Missing {
        /// The type of the field.
        ty: u64,
    },
    /// A fixed-size value has another length.
    #[error(transparent)]
    WrongLength(#[from] fields::WrongLength),
    /// A message of an unknown even type. BOLT #1 requires the reader to fail.
    #[error("unexpected message type {ty}")]
    UnexpectedType {
        /// The message type.
        ty: u64,
    },
    /// An amount is larger than [`bitcoin_units::Amount::MAX_MONEY`].
    #[error(
        "amount of {amount} satoshis exceeds {}",
        bitcoin_units::Amount::MAX_MONEY.to_sat()
    )]
    AmountTooLarge {
        /// The amount, in satoshis.
        amount: u64,
    },
    /// An amount is zero where at least 1 sat is required.
    #[error("amount is zero")]
    ZeroAmount,
}

impl From<fields::RequiredError> for Error {
    fn from(error: fields::RequiredError) -> Self {
        match error {
            fields::RequiredError::Read(error) => Self::Fields(error),
            fields::RequiredError::Missing { ty } => Self::Missing { ty },
        }
    }
}

/// A value decoded from the payload of one TLV record.
pub trait DecodableValue: Sized {
    /// Decodes the value from `field`, the record that holds it.
    fn decode(field: TypedSlice<&[u8]>) -> Result<Self, Error>;
}

/// The payload of one TLV record, without its record type: an
/// [`EncodableValue`] and a [`DecodableValue`]. The record type of a field
/// belongs to the message that holds the field.
pub trait WireValue: EncodableValue + DecodableValue {}

impl<T: EncodableValue + DecodableValue> WireValue for T {}

/// The type of each message, which is the type of its record. One enum, so
/// two variants cannot share a record type.
#[repr(u64)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MessageType {
    /// [`FeeContribution`].
    FeeContribution = 4,
    #[cfg(test)]
    Pair = 6,
}

/// A message struct, whose record type is its [`MessageType`] variant.
pub trait Message: KnownSizeTlv {
    /// The message type.
    const TYPE: MessageType;
}

/// A message of any [`MessageType`], one per TLV record.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnyMessage {
    /// An explicit contribution to the transaction fee.
    FeeContribution(FeeContribution),
}

impl AnyMessage {
    /// Decodes `record`, or returns `None` if its type is an unknown odd one,
    /// which BOLT #1 lets the reader ignore.
    ///
    /// Fails if the type is an unknown even one, or if the fields of the value
    /// are not valid for the type.
    pub fn decode(record: TypedSlice<&[u8]>) -> Result<Option<Self>, Error> {
        match record.ty {
            ty if ty == FeeContribution::TYPE as u64 => FeeContribution::decode(record)
                .map(|contribution| Some(Self::FeeContribution(contribution))),
            ty if ty.is_multiple_of(2) => Err(Error::UnexpectedType { ty }),
            _ => Ok(None),
        }
    }
}

impl KnownSizeValue for AnyMessage {
    fn value_length(&self) -> usize {
        match self {
            Self::FeeContribution(contribution) => contribution.value_length(),
        }
    }
}

impl EncodableValue for AnyMessage {
    async fn async_write_value(&self, out: &mut impl AsyncWriteAll) -> io::Result<()> {
        match self {
            Self::FeeContribution(contribution) => contribution.async_write_value(out).await,
        }
    }
}

/// The one TLV record a sender writes for the message.
impl Tlv for AnyMessage {
    fn value_type(&self) -> u64 {
        match self {
            Self::FeeContribution(contribution) => contribution.value_type(),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use fungi_transport::tlv::{self, KnownSizeTlv, TypedSlice};

    use super::{AnyMessage, Error};
    use crate::testing::{contribution, hex};

    /// Encodes `message` as its record and decodes the record back.
    fn round_trip(message: AnyMessage) -> Option<AnyMessage> {
        let mut bytes = Vec::new();
        message.encode(&mut bytes).unwrap();

        AnyMessage::decode(tlv::Reader::new(&bytes).next().unwrap().unwrap()).unwrap()
    }

    #[test]
    fn decodes_an_encoded_fee_contribution() {
        let message = AnyMessage::FeeContribution(contribution(1_000));

        assert_eq!(round_trip(message.clone()), Some(message));
    }

    /// The type, the length, then the ID and amount fields, each a type, a
    /// length and the value.
    #[test]
    fn encodes_a_fee_contribution_as_its_wire_bytes() {
        let message = AnyMessage::FeeContribution(contribution(1_000));
        let mut bytes = Vec::new();
        message.encode(&mut bytes).unwrap();

        assert_eq!(
            bytes,
            hex("04 1c 00 10 07070707070707070707070707070707 02 08 00000000000003e8")
        );
    }

    #[test]
    fn ignores_an_unknown_odd_message() {
        let record = TypedSlice {
            ty: 1,
            value: &b"unknown"[..],
        };

        assert_eq!(AnyMessage::decode(record), Ok(None));
    }

    #[test]
    fn refuses_an_unknown_even_message() {
        let record = TypedSlice {
            ty: 8,
            value: &b"unknown"[..],
        };

        assert_eq!(
            AnyMessage::decode(record),
            Err(Error::UnexpectedType { ty: 8 })
        );
    }
}
