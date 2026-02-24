//! Serialization codec boundary.

/// Encoded byte payload.
pub type Bytes = Vec<u8>;
/// Codec error type.
pub type Error = postcard::Error;

/// Encode a value into bytes.
pub fn encode<T: serde::Serialize>(value: &T) -> Result<Bytes, Error> {
    postcard::to_allocvec(value)
}

/// Decode a value from bytes.
pub fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    postcard::from_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::{decode, encode};

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct Multi {
        a: u64,
        b: String,
        c: bool,
    }

    #[test]
    fn roundtrip() {
        let input = Multi {
            a: 7,
            b: "abc".to_owned(),
            c: true,
        };
        let bytes = encode(&input).expect("encode");
        let output: Multi = decode(&bytes).expect("decode");
        assert_eq!(input, output);
    }
}
