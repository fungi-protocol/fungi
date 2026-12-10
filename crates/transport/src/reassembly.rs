//! Incremental parsing of Lightning BOLT #1 TLV records ([`tlv`]) from a byte
//! stream that arrives in chunks of arbitrary size, each passed to the parser
//! as one input. Unlike a BOLT #1 TLV stream, record types are not required to
//! be strictly ascending or unique.
//!
//! A record whose announced payload length exceeds `N` is rejected as soon as
//! its header is parsed (with no allocation if the header arrived in one
//! slice). Any of its payload bytes already in the input, such as the rest of
//! a [`State::read_and_resume`] read, are ignored. At most one `N`-byte heap
//! buffer is allocated per [`State`] and reused across calls: [`State::resume`]
//! allocates it lazily, on the first header or payload split across input
//! slices, and [`State::read_and_resume`] on the first read, since it reads
//! into it.
//!
//! Bytes can be passed to [`State::resume`] as borrowed slices, or read
//! directly into the buffer and parsed with [`State::read_and_resume`] (or
//! `async_read_and_resume`, with the `tokio` feature).
//! If an input ends inside a record, parsing suspends, and resumes with the
//! next input. A payload that one borrowed input holds in full is yielded as a
//! slice of that input without allocating, even if its header began in an
//! earlier input.
//!
//! Parsed output is given as the [`Records`] lending iterator, which borrows
//! the input. Each [`Item::Record`] borrows from the input or the buffer via
//! the iterator, so it must be dropped before the next call to
//! [`next`](LendingIterator::next). When the input is used up, the iterator
//! yields an [`Item::Incomplete`] that owns the parse state for the next input,
//! so the state outlives the iterator. The state keeps the buffer, so the
//! buffer is allocated at most once.
//!
//! # Illustration
//!
//! Records: `[(2, "foo"), (4, "bar")]`.
//!
//! - `][` represents a boundary between a header and a value, or vice versa
//! - `┆` or `┆┆` marks the start or end of an input or read, of the stream, of
//!   the buffer, or of its written bytes
//! - `░░` represents areas outside the buffer or slice
//! - `===` under bytes represents bytes the parser has processed
//! - `_  _  _` represents bytes available for writing in the buffer
//!
//! Input slices are shown aligned to their offset in the overall stream, and
//! the buffer contents to their offset in the buffer.
//!
//! ## Example 1: two input `&[u8]`s, boundary in value bytes
//!
//! The following illustrates parsing when the data is already read and given as a
//! `&[u8]` input.
//!
//! The following depicts 4 bytes of input followed by 6 more bytes of input.
//!
//! ```text
//!      stream offset:     0  1  2  3  4  5  6  7  8  9
//!   input stream hex:     02 03 66 6f 6f 04 03 62 61 72
//!       input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                        ↑
//!
//!      stream offset:     0  1  2  3  4  5  6  7  8  9
//!            input 1: ░░┆[2  3][f  o┆░░░░░░░░░░░░░░░░░░
//!                        ↑
//!                         self.input points here in the input in the
//!                         initial state, which expects a header
//! ```
//!
//! First, the header of the first record, 2 bytes long with type 2 and length 3
//! is parsed, terminating the expecting header bytes phase. The values 2 and 3
//! are saved in the state itself.
//!
//! ```text
//!       input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                        ===== ↑
//!
//!      stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!            input 1: ░░┆[2  3][f  o┆░░░░░░░░░░░░░░░░░░
//!                        ===== ↑
//!                               self.input advanced to beginning
//!                               of value, state is (type 2, expecting
//!                               value of length 3 bytes).
//! ```
//!
//! The incomplete value is copied to the buffer, whose backing array is now
//! allocated.
//!
//! ```text
//!       input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                        =========== ↑
//!
//!      stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!            input 1: ░░┆[2  3][f  o┆░░░░░░░░░░░░░░░░░░
//!                        ===========
//!
//!      buffer offset:     0  1  2  3  4  5  6  7 …     … (N-1)┆
//!
//!  2 bytes in buffer: ░░┆[f  o┆┆_  _  _  _  _  _ …     … _┆░░░░░░   the buffer's backing
//!                                                                   array is N bytes long
//! ```
//!
//! At this point the buffer and state `{ ty: 2, len: 3 }` are suspended, and returned as the
//! last item from the iterator.
//!
//! The next chunk is 6 bytes. Parsing resumes by giving this input to the
//! suspended state, which constructs another iterator:
//!
//! ```text
//!       input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                        =========== ↑
//!
//!      stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!    dropped input 1: ░░┆[2  3][f  o┆░░░░░░░░░░░░░░░░░░░░░░░░░░
//!                        ===========
//!            input 2: ░░░░░░░░░░░░░░░┆o][4  3][b  a  r]┆░░░░░░░
//!                                    ↑
//!                                     self.input position, expecting 1 more byte
//!                                     (expecting 3 total, 2 already in the buffer)
//!
//!      buffer offset:     0  1  2  3  4  5  6  7  8  9
//!
//!  2 bytes in buffer: ░░┆[f  o┆┆_  _  _  _  _  _ …
//! ```
//!
//! The remainder of the value is copied into the buffer to make it contiguous,
//! and the first tlv record can be emitted:
//!
//! ```text
//!       input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                        ============== ↑
//!
//!      stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!    dropped input 1: ░░┆[2  3][f  o┆░░░░░░░░░░░░░░░░░░░░░░░░░░
//!                        ===========
//!            input 2: ░░░░░░░░░░░░░░░┆o][4  3][b  a  r]┆░░░░░░░
//!                                     = ↑
//!                                        self.input position after
//!                                        reassembling (2, "foo")
//!
//!      buffer offset:     0  1  2  3  4  5  6  7  8  9
//!
//!  3 bytes in buffer: ░░┆[f  o  o]┆_  _  _  _  _  …
//! ```
//!
//! After emitting the record, whose value borrows from the buffer, the state
//! expects the header of next 2nd record. The buffer is actually cleared as
//! part of the record emission itself, by setting the buffer length to 0, while
//! the backing array remains allocated.
//!
//! ```text
//!       input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                        ============== ↑
//!
//!      stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!    dropped input 1: ░░┆[2  3][f  o┆░░░░░░░░░░░░░░░░░░░░░░░░░░
//!                        ===========
//!            input 2: ░░░░░░░░░░░░░░░┆o][4  3][b  a  r]┆░░░░░░░
//!                                     = ↑
//!                                        self.input position after
//!                                        emitting (2, &"foo") from iterator
//!
//!      buffer offset:     0  1  2  3  4  5  6  7  8  9
//!
//!  0 bytes in buffer: ░░┆┆f  o  o  _  _  _  _  _  …
//!                         =======
//! ```
//!
//! Having read the header, we next expect a 3 byte value:
//!
//! ```text
//!       input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                        ==================== ↑
//!
//!      stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!    dropped input 1: ░░┆[2  3][f  o┆░░░░░░░░░░░░░░░░░░░░░░░░░
//!                        ===========
//!            input 2: ░░░░░░░░░░░░░░░┆o][4  3][b  a  r]┆░░░░░░
//!                                     ======= ↑
//!                                              self.input advanced to beginning
//!                                              of value, state is (ty: 4, len: 3)
//!
//!  0 bytes in buffer
//! ```
//!
//! Since 3 bytes are available in the input, the second record can be emitted
//! without copying to the buffer, instead slicing input 2.
//!
//! ```text
//!       input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                        ============================= ↑
//!
//!      stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!    dropped input 1: ░░┆[2  3][f  o┆░░░░░░░░░░░░░░░░░░░░░░░░░
//!                        ===========
//!            input 2: ░░░░░░░░░░░░░░░┆o][4  3][b  a  r]┆░░░░░░
//!                                     ================ ↑
//!                                                       self.input position after
//!                                                       emitting (4, &"bar") from iterator
//!
//!  0 bytes in buffer
//! ```
//!
//! After this the state is suspended again, expecting a header with an empty
//! (but allocated) buffer.
//!
//! ```text
//!       input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                        ============================= ↑
//!
//!      stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!    dropped input 1: ░░┆[2  3][f  o┆░░░░░░░░░░░░░░░░░░░░░░░░░
//!                        ===========
//!    dropped input 2: ░░░░░░░░░░░░░░░┆o][4  3][b  a  r]┆░░░░░░
//!                                     =================↑
//!                                                       self.input position after
//!                                                       emitting (4, &"bar") from iterator
//!
//!  0 bytes in buffer
//! ```
//!
//! If this is the end of the input stream, calling `.end()` here will succeed,
//! because the state is expecting a header and the buffer is empty. If there
//! was anything in the buffer, ending the stream parsing would error with a
//! truncated record. In either case the buffer's backing array will be dropped.
//!
//! ## Example 2: two input `&[u8]`s, boundary in header bytes
//!
//! The header of the first record is split: the first input is 1 byte, the
//! second 9.
//!
//! ```text
//!        stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!         input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                          ↑
//!
//!              input 1: ░░┆[2┆░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░
//!                          ↑
//!                           self.input in the initial state,
//!                           which expects a header
//! ```
//!
//! This one byte is not a complete header, so it has to be buffered.
//! The buffer's backing array is now allocated, and the state is suspended,
//! still expecting a header.
//!
//! ```text
//!         input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                          == ↑
//!
//!        stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!              input 1: ░░┆[2┆░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░
//!                          ==
//!
//!        buffer offset:     0  1  2  3  4  5  6  7  8  9
//!
//!     1 byte in buffer: ░░┆[2┆┆_  _  _  _  …
//! ```
//!
//! The next input provides 9 more bytes of input. `MAX_HEADER_LEN` is 18, and
//! the buffer only contains a single byte, so in this case, all 9 are appended
//! in case this header is long. When available, up to 17 bytes will be copied in
//! the expecting header state.
//!
//! ```text
//!         input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                          == ↑
//!
//!        stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!      dropped input 1: ░░┆[2┆░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░
//!                          ==
//!
//!              input 2: ░░░░░░┆3][f  o  o][4  3][b  a  r]┆░░░░░░░░░░░░
//!                             ↑
//!                              self.input position, not advanced yet
//!
//!        buffer offset:     0  1  2  3  4  5  6  7  8  9
//!
//!   10 bytes in buffer: ░░┆[2  3][f  o  o][4  3][b  a  r]┆_  …
//! ```
//!
//! The 2 byte header (type 2, length 3) is parsed from the buffer. Since the
//! buffer contained 1 byte, `self.input` must be advanced by 2-1 = 1 byte,
//! which aligns it to the first byte of the value. The buffer is cleared,
//! effectively discarding the 8 trailing bytes that were copied into
//! it before the header length was determined, by setting its length to 0.
//!
//! ```text
//!         input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                          ===== ↑
//!
//!        stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!      dropped input 1: ░░┆[2┆░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░
//!                          ==
//!
//!              input 2: ░░░░░░┆3][f  o  o][4  3][b  a  r]┆░░░░░░░░░░░░
//!                              = ↑
//!                                 self.input advanced to beginning of value,
//!                                 state is (ty: 2, len: 3)
//!
//!        buffer offset:     0  1  2  3  4  5  6  7  8  9
//!
//!    0 bytes in buffer: ░░┆┆2  3  f  o  o  4  3  b  a  r  _  …
//!                           ====
//! ```
//!
//! All 3 bytes of the value are in input 2 and the buffer is empty, so the
//! record is emitted without copying, slicing input 2. The second record
//! follows as in the first illustration.
//!
//! ```text
//!         input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                          ============== ↑
//!
//!        stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!      dropped input 1: ░░┆[2┆░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░
//!                          ==
//!
//!              input 2: ░░░░░░┆3][f  o  o][4  3][b  a  r]┆░░░░░░░░░░░░
//!                              ========== ↑
//!                                          self.input position after
//!                                          emitting (2, &"foo") from iterator
//!
//!    0 bytes in buffer
//! ```
//!
//! ## Example 3: Reading directly into the buffer
//!
//! With [`State::read_and_resume`] the parser isn't given input slices. Instead,
//! each read directly appends to the buffer, up to the available capacity.
//! Records are then parsed as before, with TLV values always borrowing from the
//! buffer, instead of from either the buffer or the input slices.
//!
//! In this example, the first read returns 8 bytes, the second 2.
//!
//! ```text
//!        stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!         input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                          ↑
//!               read 1: ░░┆[2  3][f  o  o][4  3][b┆░░░░░░░░░
//!
//!        buffer offset:     0  1  2  3  4  5  6  7  8  9
//!
//!    8 bytes in buffer: ░░┆[2  3][f  o  o][4  3][b┆┆_  _  _  _  …
//!                          ↑
//!                           start = 0, end = 8
//! ```
//!
//! The header (type 2, length 3) is parsed in place, and the value is whole in
//! the buffer, so the record is emitted borrowing from it. Nothing is copied.
//!
//! ```text
//!        stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!         input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                          ============== ↑
//!               read 1: ░░┆[2  3][f  o  o][4  3][b┆░░░░░░░░░
//!                          ==============
//!
//!        buffer offset:     0  1  2  3  4  5  6  7  8  9
//!
//!    3 bytes in buffer: ░░┆[2  3][f  o  o][4  3][b┆┆_  _  _  _  …
//!                          ============== ↑
//!                                          start = 5, end = 8,
//!                                          after emitting (2, &"foo")
//! ```
//!
//! The header (type 4, length 3) is parsed next.
//!
//! ```text
//!        stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!         input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                          ==================== ↑
//!               read 1: ░░┆[2  3][f  o  o][4  3][b┆░░░░░░░░░
//!                          ====================
//!
//!        buffer offset:     0  1  2  3  4  5  6  7  8  9
//!
//!     1 byte in buffer: ░░┆[2  3][f  o  o][4  3][b┆┆_  _  _  _  …
//!                          ==================== ↑
//!                                                start = 7, end = 8,
//!                                                state is (ty: 4, len: 3)
//! ```
//!
//! Since only 1 of the 3 bytes of the next value is available, the parse state
//! is suspended. Before suspension, the unparsed byte is moved to the start of
//! the array with `copy_within(7..8, 0)`, so the next read has the rest of the
//! array to write into.
//!
//! ```text
//!        stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!         input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                          ==================== ↑
//!               read 1: ░░┆[2  3][f  o  o][4  3][b┆░░░░░░░░░
//!                          ====================
//!
//!        buffer offset:     0  1  2  3  4  5  6  7  8  9
//!
//!     1 byte in buffer: ░░┆[b┆┆_  _  _  _  …
//!                          ↑
//!                           start = 0, end = 1
//! ```
//!
//! The second read then appends the last 2 bytes of the input stream:
//!
//! ```text
//!        stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!         input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                          ==================== ↑
//!               read 1: ░░┆[2  3][f  o  o][4  3][b┆░░░░░░░░░
//!                          ====================
//!               read 2: ░░░░░░░░░░░░░░░░░░░░░░░░░░░┆a  r]┆░░
//!
//!        buffer offset:     0  1  2  3  4  5  6  7  8  9
//!
//!    3 bytes in buffer: ░░┆[b  a  r]┆_  _  _  _  …
//!                          ↑
//!                           start = 0, end = 3
//! ```
//!
//! The value is both complete and contiguous within the buffer, available for
//! borrowing by the next emitted record.
//!
//! ```text
//!        stream offset:     0  1  2  3  4  5  6  7  8  9
//!
//!         input stream:   ┆[2  3][f  o  o][4  3][b  a  r]┆
//!                          ============================= ↑
//!               read 1: ░░┆[2  3][f  o  o][4  3][b┆░░░░░░░░░
//!                          =======================
//!               read 2: ░░░░░░░░░░░░░░░░░░░░░░░░░░░┆a  r]┆░░
//!                                                   ====
//!
//!        buffer offset:     0  1  2  3  4  5  6  7  8  9
//!
//!    0 bytes in buffer: ░░┆┆b  a  r  _  _  _  _  …
//!                           =======
//!                          ↑
//!                           start = 0, end = 0,
//!                           after emitting (4, &"bar")
//! ```

use crate::tlv::{self, Error, MAX_HEADER_LEN, TypedSlice};

/// The parse state between inputs: reading a record's header, or its payload.
///
/// When the buffer holds an incomplete header, once enough bytes of input are
/// added, the type and length are decoded into the parser state. If the
/// buffer is only used to suspend parsing then it will only ever contain
/// part of a header or part of a value at any one time, so `N` constrains the
/// value size, not the total size of the TLV record.
///
/// `N` limits the payload length and must be at least 18, the length of the
/// longest TLV header, which [`resume`](Self::resume) and
/// [`read_and_resume`](Self::read_and_resume) check at compile time.
#[derive(Default)]
pub struct State<const N: usize> {
    /// Bytes not yet parsed: read by `read_and_resume`, or the prefix of an
    /// incomplete header or payload saved from earlier inputs.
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
    /// The tail is never empty, so a read into it returns 0 only at the end of
    /// the stream. Between inputs, the state buffers fewer than `N` bytes,
    /// because a partial header is shorter than 18 bytes and a partial payload
    /// is shorter than its length, which is at most `N`.
    fn buffer(&mut self) -> &mut [u8] {
        const { assert!(N >= MAX_HEADER_LEN) };

        self.buffer.writable()
    }

    /// Reads from `reader` into the free part of the buffer, at most `N` bytes,
    /// and resumes parsing with the bytes read. Returns `None` once the read
    /// returns 0, leaving the state in `self` for [`end`](Self::end).
    ///
    /// The bytes read are kept before parsing starts, so the next read cannot
    /// overwrite them. If the read fails, no bytes are buffered and the parse
    /// state is unchanged (the buffer may have been allocated). Otherwise the
    /// state moves into the returned [`Records`], and `self` holds the default
    /// state until the caller stores the one [`Item::Incomplete`] carries.
    ///
    /// # Panics
    ///
    /// Panics if `reader` returns a length longer than the slice it was given.
    pub fn read_and_resume(
        &mut self,
        reader: &mut impl std::io::Read,
    ) -> std::io::Result<Option<Records<'static, N>>> {
        let len = reader.read(self.buffer())?;

        Ok(self.fill_and_resume(len))
    }

    /// Like [`read_and_resume`](Self::read_and_resume), reading from an
    /// `AsyncRead`.
    ///
    /// Cancel safe, provided `reader`'s `read` is: the read is the only await,
    /// and the parse state changes only after it returns.
    #[cfg(any(feature = "tokio", test))]
    pub async fn async_read_and_resume(
        &mut self,
        reader: &mut (impl tokio::io::AsyncRead + Unpin),
    ) -> std::io::Result<Option<Records<'static, N>>> {
        let len = tokio::io::AsyncReadExt::read(reader, self.buffer()).await?;

        Ok(self.fill_and_resume(len))
    }

    fn fill_and_resume(&mut self, len: usize) -> Option<Records<'static, N>> {
        self.buffer.fill(len);

        std::num::NonZeroUsize::new(len).map(|_| std::mem::take(self).resume_buffered())
    }

    /// Resumes parsing with the buffered bytes: any partial record left by the
    /// last resume, then the bytes read since.
    fn resume_buffered(self) -> Records<'static, N> {
        Records {
            input: &[],
            buffer: self.buffer,
            reading: Some(self.reading),
        }
    }

    /// Checks the state once the stream has ended. Fails with
    /// [`Error::Truncated`] if the stream ended inside a record.
    pub fn end(self) -> Result<(), Error> {
        match (self.reading, self.buffer.len()) {
            (Reading::Header, 0) => Ok(()),
            _ => Err(Error::Truncated),
        }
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
        assert!(
            len <= unwritten.len(),
            "a read returns no more bytes than it was given room for"
        );
        self.end += len;
    }

    /// Appends `bytes`, and returns the unparsed buffered slice.
    fn append(&mut self, bytes: &[u8]) -> &[u8] {
        let array = self
            .array
            .get_or_insert_with(|| vec![0; N].into_boxed_slice().try_into().expect("N bytes"));

        debug_assert!(self.end + bytes.len() <= N);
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

        &self
            .array
            .as_deref()
            .expect("buffer cannot be None if it currently holds more than 0 bytes")[start..end]
    }

    /// Shifts any unparsed bytes back to the start of `array`.
    ///
    /// `copy_within` does not make parsing quadratic, even if a peer sends one
    /// byte at a time. A byte read into `array` by `read_and_resume` is moved at
    /// most once: it is moved only when parsing suspends, as part of the header
    /// or payload being suspended, which is parsed before `start` advances again.
    /// A byte copied into `array` by `resume` is never moved, because `resume`
    /// only buffers the prefix of one header or payload, which starts the array.
    /// So the bytes moved never exceed the bytes received, and each move is
    /// shorter than `N` bytes.
    fn compact(&mut self) {
        let len = self.len();
        if self.start != 0
            && let Some(array) = self.array.as_deref_mut()
        {
            array.copy_within(self.start..self.end, 0);
        }
        self.start = 0;
        self.end = len;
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
    /// - `Ok(Some((ty, len)))`: `len <= N`, and the header's bytes are consumed
    ///   from `self.buffer` and `self.input`.
    /// - `Ok(None)`: fewer than a full header's bytes were available; all of
    ///   `self.input` has been appended to `self.buffer` and `self.input` is empty.
    /// - `Err`: a BigSize integer was non-minimal or the announced length exceeded `N`.
    fn read_header(&mut self) -> Result<Option<(u64, usize)>, Error> {
        let held = self.buffer.len();
        let bytes = &self.input[..self.input.len().min(MAX_HEADER_LEN.saturating_sub(held))];
        let mut rest = if held == 0 {
            bytes
        } else {
            self.buffer.append(bytes)
        };

        let available = rest.len();
        let Some((ty, len)) = tlv::parse_header(&mut rest)? else {
            // `MAX_HEADER_LEN` bytes suffice to finish or reject any header, so
            // `available < MAX_HEADER_LEN`: if `held > 0`, `bytes` was all of
            // `self.input` and is already copied; if `held == 0`, copy it now.
            if held == 0 {
                self.buffer.append(bytes);
            }
            debug_assert_eq!(self.buffer.len(), held + self.input.len());
            self.input = &[];
            return Ok(None);
        };

        // Advance past the header. `held` bytes were already in the
        // buffer before `bytes` were appended from `self.input`.
        let header_len = available - rest.len();
        if let Some(from_input) = header_len.checked_sub(held) {
            self.input = &self.input[from_input..];
            self.buffer.clear();
        } else {
            self.buffer.take(header_len);
        }

        Ok(Some((ty, check_len(len, N)?)))
    }

    fn suspend<T>(&mut self, reading: Reading) -> Item<T, N> {
        self.buffer.compact();
        Item::Incomplete(State {
            buffer: std::mem::take(&mut self.buffer),
            reading,
        })
    }

    /// Parses the next complete record from `self.buffer` and `self.input`. If
    /// they hold no complete record, moves the partial record, if any, into the
    /// [`State`] of the yielded [`Item::Incomplete`].
    fn read(&mut self, reading: Reading) -> Result<Item<&[u8], N>, Error> {
        let (ty, len) = match reading {
            Reading::Header => {
                // `next` calls `read` again after the last record, so an empty
                // buffer and input is how every chunk ends. Whether the stream
                // may end here is for `end` to decide.
                if self.buffer.is_empty() && self.input.is_empty() {
                    return Ok(self.suspend(reading));
                }

                match self.read_header()? {
                    Some(header) => header,
                    None => return Ok(self.suspend(Reading::Header)),
                }
            }

            Reading::Payload { ty, len } => (ty, len),
        };

        // A payload that lies within the input is lent from it, without
        // allocating. One of length zero is complete without any input, which
        // is why the input is not checked for being empty here, unlike for a
        // header.
        if self.buffer.is_empty()
            && let Some((value, rest)) = self.input.split_at_checked(len)
        {
            self.input = rest;
            self.reading = Some(Reading::Header);
            return Ok(Item::Record(TypedSlice { ty, value }));
        }

        let need = len.saturating_sub(self.buffer.len());
        let (value_input_bytes, rest) = self.input.split_at(self.input.len().min(need));
        self.input = rest;
        if !value_input_bytes.is_empty() {
            self.buffer.append(value_input_bytes);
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

    /// Parses `bytes` split at `cuts` by reading each chunk with
    /// [`State::read_and_resume`], in several reads when a chunk exceeds the
    /// free part of the buffer.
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

                let Some(mut records) = state.read_and_resume(&mut remaining).unwrap() else {
                    break;
                };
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

                let array = state.buffer.ptr().expect("allocated by State::buffer");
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
                assert!(state.buffer.ptr().is_none(), "no buffer allocated");
                start = end;
            }

            assert_eq!(state.end(), Ok(()));
        }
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

    /// A read that claims more bytes than it was given room for is refused,
    /// instead of marking bytes that were never written.
    #[test]
    #[should_panic = "no more bytes than it was given room for"]
    fn read_and_resume_refuses_a_read_that_overstates_its_length() {
        let _ = State::<MAX>::default().read_and_resume(&mut Overstates);
    }

    /// A read of zero bytes leaves the state in place, so `end` still sees a
    /// record that the stream ended inside.
    #[test]
    fn an_empty_read_keeps_the_state_for_end() {
        let mut state = State::<MAX>::default();
        let Some(mut records) = state.read_and_resume(&mut &[0x02][..]).unwrap() else {
            panic!("records");
        };
        let Some(Ok(Item::Incomplete(suspended))) = records.next() else {
            panic!("the parse state");
        };
        state = suspended;

        assert!(state.read_and_resume(&mut &[][..]).unwrap().is_none());
        assert_eq!(state.end(), Err(Error::Truncated));
    }

    /// A failed read leaves the state in place, so a retry still completes
    /// the record.
    #[test]
    fn a_failed_read_keeps_the_state() {
        let mut state = State::<MAX>::default();
        let Some(Ok(Item::Incomplete(suspended))) = state
            .read_and_resume(&mut &[0x02, 0x01][..])
            .unwrap()
            .expect("records")
            .next()
        else {
            panic!("the parse state");
        };
        state = suspended;

        assert!(state.read_and_resume(&mut Interrupted).is_err());

        let mut records = state
            .read_and_resume(&mut &b"a"[..])
            .unwrap()
            .expect("records");
        let Some(Ok(Item::Record(TypedSlice { ty, value }))) = records.next() else {
            panic!("a record");
        };
        assert_eq!((ty, value), (2, &b"a"[..]));
    }

    /// A reader that claims to have read one byte more than it was given room
    /// for, which `read_and_resume` must refuse.
    struct Overstates;

    impl std::io::Read for Overstates {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            Ok(buf.len() + 1)
        }
    }

    /// A reader whose every read fails with `Interrupted`.
    struct Interrupted;

    impl std::io::Read for Interrupted {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::Interrupted.into())
        }
    }

    /// Dropping `async_read_and_resume` while it waits, as `select!` does,
    /// loses no bytes: a later read still completes the record.
    #[tokio::test]
    async fn a_canceled_async_read_loses_nothing() {
        let (mut peer, mut stream) = tokio::io::duplex(64);
        let mut state = State::<MAX>::default();

        tokio::io::AsyncWriteExt::write_all(&mut peer, &[0x02, 0x05, b'a'])
            .await
            .unwrap();
        let Some(Ok(Item::Incomplete(suspended))) = state
            .async_read_and_resume(&mut stream)
            .await
            .unwrap()
            .expect("records")
            .next()
        else {
            panic!("the parse state");
        };
        state = suspended;

        let waiting = state.async_read_and_resume(&mut stream);
        let timeout = tokio::time::timeout(std::time::Duration::from_millis(1), waiting);
        assert!(timeout.await.is_err());

        tokio::io::AsyncWriteExt::write_all(&mut peer, b"bcde")
            .await
            .unwrap();
        let mut records = state
            .async_read_and_resume(&mut stream)
            .await
            .unwrap()
            .expect("records");
        let Some(Ok(Item::Record(TypedSlice { ty, value }))) = records.next() else {
            panic!("a record");
        };
        assert_eq!((ty, value), (2, &b"abcde"[..]));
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
                assert_eq!(reassemble_buffered_cut(&bytes, &[cut]), expected);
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
                prop_assert_eq!(&outcome, &Ok(()));
                prop_assert_eq!(reassemble_buffered_cut_with_limit::<512>(&bytes, &cuts), (parsed, outcome));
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
                prop_assert_eq!(reassemble_buffered_cut(&bytes, &cuts), expected_until_too_large(&records));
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
                prop_assert_eq!(&outcome, &Err(Error::Truncated));
                prop_assert_eq!(reassemble_buffered_cut(bytes, &cuts), (parsed, outcome));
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
                let expected = reassemble_cut(&bytes, &[]);
                prop_assert_eq!(reassemble_cut(&bytes, &cuts), expected.clone());
                prop_assert_eq!(reassemble_buffered_cut(&bytes, &cuts), expected);
            }
        }
    }
}
