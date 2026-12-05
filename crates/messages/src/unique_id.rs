//! A 16-byte unique ID.

use std::io;

use fungi_transport::tlv::{AsyncWriteAll, EncodableValue, KnownSizeValue, TypedSlice};
use rand_core::CryptoRng;

use crate::{DecodableValue, Error, fields};

/// The 16-byte ID of an element, such as a fee contribution, in the
/// concurrent PSBT spec. Elements with the same ID are one element. While the
/// transaction is modifiable, combining copies with conflicting values fails.
/// Encoded as its bytes.
///
/// The spec requires the ID of an output to be universally unique, and calls
/// the ID of a fee contribution a UUID. The type cannot ensure uniqueness:
/// any 16 bytes convert to one, and a peer may send any. An ID drawn by
/// [`random`](Self::random) collides with another only with negligible
/// probability, and, if `rng` is unpredictable to the other participants,
/// tells them nothing about its creator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UniqueId([u8; 16]);

impl UniqueId {
    /// Draws an ID uniformly at random from `rng`.
    pub fn random(rng: &mut impl CryptoRng) -> Self {
        let mut bytes = [0; 16];
        rng.fill_bytes(&mut bytes);

        Self(bytes)
    }
}

impl From<[u8; 16]> for UniqueId {
    fn from(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

impl From<UniqueId> for [u8; 16] {
    fn from(id: UniqueId) -> Self {
        id.0
    }
}

impl EncodableValue for UniqueId {
    async fn async_write_value(&self, out: &mut impl AsyncWriteAll) -> io::Result<()> {
        out.write_all(&self.0).await
    }
}

impl KnownSizeValue for UniqueId {
    fn value_length(&self) -> usize {
        self.0.len()
    }
}

impl DecodableValue for UniqueId {
    fn decode(field: TypedSlice<&[u8]>) -> Result<Self, Error> {
        Ok(Self(fields::array(field)?))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use fungi_transport::tlv::TypedSlice;
    use proptest::prelude::*;
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    use super::UniqueId;
    use crate::testing::value_bytes;
    use crate::{DecodableValue, fields};

    #[test]
    fn converts_to_and_from_its_bytes() {
        assert_eq!(<[u8; 16]>::from(UniqueId::from([7; 16])), [7; 16]);
    }

    /// The ID is the RNG's next 16 bytes, so successive draws differ.
    #[test]
    fn draws_the_next_bytes_of_the_rng() {
        let mut expected = [0; 16];
        StdRng::seed_from_u64(0).fill_bytes(&mut expected);
        let mut rng = StdRng::seed_from_u64(0);

        let first = UniqueId::random(&mut rng);

        assert_eq!(<[u8; 16]>::from(first), expected);
        assert_ne!(UniqueId::random(&mut rng), first);
    }

    #[test]
    fn refuses_another_length() {
        for len in [15, 17] {
            assert_eq!(
                UniqueId::decode(TypedSlice {
                    ty: 0,
                    value: &[7; 17][..len]
                }),
                Err(fields::WrongLength {
                    ty: 0,
                    expected: 16,
                    len
                }
                .into())
            );
        }
    }

    proptest! {
        #[test]
        fn decodes_what_was_encoded(bytes in any::<[u8; 16]>()) {
            let id = UniqueId::from(bytes);
            let value = value_bytes(&id);

            prop_assert_eq!(UniqueId::decode(TypedSlice { ty: 0, value: &value[..] }), Ok(id));
        }
    }
}
