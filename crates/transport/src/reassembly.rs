//! Incremental parsing of Lightning BOLT #1 TLV records ([`tlv`]) from a byte
//! stream that arrives in chunks of arbitrary size, each passed to the parser
//! as one input. The byte stream is not necessarily a TLV stream in the sense
//! defined by BOLT #1, so the TLV field order requirement is not enforced.
//!
//! The input may be adversarial. A payload (a record's value) longer than the
//! limit `N` of [`State`] is refused as soon as its header is read, and the
//! only allocation is one `N`-byte buffer.
//!
//! Bytes can be passed to [`State::resume`] as borrowed slices, or written
//! directly into [`State::buffer`] and parsed with [`State::resume_buffered`].
//! If an input ends inside a record, parsing suspends, and resumes with the
//! next input. A payload that one borrowed input holds in full is yielded as a
//! slice of that input without allocating, even if its header began in an
//! earlier input. Split payloads and records read through [`State::buffer`] are
//! yielded as slices of the buffer.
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
/// longest TLV header, which [`resume`](Self::resume), [`buffer`](Self::buffer),
/// and [`resume_buffered`](Self::resume_buffered) check at compile time.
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

    /// Allocates the `N`-byte buffer if needed, and returns its unwritten tail
    /// after any buffered partial record.
    ///
    /// Always non-empty, because a suspended partial header is shorter than
    /// 18 bytes and a suspended partial payload is shorter than `N` bytes.
    pub fn buffer(&mut self) -> &mut [u8] {
        const { assert!(N >= MAX_HEADER_LEN) };

        self.buffer.writable()
    }

    /// Resumes parsing after writing `len` bytes to the start of the slice
    /// returned by [`buffer`](Self::buffer).
    ///
    /// # Panics
    ///
    /// Panics if `len` exceeds the length of the slice returned by
    /// [`buffer`](Self::buffer), or if `len > 0` before `buffer` was called.
    pub fn resume_buffered(mut self, len: usize) -> Records<'static, N> {
        const { assert!(N >= MAX_HEADER_LEN) };

        self.buffer.fill(len);
        Records {
            input: &[],
            buffer: self.buffer,
            reading: Some(self.reading),
        }
    }

    /// Checks the state once the stream has ended. Fails with
    /// [`Error::Truncated`] if the stream ended inside a record.
    pub fn end(&self) -> Result<(), Error> {
        match (self.reading, self.buffer.len()) {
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

/// A fixed-size, lazily allocated buffer for TLV bytes.
#[derive(Default)]
struct Buffer<const N: usize> {
    array: Option<Box<[u8; N]>>,
    /// Unparsed bytes in `array` occupy `start..end`. `State` compacts this
    /// range back to `0..len` before suspending.
    start: usize,
    end: usize,
}

impl<const N: usize> Buffer<N> {
    fn len(&self) -> usize {
        self.end - self.start
    }

    fn is_empty(&self) -> bool {
        self.start == self.end
    }

    fn clear(&mut self) {
        self.start = 0;
        self.end = 0;
    }

    /// Allocates `array` if needed, and returns the unwritten tail.
    fn writable(&mut self) -> &mut [u8] {
        let array = self
            .array
            .get_or_insert_with(|| vec![0; N].into_boxed_slice().try_into().expect("N bytes"));

        &mut array[self.end..]
    }

    /// Marks `len` bytes written into [`Self::writable`] as buffered.
    fn fill(&mut self, len: usize) {
        let unwritten = self
            .array
            .as_deref()
            .map_or(&[][..], |array| &array[self.end..]);
        assert!(len <= unwritten.len());
        self.end += len;
    }

    /// Appends `bytes`, and returns the unparsed buffered slice.
    fn append(&mut self, bytes: &[u8]) -> &[u8] {
        let array = self
            .array
            .get_or_insert_with(|| vec![0; N].into_boxed_slice().try_into().expect("N bytes"));

        array[self.end..][..bytes.len()].copy_from_slice(bytes);
        self.end += bytes.len();

        &array[self.start..self.end]
    }

    /// Consumes and returns the next `len` buffered bytes.
    fn take(&mut self, len: usize) -> &[u8] {
        let start = self.start;
        let end = start + len;
        if end == self.end {
            self.clear();
        } else {
            self.start = end;
        }

        &self.array.as_deref().expect("buffered bytes")[start..end]
    }

    /// Shifts any unparsed bytes back to the start of `array`.
    fn compact(&mut self) {
        let len = self.len();
        if let Some(array) = self.array.as_deref_mut() {
            array.copy_within(self.start..self.end, 0);
        }
        self.start = 0;
        self.end = len;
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
/// [`Item::Incomplete`] carrying the [`State`] for the next input, or `Err` if
/// the stream is invalid.
pub struct Records<'a, const N: usize> {
    /// The part of the external input not yet parsed.
    input: &'a [u8],
    buffer: Buffer<N>,
    /// `None` after yielding [`Item::Incomplete`] or `Err`.
    reading: Option<Reading>,
}

impl<const N: usize> Records<'_, N> {
    fn suspend<T>(&mut self, reading: Reading) -> Item<T, N> {
        self.buffer.compact();
        Item::Incomplete(State {
            buffer: std::mem::take(&mut self.buffer),
            reading,
        })
    }

    /// Parses the next complete record from `self.buffer` and `self.input`, or
    /// retains any trailing partial record and yields [`Item::Incomplete`] once
    /// both are exhausted.
    fn read(&mut self, reading: Reading) -> Result<Item<&[u8], N>, Error> {
        let (ty, len) = match reading {
            Reading::Header => {
                // `next` calls `read` again after the last record, so an empty
                // buffer and input is how every chunk ends. Whether the stream
                // may end here is for `end` to decide.
                if self.buffer.is_empty() && self.input.is_empty() {
                    return Ok(self.suspend(reading));
                }

                // A header is two BigSize integers of variable length. If the
                // buffer is empty, parse the header directly from the input.
                // Otherwise append input to the buffer, up to `MAX_HEADER_LEN`
                // bytes in total.
                let held = self.buffer.len();
                let bytes =
                    &self.input[..self.input.len().min(MAX_HEADER_LEN.saturating_sub(held))];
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
                    self.input = &[];
                    return Ok(self.suspend(reading));
                };

                // Advance past the header. `held` bytes were already in the
                // buffer before `bytes` were appended from `self.input`.
                let header_len = available - header.len();
                if let Some(from_input) = header_len.checked_sub(held) {
                    self.input = &self.input[from_input..];
                    self.buffer.clear();
                } else {
                    self.buffer.take(header_len);
                }

                (ty, check_len(len, N)?)
            }

            Reading::Payload { ty, len } => (ty, len),
        };

        // Borrow an unsplit payload directly from the input without allocating,
        // including a zero-length payload.
        if self.buffer.is_empty()
            && let Some((value, rest)) = self.input.split_at_checked(len)
        {
            self.input = rest;
            self.reading = Some(Reading::Header);
            return Ok(Item::Record(TypedSlice { ty, value }));
        }

        let need = len.saturating_sub(self.buffer.len());
        let (bytes, rest) = self.input.split_at(self.input.len().min(need));
        self.input = rest;
        if !bytes.is_empty() {
            self.buffer.append(bytes);
        }

        if self.buffer.len() < len {
            return Ok(self.suspend(Reading::Payload { ty, len }));
        }

        self.reading = Some(Reading::Header);
        let value = self.buffer.take(len);
        Ok(Item::Record(TypedSlice { ty, value }))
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

    /// Parses `bytes` split at `cuts` by writing each chunk directly into
    /// [`State::buffer`] (in `buffer().len()`-sized reads when a chunk exceeds
    /// the unwritten space) and resuming with [`State::resume_buffered`].
    fn reassemble_buffered_cut_with_limit<const N: usize>(
        bytes: &[u8],
        cuts: &[usize],
    ) -> (Owned, Result<(), Error>) {
        let mut state = State::<N>::default();
        let mut out = Owned::new();
        let mut allocated: Option<*const u8> = None;
        let mut start = 0;

        for end in cuts.iter().copied().chain([bytes.len()]) {
            let mut remaining = &bytes[start..end];
            let mut reads = 0..=remaining.len();

            loop {
                reads.next().expect("reads progress");
                let writable = state.buffer();
                assert!(!writable.is_empty(), "writable buffer is never empty");
                let array_ptr = writable.as_ptr();
                if let Some(base) = allocated {
                    assert!(base <= array_ptr && array_ptr < base.wrapping_add(N));
                }

                let len = remaining.len().min(writable.len());
                writable[..len].copy_from_slice(&remaining[..len]);
                remaining = &remaining[len..];

                let mut records = state.resume_buffered(len);
                let mut from_array = Vec::new();
                let mut steps = 0..=N;

                state = loop {
                    steps.next().expect("the parse ends");

                    match records
                        .next()
                        .expect("ends with the parse state or a failure")
                    {
                        Ok(Item::Record(TypedSlice { ty, value: payload })) => {
                            if !payload.is_empty() {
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

                let array = address(&state).expect("allocated by State::buffer");
                if let Some(base) = allocated {
                    assert_eq!(array, base, "the array keeps its address");
                }
                allocated = Some(array);

                for pointer in from_array {
                    assert!(array <= pointer && pointer <= array.wrapping_add(N));
                }

                if remaining.is_empty() {
                    break;
                }
            }

            start = end;
        }

        (out, state.end())
    }

    fn reassemble_buffered_cut(bytes: &[u8], cuts: &[usize]) -> (Owned, Result<(), Error>) {
        reassemble_buffered_cut_with_limit::<MAX>(bytes, cuts)
    }

    /// Inputs aligned to record boundaries (or even split cleanly between a
    /// complete header and its complete payload) never allocate the buffer.
    #[test]
    fn aligned_inputs_do_not_allocate() {
        let first = encode([(2, &b"hello"[..])]);
        let second = encode([(4, &b""[..]), (6, &b"world"[..])]);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&first);
        bytes.extend_from_slice(&second);

        // Cut both between records (`first.len()`) and right between the first
        // record's 2-byte header and its 5-byte payload (`2`).
        for cuts in [&[][..], &[first.len()], &[2, first.len()]] {
            let mut state = State::<MAX>::default();
            let mut start = 0;

            for end in cuts.iter().copied().chain([bytes.len()]) {
                let mut records = state.resume(&bytes[start..end]);
                let mut steps = 0..=bytes.len();
                state = loop {
                    steps.next().expect("the parse ends");
                    match records.next().expect("ends with state") {
                        Ok(Item::Record(_)) => {}
                        Ok(Item::Incomplete(state)) => break state,
                        Err(error) => panic!("unexpected error: {error}"),
                    }
                };
                assert!(address(&state).is_none(), "no buffer allocated");
                start = end;
            }

            assert_eq!(state.end(), Ok(()));
        }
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
                assert_eq!(
                    reassemble_buffered_cut(&bytes, &cuts),
                    (vec![(ty, payload.clone())], Ok(()))
                );
            }
        }
    }

    /// A full-limit split payload followed in the same chunk by the start of
    /// another split record resets the buffer cursor before appending the next
    /// record's prefix.
    #[test]
    fn resets_buffer_after_completing_max_payload_before_trailing_record() {
        let first = vec![7; MAX];
        let second = vec![9; 4];
        let bytes = encode([(2, &first[..]), (4, &second[..])]);
        let first_len = encoded_len(2, &first);

        for cuts in [vec![3, first_len + 1], vec![3, first_len + 3]] {
            assert_eq!(
                reassemble_cut(&bytes, &cuts),
                (vec![(2, first.clone()), (4, second.clone())], Ok(()))
            );
            assert_eq!(
                reassemble_buffered_cut(&bytes, &cuts),
                (vec![(2, first.clone()), (4, second.clone())], Ok(()))
            );
        }
    }

    #[test]
    #[should_panic]
    fn resume_buffered_before_buffer_panics() {
        let _ = State::<MAX>::default().resume_buffered(1);
    }

    #[test]
    #[should_panic]
    fn resume_buffered_past_unwritten_space_panics() {
        let mut records = State::<MAX>::default().resume(&[0x02, 0x05, b'a']);
        let Some(Ok(Item::Incomplete(mut state))) = records.next() else {
            panic!("incomplete payload");
        };
        let space = state.buffer().len();
        assert_eq!(space, MAX - 1);
        let _ = state.resume_buffered(space + 1);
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
        assert_eq!(
            reassemble_buffered_cut(&bytes, &[2]),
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
                prop_assert_eq!(&outcome, &Ok(()));
                prop_assert_eq!(reassemble_buffered_cut_with_limit::<512>(&bytes, &cuts), (parsed, outcome));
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
                prop_assert_eq!(reassemble_buffered_cut(&bytes, &cuts), expect(&records));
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
                prop_assert_eq!(&outcome, &Err(Error::Truncated));
                prop_assert_eq!(reassemble_buffered_cut(bytes, &cuts), (parsed, outcome));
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
                let expected = reassemble_cut(&bytes, &[]);
                prop_assert_eq!(reassemble_cut(&bytes, &cuts), expected.clone());
                prop_assert_eq!(reassemble_buffered_cut(&bytes, &cuts), expected);
            }
        }
    }
}
