//! Onion service addresses and keys.

use std::fmt;
use std::str::FromStr;

use rand_core::CryptoRng;
use safelog::DisplayRedacted;
use tor_hscrypto::pk::{HsId, HsIdKey, HsIdKeypair, HsIdParseError};
use tor_llcrypto::pk::ed25519;
use zeroize::Zeroizing;

/// A v3 onion service hostname and a virtual port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addr {
    host: String,
    port: u16,
}

/// Why a hostname is not a v3 onion address, or why the text form of an
/// address cannot be parsed.
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum InvalidAddr {
    /// The hostname does not end in `.onion`.
    #[error("not an onion hostname")]
    NotOnion,
    /// The part before `.onion` is not 56 characters long.
    #[error("malformed onion address")]
    Malformed,
    /// The address does not decode to a v3 onion service identity.
    #[error(transparent)]
    Parse(#[from] HsIdParseError),
    /// The port is 0, which no onion service can listen on.
    #[error("onion port 0 is unusable")]
    ZeroPort,
    /// The text form lacks a `:<port>`, or the port does not parse as a
    /// `u16`.
    #[error("expected <host>.onion:<port>")]
    InvalidPort,
}

impl Addr {
    /// Pair a v3 onion hostname with a virtual port. The hostname is kept in
    /// lowercase.
    pub fn new(host: String, port: u16) -> Result<Self, InvalidAddr> {
        let host = host.to_ascii_lowercase();
        let encoded = host.strip_suffix(".onion").ok_or(InvalidAddr::NotOnion)?;
        // `HsId` ignores whatever follows the version byte, so it accepts a
        // longer address.
        if encoded.len() != 56 {
            return Err(InvalidAddr::Malformed);
        }
        host.parse::<HsId>()?;
        if port == 0 {
            return Err(InvalidAddr::ZeroPort);
        }
        Ok(Self { host, port })
    }

    /// The `.onion` hostname.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The virtual port on the onion service.
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl fmt::Display for Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.host, self.port)
    }
}

impl FromStr for Addr {
    type Err = InvalidAddr;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (host, port) = text.rsplit_once(':').ok_or(InvalidAddr::InvalidPort)?;
        let port = port.parse().map_err(|_| InvalidAddr::InvalidPort)?;
        Self::new(host.to_owned(), port)
    }
}

/// The secret key of a v3 onion service. Whoever holds it can publish the
/// service at its address.
///
/// The address follows from the key, so a service published again with the
/// same key, through any daemon, keeps its address.
pub struct ServiceKey(HsIdKeypair);

/// Leaves out the key, which lets its holder publish the service.
impl fmt::Debug for ServiceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ServiceKey(..)")
    }
}

impl ServiceKey {
    /// Returns a fresh key drawn from `rng`, which must be unpredictable to
    /// everyone else.
    pub fn random(rng: &mut impl CryptoRng) -> Self {
        let mut seed = Zeroizing::new([0; 32]);
        rng.fill_bytes(&mut *seed);

        Self::from_seed(&seed)
    }

    /// Expands the ed25519 secret key `seed` (RFC 8032, section 5.1.5).
    fn from_seed(seed: &[u8; 32]) -> Self {
        let keypair = ed25519::Keypair::from_bytes(seed);
        Self(ed25519::ExpandedKeypair::from(&keypair).into())
    }

    /// Restores a key from [`ServiceKey::to_bytes`], or from the key blob of a
    /// Tor `ED25519-V3` service.
    ///
    /// Any 64 bytes currently restore some key. The secret scalar is reduced
    /// modulo the group order, so bytes corrupted in it either restore the
    /// same key, which [`ServiceKey::to_bytes`] then returns in reduced form,
    /// or a different service, which comparing [`ServiceKey::host`] with the
    /// stored address detects. The PRF secret does not affect the address, so
    /// a corrupted PRF secret goes unnoticed and only changes signature nonces.
    pub fn from_bytes(bytes: [u8; 64]) -> Option<Self> {
        ed25519::ExpandedKeypair::from_secret_key_bytes(bytes).map(|key| Self(key.into()))
    }

    /// Returns the expanded secret key: the 32-byte secret scalar,
    /// little-endian, then the 32-byte PRF secret. Tor's `ADD_ONION` takes
    /// the key in this form.
    pub fn to_bytes(&self) -> [u8; 64] {
        let key: &ed25519::ExpandedKeypair = self.0.as_ref();
        key.to_secret_key_bytes()
    }

    /// Returns the `.onion` hostname of the service.
    pub fn host(&self) -> String {
        HsIdKey::from(&self.0).id().display_unredacted().to_string()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use data_encoding::{BASE32_NOPAD, BASE64, HEXLOWER};
    use proptest::prelude::*;

    use super::*;
    use crate::testing::rng;

    /// The hostname of an onion service with any public key.
    fn onion_host() -> impl Strategy<Value = String> {
        any::<[u8; 32]>().prop_map(|key| HsId::from(key).display_unredacted().to_string())
    }

    /// The public key, checksum and version encoded in a hostname.
    fn decode(host: &str) -> [u8; 35] {
        let encoded = host.strip_suffix(".onion").unwrap().to_ascii_uppercase();
        let bytes = BASE32_NOPAD.decode(encoded.as_bytes()).unwrap();
        bytes.try_into().unwrap()
    }

    /// The hostname that encodes a public key, checksum and version.
    fn encode(bytes: [u8; 35]) -> String {
        format!("{}.onion", BASE32_NOPAD.encode(&bytes).to_ascii_lowercase())
    }

    #[test]
    fn refuses_port_zero() {
        let host = "duckduckgogg42xjoc72x3sjasowoarfbgcmvfimaftt6twagswzczad.onion";

        assert!(matches!(
            Addr::new(host.to_owned(), 0),
            Err(InvalidAddr::ZeroPort)
        ));
    }

    #[test]
    fn accepts_a_published_address() {
        let host = "duckduckgogg42xjoc72x3sjasowoarfbgcmvfimaftt6twagswzczad.onion";

        assert!(Addr::new(host.to_owned(), 443).is_ok());
    }

    proptest! {
        #[test]
        fn keeps_any_v3_host_and_port(host in onion_host(), port in 1u16..) {
            let addr = Addr::new(host.clone(), port).unwrap();

            prop_assert_eq!(addr.host(), host);
            prop_assert_eq!(addr.port(), port);
        }

        #[test]
        fn keeps_the_host_in_lowercase(host in onion_host()) {
            let addr = Addr::new(host.to_ascii_uppercase(), 1).unwrap();

            prop_assert_eq!(addr.host(), host);
        }

        #[test]
        fn rejects_a_wrong_checksum(host in onion_host(), checksum: [u8; 2]) {
            let mut bytes = decode(&host);
            prop_assume!(checksum != bytes[32..34]);
            bytes[32..34].copy_from_slice(&checksum);

            let result = Addr::new(encode(bytes), 1);

            prop_assert!(matches!(result, Err(InvalidAddr::Parse(HsIdParseError::WrongChecksum))), "{result:?}");
        }

        #[test]
        fn rejects_any_other_version(host in onion_host(), version: u8) {
            prop_assume!(version != 3);
            let mut bytes = decode(&host);
            bytes[34] = version;

            let result = Addr::new(encode(bytes), 1);

            prop_assert!(
                matches!(result, Err(InvalidAddr::Parse(HsIdParseError::UnsupportedVersion(v))) if v == version),
                "{result:?}"
            );
        }

        #[test]
        fn rejects_any_other_length(encoded in "[a-z2-7]{0,112}") {
            prop_assume!(encoded.len() != 56);

            let result = Addr::new(format!("{encoded}.onion"), 1);

            prop_assert!(matches!(result, Err(InvalidAddr::Malformed)), "{result:?}");
        }

        #[test]
        fn rejects_characters_after_a_valid_address(host in onion_host(), extra in "[a-z2-7]{1,16}") {
            let encoded = host.strip_suffix(".onion").unwrap();

            let result = Addr::new(format!("{encoded}{extra}.onion"), 1);

            prop_assert!(matches!(result, Err(InvalidAddr::Malformed)), "{result:?}");
        }

        #[test]
        fn rejects_a_character_outside_base32_anywhere(
            host in onion_host(),
            at in 0usize..56,
            outside in "[0189_.=-]",
        ) {
            let mut host = host;
            host.replace_range(at..=at, &outside);

            let result = Addr::new(host, 1);

            prop_assert!(
                matches!(
                    result,
                    Err(InvalidAddr::Parse(
                        HsIdParseError::InvalidBase32(_) | HsIdParseError::HsIdContainsSubdomain
                    ))
                ),
                "{result:?}"
            );
        }

        #[test]
        fn rejects_any_other_suffix(host in onion_host(), suffix in "(\\.[a-z]{1,8})?") {
            prop_assume!(suffix != ".onion");
            let encoded = host.strip_suffix(".onion").unwrap();

            let result = Addr::new(format!("{encoded}{suffix}"), 1);

            prop_assert!(matches!(result, Err(InvalidAddr::NotOnion)), "{result:?}");
        }
    }

    fn hex<const N: usize>(text: &str) -> [u8; N] {
        HEXLOWER
            .decode(text.as_bytes())
            .unwrap()
            .try_into()
            .unwrap()
    }

    /// RFC 8032, section 7.1, test 1: the secret key and the public key it
    /// expands to.
    #[test]
    fn a_key_publishes_at_the_address_of_its_public_key() {
        let seed = hex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
        let public = hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");

        let key = ServiceKey::from_seed(&seed);

        assert_eq!(
            key.host(),
            HsId::from(public).display_unredacted().to_string()
        );
    }

    /// A key blob from Tor's own `ADD_ONION` test, and the `ServiceID` Tor
    /// answers for it. Tor's scalar is not reduced, so restoring it changes
    /// the bytes but not the address.
    #[test]
    fn restores_a_key_generated_by_tor() {
        let blob = BASE64
            .decode(b"KLMQ4CLKwlDCHuMPn8j3od33cU5LhnrLNoZh7CWChl3VkYpNAkeP5dGW8xeKR9HxQBWQ/w7Kr12lA/U8Pd/oxw==")
            .unwrap()
            .try_into()
            .unwrap();

        let key = ServiceKey::from_bytes(blob).unwrap();

        assert_eq!(
            key.host(),
            "n35etu3yjxrqjpntmfziom5sjwspoydchmelc4xleoy4jk2u4lziz2yd.onion"
        );
        assert_ne!(key.to_bytes(), blob);
    }

    #[test]
    fn fresh_keys_differ() {
        let mut rng = rng();

        let first = ServiceKey::random(&mut rng);
        let second = ServiceKey::random(&mut rng);

        assert_ne!(first.host(), second.host());
    }

    #[test]
    fn debug_leaves_out_the_key() {
        let key = ServiceKey::random(&mut rng());

        assert_eq!(format!("{key:?}"), "ServiceKey(..)");
    }

    proptest! {
        #[test]
        fn a_key_survives_its_bytes(seed in any::<[u8; 32]>()) {
            let key = ServiceKey::from_seed(&seed);

            let restored = ServiceKey::from_bytes(key.to_bytes()).unwrap();

            prop_assert_eq!(restored.to_bytes(), key.to_bytes());
            prop_assert_eq!(restored.host(), key.host());
        }

        #[test]
        fn any_bytes_keep_their_address(bytes in any::<[u8; 64]>()) {
            let key = ServiceKey::from_bytes(bytes).unwrap();

            let restored = ServiceKey::from_bytes(key.to_bytes()).unwrap();

            prop_assert_eq!(restored.host(), key.host());
            prop_assert_eq!(restored.to_bytes(), key.to_bytes());
        }
    }

    proptest! {
        #[test]
        fn text_form_round_trips(host in onion_host(), port in 1u16..) {
            let addr = Addr::new(host.clone(), port).unwrap();

            prop_assert_eq!(addr.to_string(), format!("{host}:{port}"));
            prop_assert_eq!(addr.to_string().parse::<Addr>().unwrap(), addr);
        }

        #[test]
        fn text_form_needs_a_port(host in onion_host(), port in "|:|:port|:65536") {
            let result = format!("{host}{port}").parse::<Addr>();

            prop_assert!(matches!(result, Err(InvalidAddr::InvalidPort)), "{result:?}");
        }
    }

    #[test]
    fn text_form_needs_a_host() {
        assert!(matches!(
            ":9735".parse::<Addr>(),
            Err(InvalidAddr::NotOnion)
        ));
    }
}
