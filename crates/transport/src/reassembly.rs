//! Incremental parsing of Lightning BOLT #1 TLV records ([`tlv`]) from a byte
//! stream that arrives in chunks of arbitrary size, each passed to the parser
//! as one input. Unlike a BOLT #1 TLV stream, record types are not required to
//! be strictly ascending or unique.
//!
//! A record whose announced payload length exceeds `N` is rejected as soon as
//! its header is parsed, before reading its payload (and with no allocation if
//! the header arrived in one slice). At most one `N`-byte heap buffer is
//! allocated per [`State`], lazily on the first header or payload split across
//! input slices, and reused across [`State::resume`] calls.
//!
//! If an input ends inside a record, parsing suspends, and resumes with the
//! next input. A payload that one input holds in full is yielded as a slice of
//! that input, even if its header began in an earlier input. The bytes of a
//! payload split across inputs are copied into the buffer, and the payload is
//! yielded as a slice of the buffer.
//!
//! Parsed output is given as the [`Records`] lending iterator, which borrows
//! the input. Each [`Item::Record`] borrows from the input or the buffer via
//! the iterator, so it must be dropped before the next call to
//! [`next`](LendingIterator::next). When the input is used up, the iterator
//! yields an [`Item::Incomplete`] that owns the parse state for the next input,
//! so the state outlives the iterator. The state keeps the buffer, so the
//! buffer is allocated at most once.

use crate::tlv::{self, Error, MAX_HEADER_LEN, TypedSlice};

/// The parse state between inputs: reading a record's header, or its payload.
///
/// The buffer holds an incomplete header or an incomplete payload, never both:
/// once a header is parsed, its type and length move into the state and the
/// buffer is cleared. So `N = 18` still allows 18-byte payloads.
///
/// `N` limits the payload length and must be at least 18, the length of the
/// longest TLV header, which [`resume`](State::resume) checks at compile time.
#[derive(Default)]
pub struct State<const N: usize> {
    /// Prefix of an incomplete header or payload saved from earlier inputs.
    buffer: Buffer<N>,
    reading: Reading,
}

/// The part of a record that the next input byte belongs to.
#[derive(Clone, Copy, Default)]
enum Reading {
    #[default]
    Header,
    Payload {
        ty: u64,
        len: usize,
    },
}

impl<const N: usize> State<N> {
    /// Resumes parsing with `input`, yielding its records from the returned
    /// [`Records`].
    pub fn resume(self, input: &[u8]) -> Records<'_, N> {
        // The buffer must be able to hold a complete header.
        const { assert!(N >= MAX_HEADER_LEN) };

        Records {
            input,
            buffer: self.buffer,
            reading: Some(self.reading),
        }
    }

    /// Checks the state once the stream has ended. Fails with
    /// [`Error::Truncated`] if the stream ended inside a record.
    pub fn end(&self) -> Result<(), Error> {
        match (self.reading, self.buffer.held) {
            (Reading::Header, 0) => Ok(()),
            _ => Err(Error::Truncated),
        }
    }
}

/// A fixed-size, lazily allocated buffer for incomplete TLV headers or payloads.
#[derive(Default)]
struct Buffer<const N: usize> {
    array: Option<Box<[u8; N]>>,
    /// The number of bytes currently buffered in `array`.
    held: usize,
}

impl<const N: usize> Buffer<N> {
    fn len(&self) -> usize {
        self.held
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends `bytes`, and returns everything held.
    fn append(&mut self, bytes: &[u8]) -> &[u8] {
        let array = self
            .array
            .get_or_insert_with(|| vec![0; N].into_boxed_slice().try_into().expect("N bytes"));

        debug_assert!(self.held + bytes.len() <= N);
        array[self.held..][..bytes.len()].copy_from_slice(bytes);
        self.held += bytes.len();

        &array[..self.held]
    }

    /// Resets `held` to 0 and returns the buffered slice, retaining the
    /// allocation.
    fn take(&mut self) -> &[u8] {
        let held = std::mem::take(&mut self.held);

        &self
            .array
            .as_deref()
            .expect("buffer cannot be None if it currently holds more than 0 bytes")[..held]
    }

    #[cfg(test)]
    fn ptr(&self) -> Option<*const u8> {
        self.array.as_deref().map(|array| array.as_ptr())
    }
}

/// An `Iterator`-like trait where the `Item`s borrow from the iterator.
pub trait LendingIterator {
    type Item<'b>
    where
        Self: 'b;

    /// Returns the next item, which borrows from the iterator until the item
    /// is dropped.
    fn next(&mut self) -> Option<Self::Item<'_>>;
}

/// A lending iterator over the TLV records in one input.
///
/// Each [`next`](LendingIterator::next) yields [`Item::Record`] for a complete
/// record. Once the input is exhausted, `next` finishes with a single
/// [`Item::Incomplete`] carrying the [`State`] for the next input. An invalid
/// record ends the iteration early with `Err`. Only [`State::end`] reports a
/// stream that ends inside a record.
pub struct Records<'a, const N: usize> {
    /// Unread remainder of the input slice passed to [`State::resume`],
    /// advanced past each record as `next` yields it.
    input: &'a [u8],
    buffer: Buffer<N>,
    /// `None` after yielding [`Item::Incomplete`] or `Err`.
    reading: Option<Reading>,
}

impl<const N: usize> Records<'_, N> {
    /// Attempts to parse and validate a TLV header from `self.buffer` + `self.input`.
    ///
    /// - `Ok(Some((ty, len)))`: `len <= N`, `self.buffer` is empty, and `self.input`
    ///   is positioned at the first byte of the payload.
    /// - `Ok(None)`: fewer than a full header's bytes were available; all of
    ///   `self.input` has been appended to `self.buffer` and `self.input` is empty.
    /// - `Err`: a BigSize integer was non-minimal or the announced length exceeded `N`.
    fn read_header(&mut self) -> Result<Option<(u64, usize)>, Error> {
        // `self.buffer` holds at most `MAX_HEADER_LEN - 1` bytes from an incomplete
        // header in earlier slices.
        let held = self.buffer.len();
        let mut rest = if held == 0 {
            self.input
        } else {
            let copy_len = self.input.len().min(MAX_HEADER_LEN - held);
            self.buffer.append(&self.input[..copy_len])
        };

        let available = rest.len();
        let Some((ty, len)) = tlv::parse_header(&mut rest)? else {
            // `MAX_HEADER_LEN` bytes suffice to finish or reject any header, so
            // `available < MAX_HEADER_LEN`: if `held > 0`, `copy_len` already copied
            // all of `self.input`; if `held == 0`, copy it now.
            if held == 0 {
                self.buffer.append(self.input);
            }
            debug_assert_eq!(self.buffer.len(), held + self.input.len());
            self.input = &[];
            return Ok(None);
        };

        let header_len = available - rest.len();
        if held == 0 {
            self.input = &self.input[header_len..];
        } else {
            // The `held` buffered bytes alone were incomplete, so the header
            // consumed all `held` bytes plus `header_len - held` bytes of `self.input`.
            self.input = &self.input[header_len - held..];
            self.buffer.held = 0;
        }

        Ok(Some((ty, check_len(len, N)?)))
    }

    /// Parses the next complete record from `self.input`, or buffers any
    /// trailing partial record and yields [`Item::Incomplete`] once
    /// `self.input` is exhausted.
    fn read(&mut self, reading: Reading) -> Result<Item<&[u8], N>, Error> {
        // `self.input` is empty either when `&[]` was passed to `resume`, or
        // on the `next()` call after the last byte of this input slice was
        // consumed. Suspend and return `State`; `State::end` checks at EOF
        // whether a partial record remained buffered.
        if self.input.is_empty() {
            return Ok(Item::Incomplete(State {
                buffer: std::mem::take(&mut self.buffer),
                reading,
            }));
        }

        let (ty, len) = match reading {
            Reading::Header => match self.read_header()? {
                Some(header) => header,
                None => {
                    return Ok(Item::Incomplete(State {
                        buffer: std::mem::take(&mut self.buffer),
                        reading: Reading::Header,
                    }));
                }
            },
            Reading::Payload { ty, len } => (ty, len),
        };

        let (value_input_bytes, rest) = self
            .input
            .split_at(self.input.len().min(len - self.buffer.len()));
        self.input = rest;

        let available_len = self.buffer.len() + value_input_bytes.len();

        if len == available_len {
            // If the value is complete, transition the reading
            // state to expecting a header. `next` took `self.reading`, so
            // without this the following `next` call would return `None`.
            self.reading = Some(Reading::Header);

            let value = if !self.buffer.is_empty() {
                // There is already an incomplete TLV value in the
                // buffer, so we must copy into the buffer
                self.buffer.append(value_input_bytes);
                // And then consume the buffer contents
                self.buffer.take()
            } else {
                value_input_bytes
            };

            debug_assert!(available_len == value.len());

            // And emit the complete TLV. If the buffer was and still
            // is empty, then `value` borrows directly from the input.
            Ok(Item::Record(TypedSlice { ty, value }))
        } else {
            // Otherwise, suspend the parser state with the incomplete
            // value in the buffer.
            if !value_input_bytes.is_empty() {
                self.buffer.append(value_input_bytes);
            }
            debug_assert!(self.buffer.len() == available_len);
            Ok(Item::Incomplete(State {
                buffer: std::mem::take(&mut self.buffer),
                reading: Reading::Payload { ty, len },
            }))
        }
    }
}

impl<const N: usize> LendingIterator for Records<'_, N> {
    type Item<'b>
        = Result<Item<&'b [u8], N>, Error>
    where
        Self: 'b;

    fn next(&mut self) -> Option<Self::Item<'_>> {
        let reading = self.reading.take()?;
        Some(self.read(reading))
    }
}

/// What one call to [`next`](LendingIterator::next) on [`Records`] yields.
pub enum Item<T, const N: usize> {
    /// A complete record.
    Record(TypedSlice<T>),
    /// Every byte of the current input slice has been consumed, and any
    /// trailing partial record is buffered in the [`State`]. Pass the state
    /// to [`State::resume`] with the next input slice, or call
    /// [`State::end`] if the stream has ended.
    Incomplete(State<N>),
}

/// Fails if the payload length exceeds `max`.
fn check_len(len: u64, max: usize) -> Result<usize, Error> {
    if len > max as u64 {
        return Err(Error::TooLarge { len, max });
    }

    // `len <= max`, so it fits in a `usize`.
    Ok(len as usize)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::{Error, Item, LendingIterator, State, TypedSlice};
    use crate::tlv::tests::{Owned, encode, encode_owned};

    const MAX: usize = 32;

    /// Returns the length of the record, header included.
    fn encoded_len(ty: u64, payload: &[u8]) -> usize {
        encode([(ty, payload)]).len()
    }

    /// Splits `bytes` into input slices at `cuts`, feeds each slice to
    /// `State::resume`, and calls `State::end` at EOF.
    ///
    /// Also checks zero-copy and single-allocation invariants:
    /// - A payload contained within one input slice borrows from that slice.
    /// - A payload split across slices borrows from `State`'s buffer.
    /// - Once allocated, `State`'s buffer keeps the same address across `resume` calls.
    fn reassemble_cut_with_limit<const N: usize>(
        bytes: &[u8],
        cuts: &[usize],
    ) -> (Owned, Result<(), Error>) {
        let mut state = State::<N>::default();
        let mut out = Owned::new();
        let mut allocated = None;
        let mut pos = 0;
        let mut start = 0;

        for end in cuts.iter().copied().chain([bytes.len()]) {
            let input = &bytes[start..end];
            let mut records = state.resume(input);

            // Limit the loop to `input.len() + 1` iterations so a parser bug
            // that loops forever fails instead of hanging: each record consumes
            // at least one input byte, and the final call yields `Incomplete` or `Err`.
            let mut steps = 0..=input.len();

            state = loop {
                steps.next().expect("parser exceeded input.len() + 1 steps");

                match records
                    .next()
                    .expect("iterator ended before Item::Incomplete or Err")
                {
                    Ok(Item::Record(TypedSlice { ty, value: payload })) => {
                        let payload_end = pos + encoded_len(ty, payload);
                        let payload_start = payload_end - payload.len();
                        pos = payload_end;

                        let ptr = payload.as_ptr();
                        let copied = payload.to_vec();

                        if start <= payload_start && payload_end <= end {
                            let in_input = &input[payload_start - start..payload_end - start];
                            assert!(
                                std::ptr::eq(payload, in_input),
                                "contiguous payload must borrow from input slice"
                            );
                        } else {
                            let buf_ptr = records
                                .buffer
                                .ptr()
                                .expect("split payload must borrow from State buffer");
                            assert_eq!(ptr, buf_ptr);
                        }

                        out.push((ty, copied));
                    }

                    Ok(Item::Incomplete(state)) => {
                        assert!(records.next().is_none());
                        break state;
                    }

                    Err(error) => {
                        assert!(records.next().is_none());
                        return (out, Err(error));
                    }
                }
            };

            let buf_ptr = state.buffer.ptr();
            if allocated.is_some() {
                assert_eq!(
                    buf_ptr, allocated,
                    "State buffer reallocated across resume calls"
                );
            }
            allocated = buf_ptr;
            start = end;
        }

        (out, state.end())
    }

    fn reassemble_cut(bytes: &[u8], cuts: &[usize]) -> (Owned, Result<(), Error>) {
        reassemble_cut_with_limit::<MAX>(bytes, cuts)
    }

    /// When a header is split across input slices but the payload arrives
    /// contiguously, only the header uses the buffer; the payload borrows from
    /// the second slice. Uses `State::<512>` because a 3-byte BigSize length
    /// requires `len >= 253`.
    #[test]
    fn contiguous_payload_after_split_header_is_borrowed() {
        let payload = vec![7; 253];
        let bytes = encode([(2, &payload[..])]);
        assert_eq!(bytes[..4], [2, 0xfd, 0x00, 0xfd]);

        let mut records = State::<512>::default().resume(&bytes[..3]);
        let Some(Ok(Item::Incomplete(state))) = records.next() else {
            panic!("expected Item::Incomplete");
        };

        let mut records = state.resume(&bytes[3..]);
        let Some(Ok(Item::Record(TypedSlice { ty, value: payload }))) = records.next() else {
            panic!("expected Item::Record");
        };

        assert_eq!(ty, 2);
        assert!(std::ptr::eq(payload, &bytes[4..]));
    }

    #[test]
    fn payload_at_max_len_is_accepted() {
        let payload = vec![7; MAX];

        for ty in [2, u64::MAX] {
            let bytes = encode([(ty, &payload[..])]);

            for cuts in [vec![], vec![3], (1..bytes.len()).collect()] {
                assert_eq!(
                    reassemble_cut(&bytes, &cuts),
                    (vec![(ty, payload.clone())], Ok(()))
                );
            }
        }
    }

    /// A header announcing `len > N` fails with `Error::TooLarge` immediately,
    /// without waiting for payload bytes.
    #[test]
    fn oversized_length_rejected_before_payload() {
        let header = [2, MAX as u8 + 1];
        let mut records = State::<MAX>::default().resume(&header);

        let len = MAX as u64 + 1;
        let Some(Err(error)) = records.next() else {
            panic!("expected Err(Error::TooLarge)");
        };

        assert_eq!(error, Error::TooLarge { len, max: MAX });
        assert!(records.next().is_none());
    }

    /// A non-minimal BigSize integer fails the parse wherever the input is
    /// cut. The record before it is yielded first.
    #[test]
    fn non_minimal_header_raises_error_across_cuts() {
        let first = encode([(2, &b"first"[..])]);
        let corrupted: [&[u8]; 3] = [
            // A non-minimal type.
            &[0xfd, 0x00, 0xfc],
            // A non-minimal length.
            &[0x02, 0xfd, 0x00, 0x01],
            // A non-minimal length, then a byte that is never parsed.
            &[0x02, 0xfd, 0x00, 0x01, b'x'],
        ];

        for corrupted in corrupted {
            let bytes = [&first[..], corrupted].concat();
            let expected = (vec![(2, b"first".to_vec())], Err(Error::NonMinimal));
            let bytewise: Vec<usize> = (1..bytes.len()).collect();

            assert_eq!(reassemble_cut(&bytes, &bytewise), expected);

            for cut in 1..bytes.len() {
                assert_eq!(reassemble_cut(&bytes, &[cut]), expected);
            }
        }
    }

    /// Generates payloads both within and above the limit.
    fn generate() -> impl Strategy<Value = Owned> {
        let payload = prop::collection::vec(any::<u8>(), 0..=MAX + 8);
        prop::collection::vec((any::<u64>(), payload), 0..8)
    }

    /// Generates payloads at most `MAX` bytes long.
    fn generate_within_limit() -> impl Strategy<Value = Owned> {
        let payload = prop::collection::vec(any::<u8>(), 0..=MAX);
        prop::collection::vec((any::<u64>(), payload), 0..8)
    }

    /// Returns cut points within `len`, in order.
    fn pick_cuts(len: usize, picks: Vec<prop::sample::Index>) -> Vec<usize> {
        let mut cuts: Vec<usize> = picks.iter().map(|pick| pick.index(len + 1)).collect();
        cuts.sort_unstable();
        cuts
    }

    /// Returns the records before the first payload longer than `MAX`, and the
    /// outcome: `TooLarge` for that record, or the end of the stream.
    fn expected_until_too_large(records: &Owned) -> (Owned, Result<(), Error>) {
        let mut out = Owned::new();

        for (ty, payload) in records {
            let len = payload.len();

            if len > MAX {
                let error = Error::TooLarge {
                    len: len as u64,
                    max: MAX,
                };
                return (out, Err(error));
            }

            out.push((*ty, payload.clone()));
        }

        (out, Ok(()))
    }

    proptest! {
        #[test]
        fn multibyte_lengths_round_trip_across_cuts(
            records in prop::collection::vec(
                (any::<u64>(), prop::collection::vec(any::<u8>(), 253..=300)), 1..4,
            ),
        ) {
            let bytes = encode_owned(&records);

            for cuts in [vec![], (1..bytes.len()).collect()] {
                let (parsed, outcome) = reassemble_cut_with_limit::<512>(&bytes, &cuts);

                prop_assert_eq!(&parsed, &records);
                prop_assert_eq!(outcome, Ok(()));
            }
        }

        /// Fragmenting or concatenating the encoded bytes changes nothing.
        #[test]
        fn encoded_records_round_trip_across_cuts(
            records in generate(),
            picks in prop::collection::vec(any::<prop::sample::Index>(), 0..12),
        ) {
            let bytes = encode_owned(&records);

            for cuts in [vec![], pick_cuts(bytes.len(), picks), (1..bytes.len()).collect()] {
                prop_assert_eq!(reassemble_cut(&bytes, &cuts), expected_until_too_large(&records));
            }
        }

        /// A stream that ends inside a record yields the records before it,
        /// then fails at the end.
        #[test]
        fn eof_mid_record_raises_truncated(
            records in generate_within_limit().prop_filter("a record", |records| !records.is_empty()),
            inside in any::<prop::sample::Index>(),
            offset in any::<prop::sample::Index>(),
            picks in prop::collection::vec(any::<prop::sample::Index>(), 0..12),
        ) {
            let inside = inside.index(records.len());
            let lens: Vec<usize> = records.iter().map(|(ty, payload)| encoded_len(*ty, payload)).collect();
            let cut = lens[..inside].iter().sum::<usize>() + 1 + offset.index(lens[inside] - 1);
            let bytes = &encode_owned(&records)[..cut];

            for cuts in [vec![], pick_cuts(bytes.len(), picks), (1..bytes.len()).collect()] {
                let (parsed, outcome) = reassemble_cut(bytes, &cuts);

                prop_assert_eq!(&parsed, &records[..inside]);
                prop_assert_eq!(outcome, Err(Error::Truncated));
            }
        }

        /// Parsing arbitrary, possibly malformed bytes is invariant under chunk
        /// boundaries.
        #[test]
        fn chunking_invariance_on_arbitrary_bytes(
            bytes in prop::collection::vec(any::<u8>(), 0..96),
            picks in prop::collection::vec(any::<prop::sample::Index>(), 0..12),
        ) {
            for cuts in [pick_cuts(bytes.len(), picks), (1..bytes.len()).collect()] {
                prop_assert_eq!(reassemble_cut(&bytes, &cuts), reassemble_cut(&bytes, &[]));
            }
        }
    }
}
