//! BOLT #1 BigSize integers.

use std::io::{self, Write};

use super::Error;

/// Parses a BigSize integer from the start of `bytes`, advancing it on success.
///
/// If the integer is incomplete, returns `None` and leaves `bytes` unchanged.
///
/// Fails with [`Error::NonMinimal`] if the integer is not minimally encoded.
pub(super) fn parse(bytes: &mut &[u8]) -> Result<Option<u64>, Error> {
    let Some((&first, rest)) = bytes.split_first() else {
        return Ok(None);
    };

    let (width, floor) = match first {
        0xfd => (2, 0xfd),
        0xfe => (4, 0x1_0000),
        0xff => (8, 0x1_0000_0000),
        small => {
            *bytes = rest;
            return Ok(Some(u64::from(small)));
        }
    };

    let Some((digits, rest)) = rest.split_at_checked(width) else {
        return Ok(None);
    };

    let mut be = [0; 8];
    be[8 - width..].copy_from_slice(digits);
    let value = u64::from_be_bytes(be);

    if value < floor {
        return Err(Error::NonMinimal);
    }

    *bytes = rest;
    Ok(Some(value))
}

/// Returns the minimal encoding of `value` as its optional prefix byte and its
/// width: the number of big-endian value bytes (1, 2, 4 or 8) after the prefix.
fn encoding(value: u64) -> (Option<u8>, usize) {
    match value {
        0..=0xfc => (None, 1),
        0xfd..=0xffff => (Some(0xfd), 2),
        0x1_0000..=0xffff_ffff => (Some(0xfe), 4),
        _ => (Some(0xff), 8),
    }
}

/// Returns the length of `value` as a minimally encoded BigSize integer.
pub(super) fn width(value: u64) -> usize {
    let (prefix, width) = encoding(value);
    usize::from(prefix.is_some()) + width
}

/// Writes `value` as a minimally encoded BigSize integer.
pub(super) fn write(mut out: impl Write, value: u64) -> io::Result<()> {
    let (prefix, width) = encoding(value);
    out.write_all(prefix.as_slice())?;
    out.write_all(&value.to_be_bytes()[8 - width..])
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::{parse, width, write};
    use crate::tlv::Error;

    /// BOLT #1 Appendix A, BigSize decoding tests.
    #[test]
    fn bolt1_test_vectors() {
        let valid: [(u64, &[u8]); 8] = [
            (0, &[0x00]),
            (252, &[0xfc]),
            (253, &[0xfd, 0x00, 0xfd]),
            (65535, &[0xfd, 0xff, 0xff]),
            (65536, &[0xfe, 0x00, 0x01, 0x00, 0x00]),
            (4294967295, &[0xfe, 0xff, 0xff, 0xff, 0xff]),
            (4294967296, &[0xff, 0, 0, 0, 0x01, 0, 0, 0, 0]),
            (u64::MAX, &[0xff; 9]),
        ];

        for (value, bytes) in valid {
            let mut rest = bytes;

            assert_eq!(parse(&mut rest).unwrap(), Some(value));
            assert!(rest.is_empty());

            // Bytes after the integer are left unread.
            let later: &[u8] = &[0xff, 0x01];
            let followed = [bytes, later].concat();
            let mut rest = &followed[..];

            assert_eq!(parse(&mut rest).unwrap(), Some(value));
            assert_eq!(rest, later);

            let mut out = Vec::new();
            write(&mut out, value).unwrap();

            assert_eq!(out, bytes);
            assert_eq!(width(value), bytes.len());
        }

        let non_minimal: [&[u8]; 3] = [
            &[0xfd, 0x00, 0xfc],
            &[0xfe, 0x00, 0x00, 0xff, 0xff],
            &[0xff, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff],
        ];

        for bytes in non_minimal {
            let mut rest = bytes;

            assert_eq!(parse(&mut rest), Err(Error::NonMinimal));
        }

        let short: [&[u8]; 7] = [
            &[],
            &[0xfd],
            &[0xfd, 0x00],
            &[0xfe],
            &[0xfe, 0xff, 0xff],
            &[0xff],
            &[0xff, 0xff, 0xff, 0xff, 0xff],
        ];

        for bytes in short {
            let mut rest = bytes;

            assert_eq!(parse(&mut rest).unwrap(), None);
            assert_eq!(rest, bytes);
        }
    }

    proptest! {
        /// `parse` rejects non-minimal encodings, so re-encoding any parsed value
        /// reproduces the exact consumed bytes.
        #[test]
        fn parsed_values_have_canonical_encoding(bytes in prop::collection::vec(any::<u8>(), 0..10)) {
            let mut rest = &bytes[..];

            if let Ok(Some(value)) = parse(&mut rest) {
                let mut out = Vec::new();
                write(&mut out, value).unwrap();

                prop_assert_eq!(&out[..], &bytes[..bytes.len() - rest.len()]);
            }
        }

        #[test]
        fn u64_round_trips(value in any::<u64>()) {
            let mut out = Vec::new();
            write(&mut out, value).unwrap();

            let mut rest = &out[..];

            prop_assert_eq!(parse(&mut rest), Ok(Some(value)));
            prop_assert!(rest.is_empty());
            prop_assert_eq!(width(value), out.len());
        }
    }
}
