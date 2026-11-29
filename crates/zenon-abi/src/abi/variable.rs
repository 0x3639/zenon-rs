//! ABI storage variable layout (`Variable`).
//!
//! 1:1 port of Go `vm/abi/variable.go`.

use std::fmt;

use super::argument::Arguments;

/// Named storage layout used by embedded contracts (`abi.Variable`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    pub inputs: Arguments,
}

impl Variable {
    pub fn new(name: impl Into<String>, inputs: Arguments) -> Self {
        Self {
            name: name.into(),
            inputs,
        }
    }
}

impl fmt::Display for Variable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inputs: Vec<String> = self
            .inputs
            .as_slice()
            .iter()
            .map(|arg| format!("{} {}", arg.ty, arg.name))
            .collect();
        write!(f, "struct {} {{ {} }}", self.name, inputs.join(","))
    }
}
