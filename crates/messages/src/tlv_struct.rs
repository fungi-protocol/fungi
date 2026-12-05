//! A message whose [`WireValue`](crate::WireValue) is the TLV stream of its
//! fields.

/// Defines a message: a struct, its constructor and getters, its message type
/// as `TLV_TYPE`, its [`WireValue`](crate::WireValue) as a TLV stream of its
/// fields, and a [`Tlv`](fungi_transport::tlv::Tlv) of `TLV_TYPE`.
///
/// The message is written as `message_type => struct Name`, where
/// `message_type` is a variant of a `#[repr(u64)]` enum, and each field once,
/// as `type => name: Type`, where `type` is an integer literal, so encoding
/// and decoding cannot disagree on a field's type. The field types must
/// increase in the order written, which a constant assertion checks at
/// compile time. Every field is required, and each getter returns a copy, so
/// every field type must be `Copy`. Every field type must be a
/// [`WireValue`](crate::WireValue) and a
/// [`KnownSizeValue`](fungi_transport::tlv::KnownSizeValue), so the length of
/// the message is known before it is written, without a buffer.
///
/// Attributes written before the message apply to the struct alone, not to
/// the impls the macro generates, so a `#[cfg]` there would remove the struct
/// and leave the impls. To compile a message conditionally, put the `#[cfg]`
/// on the macro call.
///
/// Attributes written before a field apply to its getter alone, so a `#[cfg]`
/// there would remove the getter and leave the field in the struct and in
/// the TLV stream.
///
/// A getter is an inherent method, so it shadows a trait method of the same
/// name: for a field named `value_type`, `message.value_type()` returns the
/// field, and only `Tlv::value_type(&message)` returns the message type.
macro_rules! tlv_struct {
    (
        $(#[$attr:meta])*
        $message_ty:path => $vis:vis struct $name:ident {
            $(
                $(#[$field_attr:meta])*
                $ty:literal => $field:ident: $field_ty:ty,
            )+
        }
    ) => {
        $(#[$attr])*
        $vis struct $name {
            $($field: $field_ty,)+
        }

        const _: () = assert!(
            $crate::tlv_struct::increasing(&[$($ty),+]),
            "field types must increase",
        );

        impl $name {
            /// The message type.
            $vis const TLV_TYPE: u64 = $message_ty as u64;

            #[allow(clippy::too_many_arguments, reason = "a message takes one parameter per field")]
            $vis fn new($($field: $field_ty),+) -> Self {
                Self { $($field),+ }
            }

            $(
                $(#[$field_attr])*
                $vis fn $field(&self) -> $field_ty {
                    self.$field
                }
            )+
        }

        impl $crate::DecodableValue for $name {
            fn decode(
                record: ::fungi_transport::tlv::TypedSlice<&[u8]>,
            ) -> ::core::result::Result<Self, $crate::Error> {
                let mut fields = $crate::fields::Reader::new(record.value);
                $(let $field = <$field_ty as $crate::DecodableValue>::decode(fields.required($ty)?)?;)+
                fields.finish()?;

                ::core::result::Result::Ok(Self { $($field),+ })
            }
        }

        impl ::fungi_transport::tlv::KnownSizeValue for $name {
            #[inline]
            fn value_length(&self) -> usize {
                0 $(+ ::fungi_transport::tlv::KnownSizeTlv::encoded_length(
                    &::fungi_transport::tlv::TypedSlice { ty: $ty, value: &self.$field },
                ))+
            }
        }

        /// The fields as a TLV stream, in increasing order of type.
        impl ::fungi_transport::tlv::EncodableValue for $name {
            async fn async_write_value(
                &self,
                out: &mut impl ::fungi_transport::tlv::AsyncWriteAll,
            ) -> ::std::io::Result<()> {
                $(
                    ::fungi_transport::tlv::KnownSizeTlv::async_encode(
                        &::fungi_transport::tlv::TypedSlice { ty: $ty, value: &self.$field },
                        &mut *out,
                    )
                    .await?;
                )+

                ::core::result::Result::Ok(())
            }
        }

        impl ::fungi_transport::tlv::Tlv for $name {
            fn value_type(&self) -> u64 {
                Self::TLV_TYPE
            }
        }
    };
}

pub(crate) use tlv_struct;

/// Returns whether `types` is strictly increasing. A `const fn`, so
/// [`tlv_struct!`] can assert it at compile time.
pub(crate) const fn increasing(types: &[u64]) -> bool {
    let mut i = 1;

    while i < types.len() {
        if types[i] <= types[i - 1] {
            return false;
        }

        i += 1;
    }

    true
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use fungi_transport::tlv::{Error::Truncated, KnownSizeTlv, TypedSlice};

    use super::increasing;
    use crate::{
        Amount, DecodableValue, Error, UniqueId, fields,
        testing::{encode, hex, value_bytes},
    };

    /// The types of the test messages, an enum as the messages' own.
    #[repr(u64)]
    enum TestType {
        Pair = 6,
    }

    tlv_struct! {
        /// A message with two fields.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        TestType::Pair => struct Pair {
            /// The ID.
            0 => id: UniqueId,
            /// The amount.
            2 => amount: Amount,
        }
    }

    fn pair() -> Pair {
        Pair::new(UniqueId::from([7; 16]), Amount::from_sat(1).unwrap())
    }

    fn decode(bytes: &[u8]) -> Result<Pair, Error> {
        Pair::decode(TypedSlice {
            ty: Pair::TLV_TYPE,
            value: bytes,
        })
    }

    #[test]
    fn sets_the_message_type() {
        assert_eq!(Pair::TLV_TYPE, 6);
    }

    #[test]
    fn encodes_the_fields_in_order_of_type() {
        assert_eq!(
            value_bytes(&pair()),
            hex("00 10 07070707070707070707070707070707 02 08 0000000000000001")
        );
    }

    #[test]
    fn encodes_the_message_as_a_record_of_its_type() {
        let mut bytes = Vec::new();
        pair().encode(&mut bytes).unwrap();

        assert_eq!(
            bytes,
            hex("06 1c 00 10 07070707070707070707070707070707 02 08 0000000000000001")
        );
    }

    #[test]
    fn decodes_what_it_encodes() {
        let pair = pair();

        assert_eq!(decode(&value_bytes(&pair)), Ok(pair));
        assert_eq!(pair.id(), UniqueId::from([7; 16]));
        assert_eq!(pair.amount(), Amount::from_sat(1).unwrap());
    }

    #[test]
    fn refuses_a_missing_field() {
        assert_eq!(
            decode(&encode([(0, &[7; 16][..])])),
            Err(Error::Missing { ty: 2 })
        );
    }

    #[test]
    fn refuses_a_truncated_field() {
        assert_eq!(
            decode(&hex("00 10")),
            Err(fields::Error::Tlv(Truncated).into())
        );
    }

    #[test]
    fn refuses_a_trailing_even_field() {
        let mut bytes = value_bytes(&pair());
        bytes.extend(encode([(4, &b"unknown"[..])]));

        assert_eq!(
            decode(&bytes),
            Err(fields::Error::UnexpectedType { ty: 4 }.into())
        );
    }

    #[test]
    fn checks_increasing_types() {
        assert!(increasing(&[]));
        assert!(increasing(&[5]));
        assert!(increasing(&[0, 1, 4]));
        assert!(!increasing(&[0, 0]));
        assert!(!increasing(&[2, 1]));
    }
}
