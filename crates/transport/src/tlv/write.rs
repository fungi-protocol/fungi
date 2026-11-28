//! Encoding of records, header first.
//!
//! A value is written once, asynchronously, to an [`AsyncWriteAll`], which
//! decides whether to buffer. The synchronous [`EncodableValue::write_value`]
//! and [`KnownSizeTlv::encode`] run the same code over a [`Write`].

use std::future::Future;
use std::io::{self, Write};
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use super::{MAX_HEADER_LEN, TypedSlice, bigsize};

/// A destination for bytes written asynchronously. It decides whether to
/// buffer them.
pub trait AsyncWriteAll: Send {
    /// Writes all of `buf` to the destination.
    fn write_all(&mut self, buf: &[u8]) -> impl Future<Output = io::Result<()>> + Send;
}

#[cfg(any(feature = "tokio", test))]
impl<W: tokio::io::AsyncWrite + Unpin + Send> AsyncWriteAll for W {
    async fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        tokio::io::AsyncWriteExt::write_all(self, buf).await
    }
}

/// The value of a TLV record, without its type and length.
pub trait EncodableValue: Sync {
    /// Writes the value to `out`. Fails only if writing to `out` fails.
    ///
    /// Waits only on `out`, so that [`write_value`](Self::write_value) can run
    /// it over a [`Write`].
    fn async_write_value(
        &self,
        out: &mut impl AsyncWriteAll,
    ) -> impl Future<Output = io::Result<()>> + Send;

    /// Writes the value to `out`, through
    /// [`async_write_value`](Self::async_write_value).
    fn write_value(&self, out: &mut (impl Write + Send)) -> io::Result<()> {
        run_now(self.async_write_value(&mut SyncWriter(out)))
    }
}

/// An [`EncodableValue`] whose length is known before it is written, allowing
/// the header to be written without buffering the value.
pub trait KnownSizeValue: EncodableValue {
    /// Returns the number of bytes
    /// [`async_write_value`](EncodableValue::async_write_value) writes.
    fn value_length(&self) -> usize;
}

/// A record: an [`EncodableValue`] and its type.
pub trait Tlv: EncodableValue {
    /// Returns the type of the record that holds the value.
    fn value_type(&self) -> u64;
}

/// A [`Tlv`] whose value is a [`KnownSizeValue`], so the record can be
/// written header first.
pub trait KnownSizeTlv: Tlv + KnownSizeValue {
    /// Returns the length of the whole record, header included.
    fn encoded_length(&self) -> usize {
        let value_length = self.value_length();

        bigsize::width(self.value_type()) + bigsize::width(value_length as u64) + value_length
    }

    /// Writes the record to `out`.
    ///
    /// Panics if [`async_write_value`](EncodableValue::async_write_value) writes
    /// more or fewer bytes than [`value_length`](KnownSizeValue::value_length),
    /// unless writing to `out` fails first. A value that writes more panics
    /// before the extra bytes reach `out`.
    fn async_encode(
        &self,
        out: &mut impl AsyncWriteAll,
    ) -> impl Future<Output = io::Result<()>> + Send {
        async move {
            let mut header = [0; MAX_HEADER_LEN];
            let mut rest = &mut header[..];
            bigsize::write(&mut rest, self.value_type()).expect("the header fits");
            bigsize::write(&mut rest, self.value_length() as u64).expect("the header fits");
            let header_len = MAX_HEADER_LEN - rest.len();

            let mut out = ExactWriter::new(out, self.encoded_length());
            out.write_all(&header[..header_len]).await?;
            self.async_write_value(&mut out).await?;
            out.finish();

            Ok(())
        }
    }

    /// Writes the record to `out`, through
    /// [`async_encode`](Self::async_encode), and panics in the same cases.
    fn encode(&self, out: &mut (impl Write + Send)) -> io::Result<()> {
        run_now(self.async_encode(&mut SyncWriter(out)))
    }
}

impl<T: Tlv + KnownSizeValue> KnownSizeTlv for T {}

/// Copies the value into a buffer.
impl<T: Tlv> From<&T> for TypedSlice<Vec<u8>> {
    fn from(record: &T) -> Self {
        let mut value = Vec::new();
        record
            .write_value(&mut value)
            .expect("a Vec takes every byte");

        Self {
            ty: record.value_type(),
            value,
        }
    }
}

impl<T: AsRef<[u8]> + Sync> EncodableValue for TypedSlice<T> {
    async fn async_write_value(&self, out: &mut impl AsyncWriteAll) -> io::Result<()> {
        out.write_all(self.value.as_ref()).await
    }
}

impl<T: AsRef<[u8]> + Sync> KnownSizeValue for TypedSlice<T> {
    fn value_length(&self) -> usize {
        self.value.as_ref().len()
    }
}

impl<T: AsRef<[u8]> + Sync> Tlv for TypedSlice<T> {
    fn value_type(&self) -> u64 {
        self.ty
    }
}

/// A [`Write`] as an [`AsyncWriteAll`]. Its writes never wait.
struct SyncWriter<'a, W>(&'a mut W);

impl<W: Write + Send> AsyncWriteAll for SyncWriter<'_, W> {
    async fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.0.write_all(buf)
    }
}

/// Runs `future` to completion in one poll. Panics if it waits, which an
/// encoding over a [`SyncWriter`] does only if a value waits on something
/// other than its writer.
fn run_now<F: Future>(future: F) -> F::Output {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("a value waited on something other than its writer"),
    }
}

/// Writes `expected` bytes to `inner`. Panics if writing more than that is
/// attempted, and in [`ExactWriter::finish`] if fewer were written.
struct ExactWriter<'a, W> {
    inner: &'a mut W,
    expected: usize,
    written: usize,
}

impl<'a, W> ExactWriter<'a, W> {
    fn new(inner: &'a mut W, expected: usize) -> Self {
        Self {
            inner,
            expected,
            written: 0,
        }
    }

    fn finish(self) {
        assert!(
            self.written == self.expected,
            "incorrect number of bytes written"
        );
    }
}

impl<W: AsyncWriteAll> AsyncWriteAll for ExactWriter<'_, W> {
    async fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        let remaining = self.expected - self.written;
        assert!(buf.len() <= remaining, "write exceeds expected size");

        self.inner.write_all(buf).await?;
        self.written += buf.len();

        Ok(())
    }
}

/// Writes the records to `out`, in order.
pub fn encode(
    records: impl IntoIterator<Item = impl KnownSizeTlv>,
    mut out: impl Write + Send,
) -> io::Result<()> {
    for record in records {
        record.encode(&mut out)?;
    }

    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::future::Future;
    use std::io;

    use proptest::prelude::*;

    use super::{AsyncWriteAll, EncodableValue, KnownSizeTlv, KnownSizeValue, Tlv};
    use crate::tlv::TypedSlice;
    use crate::tlv::tests::{encode_owned, generate, vectors};

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    /// A writer that waits before each write, so an encoding into it must
    /// suspend and resume.
    #[derive(Default)]
    struct Yielding(Vec<u8>);

    impl AsyncWriteAll for Yielding {
        async fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
            tokio::task::yield_now().await;
            self.0.extend_from_slice(buf);
            Ok(())
        }
    }

    #[test]
    fn encodes_the_type_the_length_then_the_payload() {
        for (records, bytes) in vectors() {
            assert_eq!(encode_owned(&records), bytes);
        }
    }

    /// A record that announces a value of `announced` bytes and writes
    /// `written` bytes.
    struct Mislabeled {
        announced: usize,
        written: usize,
    }

    impl EncodableValue for Mislabeled {
        async fn async_write_value(&self, out: &mut impl AsyncWriteAll) -> io::Result<()> {
            out.write_all(&vec![0; self.written]).await
        }
    }

    impl KnownSizeValue for Mislabeled {
        fn value_length(&self) -> usize {
            self.announced
        }
    }

    impl Tlv for Mislabeled {
        fn value_type(&self) -> u64 {
            2
        }
    }

    #[test]
    #[should_panic(expected = "write exceeds expected size")]
    fn encoding_panics_on_a_value_longer_than_announced() {
        let record = Mislabeled {
            announced: 2,
            written: 3,
        };

        record.encode(&mut Vec::new()).unwrap();
    }

    #[test]
    #[should_panic(expected = "incorrect number of bytes written")]
    fn encoding_panics_on_a_value_shorter_than_announced() {
        let record = Mislabeled {
            announced: 2,
            written: 1,
        };

        record.encode(&mut Vec::new()).unwrap();
    }

    /// A value that waits on something other than its writer.
    struct Waits;

    impl EncodableValue for Waits {
        async fn async_write_value(&self, _: &mut impl AsyncWriteAll) -> io::Result<()> {
            tokio::task::yield_now().await;
            Ok(())
        }
    }

    #[test]
    #[should_panic(expected = "a value waited on something other than its writer")]
    fn writing_synchronously_panics_if_a_value_waits() {
        Waits.write_value(&mut Vec::new()).unwrap();
    }

    #[test]
    fn async_encodes_to_a_tokio_writer() {
        let mut out = Vec::new();

        block_on(
            TypedSlice {
                ty: 2,
                value: b"first",
            }
            .async_encode(&mut out),
        )
        .unwrap();

        assert_eq!(out, b"\x02\x05first");
    }

    proptest! {
        /// The records are written one after another to the same output,
        /// which grows by the encoded length of each.
        #[test]
        fn encoded_length_is_the_length_written(records in generate()) {
            let mut out = Vec::new();
            let mut expected_len = 0;

            for (ty, value) in records {
                let record = TypedSlice { ty, value };
                record.encode(&mut out).unwrap();
                expected_len += record.encoded_length();

                prop_assert_eq!(expected_len, out.len());
            }
        }

        /// The records are written one after another to the same output.
        #[test]
        fn async_encoding_writes_what_encoding_writes(records in generate()) {
            let mut out = Yielding::default();

            for (ty, value) in &records {
                let record = TypedSlice { ty: *ty, value };

                block_on(record.async_encode(&mut out)).unwrap();
            }

            prop_assert_eq!(out.0, encode_owned(&records));
        }

        #[test]
        fn converts_to_an_owned_record(records in generate()) {
            for (ty, value) in records {
                let record = TypedSlice { ty, value: &value[..] };

                prop_assert_eq!(TypedSlice::<Vec<u8>>::from(&record), TypedSlice { ty, value: value.clone() });
            }
        }
    }
}
