//! Guest utilities and macros for Grunt scripts.

pub use grunt_guest_macros::{declare_host_fns, main};
#[doc(hidden)]
pub use serde;
#[doc(hidden)]
pub use wit_bindgen;

#[doc(hidden)]
pub mod codex {
    /// Encoded bytes.
    pub type Bytes = Vec<u8>;

    /// Codec error wrapper.
    #[derive(Debug)]
    pub struct DecodeError(String);

    impl std::fmt::Display for DecodeError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "decode error: {}", self.0)
        }
    }

    impl std::error::Error for DecodeError {}

    /// Encode a serializable value.
    pub fn encode<T: serde::Serialize>(value: &T) -> Result<Bytes, DecodeError> {
        postcard::to_allocvec(value).map_err(|e| DecodeError(e.to_string()))
    }

    /// Decode a value from bytes.
    pub fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, DecodeError> {
        postcard::from_bytes(bytes).map_err(|e| DecodeError(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {}
}
