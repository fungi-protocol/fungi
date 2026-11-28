//! Lightning BOLT #1 TLV records: a BigSize type, a BigSize length, and a value
//! of that length.

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "only tests encode records in this crate")
)]
mod bigsize;
mod read;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "only tests encode records in this crate")
)]
mod write;

pub use read::Reader;
pub(crate) use read::parse_header;

/// The longest header: a type and a length, each a nine-byte BigSize integer.
pub(crate) const MAX_HEADER_LEN: usize = 18;

/// Why a record could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The payload is longer than the limit. Only
    /// [`reassembly`](crate::reassembly) sets a limit.
    #[error("payload of {len} bytes exceeds the limit of {max}")]
    TooLarge {
        /// The payload length announced in the header.
        len: u64,
        /// The limit in bytes: `N` of
        /// [`reassembly::State`](crate::reassembly::State).
        max: usize,
    },
    /// A BigSize integer is not minimally encoded.
    #[error("non-minimal BigSize integer")]
    NonMinimal,
    /// The bytes end inside a record.
    #[error("bytes end inside a record")]
    Truncated,
}

/// A TLV record: its type and its value. `T` holds the value, borrowed
/// (`&[u8]`) or owned (`Vec<u8>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypedSlice<T> {
    pub ty: u64,
    pub value: T,
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use proptest::prelude::*;

    use super::{Error, Reader, TypedSlice};

    pub(crate) type Owned = Vec<(u64, Vec<u8>)>;

    pub(crate) fn decode_to_vec(bytes: &[u8]) -> Result<Owned, Error> {
        Reader::new(bytes)
            .take(bytes.len() + 1)
            .map(|record| record.map(|TypedSlice { ty, value: payload }| (ty, payload.to_vec())))
            .collect()
    }

    pub(crate) fn encode<'a>(records: impl IntoIterator<Item = (u64, &'a [u8])>) -> Vec<u8> {
        let mut out = Vec::new();

        let records = records
            .into_iter()
            .map(|(ty, payload)| TypedSlice { ty, value: payload });

        super::write::encode(records, &mut out).unwrap();

        out
    }

    pub(crate) fn encode_owned(records: &Owned) -> Vec<u8> {
        encode(records.iter().map(|(ty, payload)| (*ty, &payload[..])))
    }

    /// Returns lists of records, each with its encoding written out by hand.
    /// Decoding tests read the bytes, and encoding tests write the records.
    pub(crate) fn test_vectors() -> Vec<(Owned, Vec<u8>)> {
        let long = vec![0xaa; 300];

        vec![
            // No records.
            (vec![], vec![]),
            // Two records. The second has a three-byte type and an empty
            // value.
            (
                vec![(2, b"first".to_vec()), (253, vec![])],
                b"\x02\x05first\xfd\x00\xfd\x00".to_vec(),
            ),
            // A value with a three-byte length.
            (
                vec![(0, long.clone())],
                [&[0x00, 0xfd, 0x01, 0x2c], &long[..]].concat(),
            ),
        ]
    }

    #[test]
    fn preserves_order_and_duplicate_types() {
        // Types `[2, 1, 2]` are neither ascending nor unique, which a BOLT #1
        // TLV stream does not allow.
        let bytes = encode([(2, &b"first"[..]), (1, b""), (2, b"second")]);

        assert_eq!(
            decode_to_vec(&bytes).unwrap(),
            [
                (2, b"first".to_vec()),
                (1, Vec::new()),
                (2, b"second".to_vec())
            ]
        );
    }

    #[test]
    fn truncated_records_raise_error() {
        for whole in [encode([(2, &b"cut"[..])]), encode([(0xfd, &b"cut"[..])])] {
            for len in 1..whole.len() {
                let mut records = Reader::new(&whole[..len]);

                assert_eq!(records.next(), Some(Err(Error::Truncated)));
                assert_eq!(records.next(), None);
            }
        }
    }

    pub(super) fn generate() -> impl Strategy<Value = Owned> {
        let payload = prop::collection::vec(any::<u8>(), 0..64);

        prop::collection::vec((any::<u64>(), payload), 0..8)
    }

    proptest! {
        #[test]
        fn records_round_trip(records in generate()) {
            prop_assert_eq!(decode_to_vec(&encode_owned(&records)), Ok(records));
        }
    }
}
