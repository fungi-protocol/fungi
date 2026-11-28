//! Incremental parsing of Lightning BOLT #1 TLV records ([`tlv`]) from a byte
//! stream that arrives in chunks of arbitrary size, each passed to the parser
//! as one input. The byte stream is not necessarily a TLV stream in the sense
//! defined by BOLT #1, so the TLV field order requirement is not enforced.
//!
//! The input may be adversarial. A payload (a record's value) longer than the
//! limit `N` of [`State`] is refused as soon as its header is read, and the
//! only allocation is one `N`-byte buffer.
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
//!
//! When more input is available for parsing, it can be combined with the
//! suspended state to make a new lending iterator, emitting any complete
//! TLVs and then suspending the state again, buffering any remaining input.

use crate::tlv::{self, Error, MAX_HEADER_LEN, TypedSlice};

/// The parse state between inputs: reading a record's header, or its payload.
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

    /// Returns the array, or an empty slice if it is not allocated.
    #[cfg(test)]
    fn array(&self) -> &[u8] {
        self.buffer.array.as_deref().map_or(&[], |array| &array[..])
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

    /// Empties `held`, and returns the bytes that were buffered.
    fn take(&mut self) -> &[u8] {
        let held = std::mem::take(&mut self.held);

        &self
            .array
            .as_deref()
            .expect("buffer cannot be None if it currently holds more than 0 bytes")[..held]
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
    /// The part of the input not yet parsed.
    input: &'a [u8],
    buffer: Buffer<N>,
    /// `None` after yielding [`Item::Incomplete`] or `Err`.
    reading: Option<Reading>,
}

impl<const N: usize> Records<'_, N> {
    /// Parses the next complete record from `self.input`, or buffers any
    /// trailing partial record and yields [`Item::Incomplete`] once
    /// `self.input` is exhausted.
    fn read(&mut self, reading: Reading) -> Result<Item<&[u8], N>, Error> {
        // `next` calls `read` again after the last record of an input,
        // so an empty input is how every input ends. Whether the
        // stream may end here is for `end` to decide.
        if self.input.is_empty() {
            return Ok(Item::Incomplete(State {
                buffer: std::mem::take(&mut self.buffer),
                reading,
            }));
        }

        let (ty, len) = match reading {
            Reading::Header => {
                // A header is two BigSize integers of variable length. If the
                // buffer is empty, parse the header directly from the input.
                // Otherwise append input to the buffer, up to `MAX_HEADER_LEN`
                // bytes in total, and set up `header_bytes` as a `mut &[u8]`
                // in order to allow the header to be read.
                let held = self.buffer.len();
                let mut header_bytes = if held == 0 {
                    self.input
                } else {
                    // If there is already data in the buffer, try to copy only what would
                    // be enough to reconstruct a complete header in the buffer.
                    let copy_len = self.input.len().min(MAX_HEADER_LEN - held);
                    self.buffer.append(&self.input[..copy_len])
                };

                let available = header_bytes.len();
                let Some((ty, len)) = tlv::parse_header(&mut header_bytes)? else {
                    // If a complete header could not be read, ensure
                    // the incomplete input is saved in the buffer, and
                    // suspend the parser state.
                    if held == 0 {
                        self.buffer.append(self.input);
                    }
                    self.input = &[];
                    return Ok(Item::Incomplete(State {
                        buffer: std::mem::take(&mut self.buffer),
                        reading,
                    }));
                };

                let header_len = available - header_bytes.len();
                if held == 0 {
                    // If the header was parsed from the input, then
                    // just update the input cursor.
                    self.input = &self.input[header_len..];
                } else {
                    // If the header was parsed from the buffer, advance
                    // `self.input` to the first byte of the payload by
                    // checking how much was read, and clear the buffer.
                    self.input = &self.input[header_len - held..];
                    self.buffer.held = 0;
                }

                (ty, check_len(len, N)?)
            }

            Reading::Payload { ty, len } => (ty, len),
        };

        let (value_input_bytes, rest) = self
            .input
            .split_at(self.input.len().min(len - self.buffer.len()));
        self.input = rest;

        let available_len = self.buffer.len() + value_input_bytes.len();

        if len == available_len {
            // If the value is complete, transition the reading
            // state to expecting a header.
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

/// One step of [`Records`].
pub enum Item<T, const N: usize> {
    /// A complete record.
    Record(TypedSlice<T>),
    /// The input is used up. Parsing resumes from this state with the next
    /// input.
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

    /// Returns the address of the array, or `None` if it is not allocated.
    fn address<const N: usize>(state: &State<N>) -> Option<*const u8> {
        let array = state.array();
        (!array.is_empty()).then_some(array.as_ptr())
    }

    /// Parses `bytes` as inputs split at `cuts`, then ends the stream. Returns
    /// the records parsed before the stream ends or parsing fails, and the
    /// outcome.
    ///
    /// Checks where each record is borrowed from. A payload that lies within
    /// the input is borrowed from the input. Any other payload is lent from
    /// the array. The array keeps its address once allocated.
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
            let mut from_array = Vec::new();

            // Limit the loop to `input.len() + 1` iterations, so that a parser
            // bug that loops forever fails the test instead of hanging it. A
            // correct parser stays within the limit: each record consumes at
            // least one input byte, and the last iteration yields
            // `Item::Incomplete`.
            let mut steps = 0..=input.len();

            state = loop {
                steps.next().expect("the parse ends");

                match records
                    .next()
                    .expect("ends with the parse state or a failure")
                {
                    Ok(Item::Record(TypedSlice { ty, value: payload })) => {
                        let payload_end = pos + encoded_len(ty, payload);
                        let payload_start = payload_end - payload.len();
                        pos = payload_end;

                        if start <= payload_start && payload_end <= end {
                            let in_input = &input[payload_start - start..payload_end - start];

                            assert!(std::ptr::eq(payload, in_input), "borrowed from the input");
                        } else {
                            from_array.push(payload.as_ptr());
                        }

                        out.push((ty, payload.to_vec()));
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

            let array = address(&state);

            for pointer in from_array {
                let array = array.expect("lent from the array");

                assert!(array <= pointer && pointer <= array.wrapping_add(N));
            }

            if allocated.is_some() {
                assert_eq!(array, allocated, "the array keeps its address");
            }

            allocated = array;
            start = end;
        }

        (out, state.end())
    }

    fn reassemble_cut(bytes: &[u8], cuts: &[usize]) -> (Owned, Result<(), Error>) {
        reassemble_cut_with_limit::<MAX>(bytes, cuts)
    }

    /// A length field split across two inputs is completed in the array.
    /// The payload is then borrowed from the input. The limit is 512 bytes,
    /// because a payload long enough to need a three-byte length exceeds `MAX`.
    #[test]
    fn borrows_the_payload_after_a_cut_off_length() {
        let payload = vec![7; 253];
        let bytes = encode([(2, &payload[..])]);
        assert_eq!(bytes[..4], [2, 0xfd, 0x00, 0xfd]);

        let mut records = State::<512>::default().resume(&bytes[..3]);
        let Some(Ok(Item::Incomplete(state))) = records.next() else {
            panic!("the parse state");
        };

        let mut records = state.resume(&bytes[3..]);
        let Some(Ok(Item::Record(TypedSlice { ty, value: payload }))) = records.next() else {
            panic!("a record");
        };

        assert_eq!(ty, 2);
        assert!(std::ptr::eq(payload, &bytes[4..]));
    }

    #[test]
    fn accepts_a_payload_at_the_limit() {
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

    /// The announced length is refused before any of the payload arrives, so
    /// a peer cannot make the receiver hold a payload of the announced length.
    #[test]
    fn refuses_a_length_above_the_limit() {
        let header = [2, MAX as u8 + 1];
        let mut records = State::<MAX>::default().resume(&header);

        let len = MAX as u64 + 1;
        let Some(Err(error)) = records.next() else {
            panic!("a failure");
        };

        assert_eq!(error, Error::TooLarge { len, max: MAX });
        assert!(records.next().is_none());
    }

    /// After a failure the position in the stream is unknown, so the parse
    /// state is not yielded.
    #[test]
    fn a_failure_inside_a_split_record_drops_the_reassembler() {
        let bytes = [0x02, 0xfd, 0x00, 0x01, b'x'];

        assert_eq!(
            reassemble_cut(&bytes, &[2]),
            (vec![], Err(Error::NonMinimal))
        );
    }

    /// A non-minimal BigSize integer fails the parse wherever the input is
    /// cut. The record before it is yielded first.
    #[test]
    fn refuses_a_non_minimal_integer_however_cut() {
        let first = encode([(2, &b"first"[..])]);
        let corrupted: [&[u8]; 2] = [
            // A non-minimal type.
            &[0xfd, 0x00, 0xfc],
            // A non-minimal length.
            &[0x02, 0xfd, 0x00, 0x01],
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
    fn expect(records: &Owned) -> (Owned, Result<(), Error>) {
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
        fn reassembles_multibyte_lengths_whole_or_bytewise(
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
        fn reassembles_what_was_encoded_however_cut(
            records in generate(),
            picks in prop::collection::vec(any::<prop::sample::Index>(), 0..12),
        ) {
            let bytes = encode_owned(&records);

            for cuts in [vec![], pick_cuts(bytes.len(), picks), (1..bytes.len()).collect()] {
                prop_assert_eq!(reassemble_cut(&bytes, &cuts), expect(&records));
            }
        }

        /// A stream that ends inside a record yields the records before it,
        /// then fails at the end.
        #[test]
        fn ending_inside_a_record_is_truncated(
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

        /// For any bytes, the records and the failure are the same wherever
        /// the input is cut.
        #[test]
        fn arbitrary_bytes_parse_the_same_however_cut(
            bytes in prop::collection::vec(any::<u8>(), 0..96),
            picks in prop::collection::vec(any::<prop::sample::Index>(), 0..12),
        ) {
            for cuts in [pick_cuts(bytes.len(), picks), (1..bytes.len()).collect()] {
                prop_assert_eq!(reassemble_cut(&bytes, &cuts), reassemble_cut(&bytes, &[]));
            }
        }
    }
}
