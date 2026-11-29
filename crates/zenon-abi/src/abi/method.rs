//! ABI method representation and FIPS-202 SHA3-256 4-byte selector derivation.
//!
//! 1:1 port of Go `vm/abi/method.go`.

use std::fmt;

use zenon_common::types::Hash;

use super::argument::Arguments;

/// One callable function of an embedded contract (`abi.Method`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Method {
    pub name: String,
    id: [u8; 4],
    pub inputs: Arguments,
}

impl Method {
    /// Creates a new `Method` and derives its 4-byte FIPS-202 SHA3-256 selector.
    pub fn new(name: impl Into<String>, inputs: Arguments) -> Self {
        let name = name.into();
        let sig = format_sig(&name, &inputs);
        let digest = Hash::new(sig.as_bytes());
        let mut id = [0u8; 4];
        id.copy_from_slice(&digest.as_bytes()[..4]);
        Self { name, id, inputs }
    }

    /// Returns the canonical signature hashed to derive the 4-byte selector, e.g. `"Fuse(address)"`.
    pub fn sig(&self) -> String {
        format_sig(&self.name, &self.inputs)
    }

    /// Returns the 4-byte FIPS-202 SHA3-256 selector (`types.NewHash(sig.as_bytes())[..4]`).
    #[inline]
    pub const fn id(&self) -> &[u8; 4] {
        &self.id
    }
}

fn format_sig(name: &str, inputs: &Arguments) -> String {
    let types: Vec<&str> = inputs
        .as_slice()
        .iter()
        .map(|arg| arg.ty.string_kind.as_str())
        .collect();
    format!("{}({})", name, types.join(","))
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inputs: Vec<String> = self
            .inputs
            .as_slice()
            .iter()
            .map(|arg| format!("{} {}", arg.ty, arg.name))
            .collect();
        write!(f, "onMessage {}({})", self.name, inputs.join(", "))
    }
}
