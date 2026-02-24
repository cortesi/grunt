//! Guest utilities and macros for Grunt scripts.

pub use grunt_guest_macros::{declare_host_fns, main};
pub use wit_bindgen;

/// Serialization boundary used in scripts.
pub mod codex {
    /// Encoded bytes.
    pub type Bytes = Vec<u8>;
    /// Codec error.
    pub type Error = postcard::Error;

    /// Encode a serializable value.
    pub fn encode<T: serde::Serialize>(value: &T) -> Result<Bytes, Error> {
        postcard::to_allocvec(value)
    }

    /// Decode a value from bytes.
    pub fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
        postcard::from_bytes(bytes)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {}
}
