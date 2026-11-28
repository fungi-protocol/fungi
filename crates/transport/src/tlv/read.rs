//! Parsing of complete records from borrowed bytes, without copying their
//! values.

use super::{Error, TypedSlice, bigsize};

/// Parses complete records from `bytes`.
///
/// Fails with [`Error::Truncated`] if `bytes` ends inside a record, or with
/// [`Error::NonMinimal`] if a BigSize type or length is not minimally encoded.
/// After an error the iterator ends.
pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    /// Starts reading the records of `bytes`.
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }
}

impl<'a> Iterator for Reader<'a> {
    type Item = Result<TypedSlice<&'a [u8]>, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.bytes.is_empty() {
            return None;
        }

        let record = parse_record(&mut self.bytes);
        if record.is_err() {
            self.bytes = &[];
        }

        Some(record)
    }
}

/// Parses one record from the start of `bytes`, advancing it on success.
///
/// Fails with [`Error::Truncated`] if the record is incomplete, or with
/// [`Error::NonMinimal`] if a BigSize type or length is not minimally encoded.
/// On failure, `bytes` stays at its current position.
fn parse_record<'a>(bytes: &mut &'a [u8]) -> Result<TypedSlice<&'a [u8]>, Error> {
    let mut rest = *bytes;
    let (ty, payload_len) = parse_header(&mut rest)?.ok_or(Error::Truncated)?;

    let (payload, rest) = usize::try_from(payload_len)
        .ok()
        .and_then(|payload_len| rest.split_at_checked(payload_len))
        .ok_or(Error::Truncated)?;

    *bytes = rest;
    Ok(TypedSlice { ty, value: payload })
}

/// Parses a header from the start of `bytes`, advancing it on success.
///
/// Returns the type and the payload length. If the header is incomplete,
/// returns `None` and leaves `bytes` unchanged.
pub(crate) fn parse_header(bytes: &mut &[u8]) -> Result<Option<(u64, u64)>, Error> {
    let mut rest = *bytes;
    let Some(ty) = bigsize::parse(&mut rest)? else {
        return Ok(None);
    };

    let Some(payload_len) = bigsize::parse(&mut rest)? else {
        return Ok(None);
    };

    *bytes = rest;
    Ok(Some((ty, payload_len)))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::parse_header;
    use crate::tlv::tests::{decode_to_vec, test_vectors};
    use crate::tlv::{Error, Reader};

    /// Decodes bytes written out by hand, not the output of encoding.
    #[test]
    fn decodes_test_vectors() {
        for (records, bytes) in test_vectors() {
            assert_eq!(decode_to_vec(&bytes), Ok(records));
        }
    }

    #[test]
    fn malformed_or_truncated_stream_raises_error() {
        let malformed: [(&[u8], Error); 2] = [
            // A non-minimal type.
            (&[0xfd, 0x00, 0xfc, 0x00], Error::NonMinimal),
            // A complete record, then a length that ends early.
            (&[0x01, 0x00, 0x02, 0xfd, 0x00], Error::Truncated),
        ];

        for (bytes, error) in malformed {
            assert_eq!(decode_to_vec(bytes), Err(error));
        }
    }

    /// Parsing a header stops at its last byte, leaving the bytes after it
    /// unread. An incomplete header leaves every byte unread.
    #[test]
    fn parse_header_preserves_trailing_and_incomplete_slices() {
        // The shortest header and the longest.
        let headers: [(u64, u64, &[u8]); 2] =
            [(2, 5, &[0x02, 0x05]), (u64::MAX, u64::MAX, &[0xff; 18])];

        for (ty, len, header) in headers {
            let later: &[u8] = b"later";
            let followed = [header, later].concat();
            let mut rest = &followed[..];

            assert_eq!(parse_header(&mut rest), Ok(Some((ty, len))));
            assert_eq!(rest, later);

            for cut in 0..header.len() {
                let mut rest = &header[..cut];

                assert_eq!(parse_header(&mut rest), Ok(None));
                assert_eq!(rest, &header[..cut]);
            }
        }
    }

    /// A header announcing `u64::MAX` bytes returns `Err(Error::Truncated)`
    /// without overflowing `usize` conversion or slice bounds.
    #[test]
    fn u64_max_length_raises_truncated() {
        let mut records =
            Reader::new(&[0x02, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);

        assert_eq!(records.next(), Some(Err(Error::Truncated)));
        assert_eq!(records.next(), None);
    }

    #[test]
    fn non_minimal_length_raises_error() {
        let mut records = Reader::new(&[0x02, 0xfd, 0x00, 0x01, b'x']);

        assert_eq!(records.next(), Some(Err(Error::NonMinimal)));
        assert_eq!(records.next(), None);
    }
}
