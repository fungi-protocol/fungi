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
//! Parsed output is given as the [`Records`] lending iterator. Each item
//! borrows from the iterator, so it must be dropped before the next call to
//! [`next`](LendingIterator::next). When the input is used up, the iterator
//! yields the parse state for the next input. The state keeps the buffer, so
//! the buffer is allocated at most once.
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

/// Where a complete payload is.
enum Payload<'a> {
    /// The payload lies within the current input.
    Input(&'a [u8]),
    /// The length of a payload that was split across inputs, which the
    /// buffer starts with.
    Buffered(usize),
}

impl<const N: usize> State<N> {
    /// Resumes parsing with `input`, yielding its records from the returned
    /// [`Records`].
    pub fn resume(self, input: &[u8]) -> Records<'_, N> {
        // The buffer must be able to hold a complete header.
        const { assert!(N >= MAX_HEADER_LEN) };

        Records {
            input,
            state: Some(self),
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

    /// Parses the next complete record from `input`, or buffers any trailing
    /// partial record and returns `None` once `input` is exhausted.
    fn read<'a>(&mut self, input: &mut &'a [u8]) -> Result<Option<(u64, Payload<'a>)>, Error> {
        let (ty, len) = match self.reading {
            Reading::Header => {
                // `next` calls `read` again after the last record of an input,
                // so an empty input is how every input ends. Whether the
                // stream may end here is for `end` to decide.
                if input.is_empty() {
                    return Ok(None);
                }

                // A header is two BigSize integers of variable length. If the
                // buffer is empty, parse the header directly from the input.
                // Otherwise append input to the buffer, up to `MAX_HEADER_LEN`
                // bytes in total.
                let held = self.buffer.held;
                let bytes = &input[..input.len().min(MAX_HEADER_LEN - held)];
                let mut header = if held == 0 {
                    bytes
                } else {
                    self.buffer.append(bytes)
                };

                let available = header.len();
                let Some((ty, len)) = tlv::parse_header(&mut header)? else {
                    if held == 0 {
                        self.buffer.append(bytes);
                    }
                    *input = &[];
                    return Ok(None);
                };

                // Advance `input` to the first byte of the payload, and
                // discard the header from the buffer. `held` bytes of the
                // header came from earlier inputs.
                let header_len = available - header.len();
                *input = &input[header_len - held..];
                self.buffer.held = 0;

                let len = check_len(len, N)?;
                self.reading = Reading::Payload { ty, len };
                (ty, len)
            }

            Reading::Payload { ty, len } => (ty, len),
        };

        let (bytes, rest) = input.split_at(input.len().min(len - self.buffer.held));
        *input = rest;

        // A payload of length zero is complete without any input.
        if self.buffer.held == 0 && bytes.len() == len {
            self.reading = Reading::Header;
            return Ok(Some((ty, Payload::Input(bytes))));
        }

        if !bytes.is_empty() {
            self.buffer.append(bytes);
        }

        if self.buffer.held < len {
            return Ok(None);
        }

        self.reading = Reading::Header;
        self.buffer.held = 0;
        Ok(Some((ty, Payload::Buffered(len))))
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
    /// Appends `bytes`, and returns everything held.
    fn append(&mut self, bytes: &[u8]) -> &[u8] {
        let array = self
            .array
            .get_or_insert_with(|| vec![0; N].into_boxed_slice().try_into().expect("N bytes"));

        array[self.held..][..bytes.len()].copy_from_slice(bytes);
        self.held += bytes.len();

        &array[..self.held]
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

/// A lending iterator for TLV records.
///
/// Each [`next`](LendingIterator::next) yields one record. When the input is
/// used up, `next` yields [`Item::Incomplete`] with the parse state for the
/// next input. An error ends the iteration and drops the parse state.
pub struct Records<'a, const N: usize> {
    /// The part of the input not yet parsed.
    input: &'a [u8],
    /// The state is `None` once it is handed back, or dropped by an error.
    state: Option<State<N>>,
}

impl<const N: usize> LendingIterator for Records<'_, N> {
    type Item<'b>
        = Result<Item<&'b [u8], N>, Error>
    where
        Self: 'b;

    fn next(&mut self) -> Option<Self::Item<'_>> {
        let step = self.state.as_mut()?.read(&mut self.input);

        let (ty, value) = match step {
            Ok(Some((ty, Payload::Input(value)))) => (ty, value),
            Ok(Some((ty, Payload::Buffered(len)))) => {
                let state = self.state.as_ref().expect("read succeeded");
                let array = state.buffer.array.as_deref().expect("a buffered payload");
                (ty, &array[..len])
            }
            Ok(None) => return self.state.take().map(|state| Ok(Item::Incomplete(state))),
            Err(error) => {
                self.state = None;
                return Some(Err(error));
            }
        };

        Some(Ok(Item::Record(TypedSlice { ty, value })))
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

            // Each record takes at least a byte of the input, so the bound
            // only cuts short a parse that never ends.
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
    /// state is not handed back.
    #[test]
    fn a_failure_inside_a_split_record_drops_the_reassembler() {
        let bytes = [0x02, 0xfd, 0x00, 0x01, b'x'];

        assert_eq!(
            reassemble_cut(&bytes, &[2]),
            (vec![], Err(Error::NonMinimal))
        );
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
