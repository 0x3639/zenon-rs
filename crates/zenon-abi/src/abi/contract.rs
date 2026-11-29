//! Parsed embedded-contract ABI (`AbiContract`) with pack/unpack and PL-8 canonical helpers.
//!
//! 1:1 port of Go `vm/abi/abi.go` plus `CheckNoTrailingBytes` (PR #339 / PL-8).

use std::collections::BTreeMap;

use serde::Deserialize;
use zenon_common::errors::deal_with_err;

use crate::constants::VmError;

use super::argument::{Argument, Arguments};
use super::error::AbiError;
use super::method::Method;
use super::value::AbiValue;
use super::variable::Variable;

/// Parsed ABI of one embedded contract: callable methods and storage variable layouts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AbiContract {
    pub methods: BTreeMap<String, Method>,
    pub variables: BTreeMap<String, Variable>,
}

#[derive(Default, Deserialize)]
struct RawField {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    inputs: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    outputs: Option<Vec<serde_json::Value>>,
}

impl AbiContract {
    /// Parses a JSON ABI definition array into an [`AbiContract`].
    pub fn from_json(json_str: &str) -> Result<Self, AbiError> {
        let fields = serde_json::from_str::<Option<Vec<Option<RawField>>>>(json_str)
            .map_err(|e| AbiError::Json(e.to_string()))?
            .unwrap_or_default();

        // First pass mirrors Go's `json.Unmarshal` into `[]struct { Type, Name, Inputs, Outputs }`,
        // validating all `inputs` and `outputs` arguments before dispatching on `type`.
        let mut parsed_fields = Vec::with_capacity(fields.len());
        for field in fields.into_iter().flatten() {
            let raw_inputs = field.inputs.unwrap_or_default();
            let mut parsed_inputs = Vec::with_capacity(raw_inputs.len());
            for raw_arg in raw_inputs {
                parsed_inputs.push(Argument::from_raw(raw_arg)?);
            }
            for raw_arg in field.outputs.unwrap_or_default() {
                let _ = Argument::from_raw(raw_arg)?;
            }
            parsed_fields.push((
                field.kind.unwrap_or_default(),
                field.name.unwrap_or_default(),
                parsed_inputs,
            ));
        }

        let mut methods = BTreeMap::new();
        let mut variables = BTreeMap::new();

        for (kind, name, parsed_inputs) in parsed_fields {
            match kind.as_str() {
                "function" => {
                    let method = Method::new(name.clone(), Arguments::new(parsed_inputs));
                    methods.insert(name, method);
                }
                "variable" => {
                    if parsed_inputs.is_empty() {
                        return Err(AbiError::InvalidEmptyVariableInput);
                    }
                    let var = Variable::new(name.clone(), Arguments::new(parsed_inputs));
                    variables.insert(name, var);
                }
                _ => {}
            }
        }

        Ok(Self { methods, variables })
    }

    /// Parses a compiled-in JSON ABI definition, panicking via [`deal_with_err`] on failure
    /// (`abi.JSONToABIContract`).
    pub fn from_json_panic(json_str: &str) -> Self {
        deal_with_err(Self::from_json(json_str))
    }

    /// Looks up a method by name.
    pub fn method(&self, name: &str) -> Option<&Method> {
        self.methods.get(name)
    }

    /// Looks up a storage variable by name.
    pub fn variable(&self, name: &str) -> Option<&Variable> {
        self.variables.get(name)
    }

    /// Looks up a method by its 4-byte FIPS-202 SHA3-256 selector (`ABIContract.MethodById`).
    pub fn method_by_id(&self, sigdata: &[u8]) -> Result<&Method, AbiError> {
        if sigdata.len() < 4 {
            return Err(AbiError::MethodIdNotSpecified);
        }
        let mut sel = [0u8; 4];
        sel.copy_from_slice(&sigdata[..4]);
        for method in self.methods.values() {
            if *method.id() == sel {
                return Ok(method);
            }
        }
        Err(AbiError::NoMethodId(sel))
    }

    /// Encodes a call to `name`: 4-byte selector followed by ABI-packed `args`
    /// (`ABIContract.PackMethod`).
    pub fn pack_method(&self, name: &str, args: &[AbiValue]) -> Result<Vec<u8>, AbiError> {
        let Some(method) = self.methods.get(name) else {
            return Err(AbiError::MethodNotFound(name.to_owned()));
        };
        let encoded_args = method.inputs.pack(args)?;
        let mut out = Vec::with_capacity(4 + encoded_args.len());
        out.extend_from_slice(method.id());
        out.extend_from_slice(&encoded_args);
        Ok(out)
    }

    /// Panicking variant of [`Self::pack_method`] (`ABIContract.PackMethodPanic`).
    pub fn pack_method_panic(&self, name: &str, args: &[AbiValue]) -> Vec<u8> {
        self.pack_method(name, args)
            .unwrap_or_else(|e| panic!("PackMethod({name}) failed: {e}"))
    }

    /// Encodes `args` according to variable `name` with no selector prefix
    /// (`ABIContract.PackVariable`).
    pub fn pack_variable(&self, name: &str, args: &[AbiValue]) -> Result<Vec<u8>, AbiError> {
        let Some(variable) = self.variables.get(name) else {
            return Err(AbiError::VariableNotFound(name.to_owned()));
        };
        variable.inputs.pack(args)
    }

    /// Panicking variant of [`Self::pack_variable`] (`ABIContract.PackVariablePanic`).
    pub fn pack_variable_panic(&self, name: &str, args: &[AbiValue]) -> Vec<u8> {
        self.pack_variable(name, args)
            .unwrap_or_else(|e| panic!("PackVariable({name}) failed: {e}"))
    }

    /// Decodes call data of the named non-empty method (`ABIContract.UnpackMethod`).
    ///
    /// Rejects `input.len() <= 4` with [`AbiError::EmptyInput`], and rejects 0-argument methods
    /// with [`AbiError::WrongPackedLength(0)`], matching Go's `Unpack` -> `unpackAtomic` path.
    pub fn unpack_method(&self, name: &str, input: &[u8]) -> Result<Vec<AbiValue>, AbiError> {
        if input.len() <= 4 {
            return Err(AbiError::EmptyInput);
        }
        if let Ok(method) = self.method_by_id(&input[..4]) {
            if method.name == name {
                if method.inputs.is_empty() {
                    return Err(AbiError::WrongPackedLength(0));
                }
                return method.inputs.unpack_values(&input[4..]);
            }
        }
        Err(AbiError::CouldNotLocateNamedMethod)
    }

    /// Checks call data of a zero-argument method: `input` must be exactly the 4-byte selector
    /// of `name` (`ABIContract.UnpackEmptyMethod`).
    pub fn unpack_empty_method(&self, name: &str, input: &[u8]) -> Result<(), AbiError> {
        if input.len() < 4 {
            return Err(AbiError::EmptyInput);
        }
        if input.len() > 4 {
            return Err(AbiError::InputTooLong);
        }
        if let Ok(method) = self.method_by_id(&input[..4]) {
            if method.name == name {
                return Ok(());
            }
        }
        Err(AbiError::CouldNotLocateNamedMethod)
    }

    /// Decodes a stored contract variable without selector prefix (`ABIContract.UnpackVariable`).
    pub fn unpack_variable(&self, name: &str, input: &[u8]) -> Result<Vec<AbiValue>, AbiError> {
        if input.is_empty() {
            return Err(AbiError::EmptyInput);
        }
        let Some(variable) = self.variables.get(name) else {
            return Err(AbiError::CouldNotLocateNamedVariable);
        };
        if variable.inputs.is_empty() {
            return Err(AbiError::WrongPackedLength(0));
        }
        variable.inputs.unpack_values(input)
    }

    /// Panicking variant of [`Self::unpack_variable`] (`ABIContract.UnpackVariablePanic`).
    pub fn unpack_variable_panic(&self, name: &str, input: &[u8]) -> Vec<AbiValue> {
        deal_with_err(self.unpack_variable(name, input))
    }

    /// Verifies that `data` has no trailing bytes past the canonical ABI encoding of the selected
    /// method (PR #339 / PL-8, matching `vm/embedded/embedded.go:CheckNoTrailingBytes`).
    ///
    /// Returns `Ok(())` when `data.len() <= 4`, when the selector is unknown, or when unpacking
    /// fails — deferring those errors to `ValidateSendBlock`.
    pub fn check_no_trailing_bytes(&self, data: &[u8]) -> Result<(), VmError> {
        if data.len() <= 4 {
            return Ok(());
        }
        let Ok(method) = self.method_by_id(data) else {
            return Ok(());
        };
        let Ok(values) = method.inputs.unpack_values(&data[4..]) else {
            return Ok(());
        };
        let Ok(packed) = method.inputs.pack(&values) else {
            return Ok(());
        };
        if packed.len() + 4 != data.len() {
            return Err(VmError::AbDataTrailingBytes);
        }
        Ok(())
    }

    /// Unpacks `input` for `name` (using `unpack_empty_method` when `name` takes 0 arguments, or
    /// `unpack_method` otherwise) and canonically re-packs it.
    pub fn repack_method(&self, name: &str, input: &[u8]) -> Result<Vec<u8>, AbiError> {
        let Some(method) = self.methods.get(name) else {
            return Err(AbiError::MethodNotFound(name.to_owned()));
        };
        if method.inputs.is_empty() {
            self.unpack_empty_method(name, input)?;
            Ok(method.id().to_vec())
        } else {
            let values = self.unpack_method(name, input)?;
            self.pack_method(name, &values)
        }
    }

    /// Reports whether `input` is already byte-for-byte identical to its canonical re-packing
    /// (zeroed padding, canonical dynamic tail order, no trailing bytes).
    pub fn is_canonical_method_call(&self, name: &str, input: &[u8]) -> Result<bool, AbiError> {
        Ok(self.repack_method(name, input)? == input)
    }
}
