//! Shared declarative macros and storage/key helpers eliminating CRUD boilerplate across
//! all 13 embedded contract definition modules while preserving 100% key/error/ABI parity.

use zenon_common::db::{Db, DbError};
use zenon_common::errors::deal_with_err;
use zenon_common::math::{WireInt, I512};
use zenon_common::types::{Address, Hash, ZenonTokenStandard, ADDRESS_SIZE};

use crate::abi::{AbiContract, AbiValue};
use crate::constants::VmError;

use super::error::DefinitionError;

/// Concatenates a single-byte prefix with arbitrary byte slices in one allocation.
#[inline]
pub(super) fn key_with_prefix(prefix: u8, parts: &[&[u8]]) -> Vec<u8> {
    let cap = 1 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut out = Vec::with_capacity(cap);
    out.push(prefix);
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

/// Validates single-byte `prefix` and decodes the trailing 20-byte [`Address`].
pub(super) fn unmarshal_prefixed_addr(
    key: &[u8],
    prefix: u8,
    err_msg: &str,
) -> Result<Address, DefinitionError> {
    if key.first() != Some(&prefix) {
        return Err(DefinitionError::InvalidKey(err_msg.to_owned()));
    }
    Ok(Address::from_bytes(&key[1..])?)
}

/// Validates single-byte `prefix` and decodes the trailing 32-byte [`Hash`].
pub(super) fn unmarshal_prefixed_hash(
    key: &[u8],
    prefix: u8,
    err_msg: &str,
) -> Result<Hash, DefinitionError> {
    if key.first() != Some(&prefix) {
        return Err(DefinitionError::InvalidKey(err_msg.to_owned()));
    }
    Ok(Hash::from_bytes(&key[1..])?)
}

/// Validates single-byte `prefix` and decodes the trailing 10-byte [`ZenonTokenStandard`].
pub(super) fn unmarshal_prefixed_zts(
    key: &[u8],
    prefix: u8,
    err_msg: &str,
) -> Result<ZenonTokenStandard, DefinitionError> {
    if key.first() != Some(&prefix) {
        return Err(DefinitionError::InvalidKey(err_msg.to_owned()));
    }
    Ok(ZenonTokenStandard::from_bytes(&key[1..])?)
}

/// Validates `[prefix] || address[20] || hash[32]` and returns `(hash, address)`.
pub(super) fn unmarshal_prefixed_addr_hash(
    key: &[u8],
    prefix: u8,
    err_msg: &str,
) -> Result<(Hash, Address), DefinitionError> {
    if key.len() <= 1 + ADDRESS_SIZE || key[0] != prefix {
        return Err(DefinitionError::InvalidKey(err_msg.to_owned()));
    }
    let id = Hash::from_bytes(&key[1 + ADDRESS_SIZE..])?;
    let addr = Address::from_bytes(&key[1..1 + ADDRESS_SIZE])?;
    Ok((id, addr))
}

/// Unpacks an ABI storage variable, mapping empty data to [`VmError::DataNonExistent`].
#[inline]
pub(super) fn decode_var_values(
    abi: &AbiContract,
    var: &str,
    data: &[u8],
) -> Result<std::vec::IntoIter<AbiValue>, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    Ok(abi.unpack_variable(var, data)?.into_iter())
}

/// Encodes `v` matching Go `common.BigIntToBytes` (32-byte left-padded BE, natural length if `>= 2^256`).
#[inline]
pub(super) fn i512_to_wire_bytes(v: I512) -> Vec<u8> {
    WireInt::from_i512(v).to_bytes32_or_full()
}

/// Fallible prefix scan releasing the iterator on both early return and iterator error.
pub(super) fn scan_prefix<F>(db: &dyn Db, prefix: &[u8], mut f: F) -> Result<(), DefinitionError>
where
    F: FnMut(&[u8], &[u8]) -> Result<(), DefinitionError>,
{
    let mut iterator = db.new_iterator(prefix);
    while iterator.next() {
        let key = iterator.key().unwrap_or(&[]);
        let val = iterator.value().unwrap_or(&[]);
        if let Err(e) = f(key, val) {
            iterator.release();
            return Err(e);
        }
    }
    let iter_err = iterator.error().map(|e| e.to_string());
    iterator.release();
    if let Some(msg) = iter_err {
        return Err(DefinitionError::Db(DbError::Other(msg)));
    }
    Ok(())
}

/// Panicking prefix scan matching Go collection readers that call `common.DealWithErr(iterator.Error())`.
pub(super) fn scan_prefix_panic<F>(db: &dyn Db, prefix: &[u8], mut f: F)
where
    F: FnMut(&[u8], &[u8]),
{
    let mut iterator = db.new_iterator(prefix);
    while iterator.next() {
        f(
            iterator.key().unwrap_or(&[]),
            iterator.value().unwrap_or(&[]),
        );
    }
    if let Some(err) = iterator.error() {
        deal_with_err(Err::<(), _>(err));
    }
    iterator.release();
}

/// Collects all entries under `prefix`, propagating `DataNonExistent` and parse errors.
pub(super) fn collect_strict<T, F>(
    db: &dyn Db,
    prefix: &[u8],
    mut parse: F,
) -> Result<Vec<T>, DefinitionError>
where
    F: FnMut(&[u8], &[u8]) -> Result<T, DefinitionError>,
{
    let mut list = Vec::new();
    scan_prefix(db, prefix, |k, v| {
        list.push(parse(k, v)?);
        Ok(())
    })?;
    Ok(list)
}

/// Maps [`VmError::DataNonExistent`] to `Ok(default())`, propagating all other outcomes.
#[inline]
pub(super) fn or_default_if_nonexistent<T>(
    res: Result<T, DefinitionError>,
    default: impl FnOnce() -> T,
) -> Result<T, DefinitionError> {
    match res {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(default()),
        other => other,
    }
}

/// Collects all entries under `prefix`, skipping `DataNonExistent` tombstones/empty values.
pub(super) fn collect_skip_nonexistent<T, F>(
    db: &dyn Db,
    prefix: &[u8],
    mut parse: F,
) -> Result<Vec<T>, DefinitionError>
where
    F: FnMut(&[u8], &[u8]) -> Result<T, DefinitionError>,
{
    let mut list = Vec::new();
    scan_prefix(db, prefix, |k, v| match parse(k, v) {
        Ok(item) => {
            list.push(item);
            Ok(())
        }
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(()),
        Err(e) => Err(e),
    })?;
    Ok(list)
}

/// Iterates all entries under `prefix`, skipping `DataNonExistent` tombstones/empty values.
pub(super) fn iterate_skip_nonexistent<T, P, F>(
    db: &dyn Db,
    prefix: &[u8],
    mut parse: P,
    mut visit: F,
) -> Result<(), DefinitionError>
where
    P: FnMut(&[u8], &[u8]) -> Result<T, DefinitionError>,
    F: FnMut(T) -> Result<(), DefinitionError>,
{
    scan_prefix(db, prefix, |k, v| match parse(k, v) {
        Ok(item) => visit(item),
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(()),
        Err(e) => Err(e),
    })
}

/// Pulls the next decoded ABI field from `it` via [`crate::abi::FromAbiValue`].
macro_rules! abi_next {
    ($it:expr) => {
        $crate::abi::FromAbiValue::from_abi($it.next().expect("ABI tuple arity"))?
    };
}

/// Panicking variant of [`abi_next!`] using `deal_with_err`.
macro_rules! abi_next_panic {
    ($it:expr) => {
        zenon_common::errors::deal_with_err($crate::abi::FromAbiValue::from_abi(
            $it.next().expect("ABI tuple arity"),
        ))
    };
}

/// Packs field expressions into a slice of [`crate::abi::AbiValue`] via [`crate::abi::ToAbiValue`].
macro_rules! abi_vals {
    ($($expr:expr),* $(,)?) => {
        &[$($crate::abi::ToAbiValue::to_abi(&($expr))),*]
    };
}

/// Defines a method-parameter struct with `unpack(&[u8])` and `pack(&self)` backed by `$abi`/`$method`.
macro_rules! abi_params {
    (
        $abi:expr, $method:expr,
        $(#[$meta:meta])*
        pub struct $name:ident {
            $(
                $(#[$fmeta:meta])*
                pub $field:ident : $fty:ty
            ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        pub struct $name {
            $(
                $(#[$fmeta])*
                pub $field: $fty,
            )+
        }

        impl $name {
            pub fn unpack(input: &[u8]) -> Result<Self, $crate::definition::DefinitionError> {
                let mut vals = $abi.unpack_method($method, input)?.into_iter();
                Ok(Self {
                    $( $field: abi_next!(vals), )+
                })
            }

            pub fn pack(&self) -> Result<Vec<u8>, $crate::definition::DefinitionError> {
                Ok($abi.pack_method($method, abi_vals![$(self.$field),+])?)
            }
        }
    };
}

/// Defines a method-parameter struct with `unpack(&[u8])` only (for params without `pack`).
macro_rules! abi_unpack_params {
    (
        $abi:expr, $method:expr,
        $(#[$meta:meta])*
        pub struct $name:ident {
            $(
                $(#[$fmeta:meta])*
                pub $field:ident : $fty:ty
            ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        pub struct $name {
            $(
                $(#[$fmeta])*
                pub $field: $fty,
            )+
        }

        impl $name {
            pub fn unpack(input: &[u8]) -> Result<Self, $crate::definition::DefinitionError> {
                let mut vals = $abi.unpack_method($method, input)?.into_iter();
                Ok(Self {
                    $( $field: abi_next!(vals), )+
                })
            }
        }
    };
}
