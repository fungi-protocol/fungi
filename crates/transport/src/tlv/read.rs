//! Parsing of complete records from borrowed bytes, without copying their
//! values.

use super::{Error, TypedSlice, bigsize};

/// Parses complete records from `bytes`.
///
/// Fails with [`Error::Truncated`] if `bytes` ends inside a record, or with
/// [`Error::NonMinimal`]. After an error the iterator ends.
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
/// [`Error::NonMinimal`]. On failure, `bytes` stays at its current position.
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
    use crate::tlv::{Error, Reader};

    /// Bytes that end before the announced payload length are truncated, for
    /// any length.
    #[test]
    fn a_length_past_the_bytes_is_truncated() {
        let mut records =
            Reader::new(&[0x02, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);

        assert_eq!(records.next(), Some(Err(Error::Truncated)));
        assert_eq!(records.next(), None);
    }

    #[test]
    fn decoding_refuses_a_non_minimal_length() {
        let mut records = Reader::new(&[0x02, 0xfd, 0x00, 0x01, b'x']);

        assert_eq!(records.next(), Some(Err(Error::NonMinimal)));
        assert_eq!(records.next(), None);
    }
}
