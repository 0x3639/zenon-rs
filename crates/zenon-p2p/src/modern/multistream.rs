//! Multistream-select 1.0 protocol negotiation (`/multistream/1.0.0`, `na` fallback).
//!
//! Wire format per message: `<uvarint(len(msg) + 1)><msg>\n` (unsigned LEB128 varint length
//! prefix including trailing `0x0a` newline).

#![forbid(unsafe_code)]

use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Multistream-select 1.0 header protocol ID.
pub const MULTISTREAM_PROTOCOL_ID: &str = "/multistream/1.0.0";

/// Rejection token returned when a proposed protocol is unsupported.
pub const NA_TOKEN: &str = "na";

/// Protocol listing query token.
pub const LS_TOKEN: &str = "ls";

/// Hard ceiling on a single multistream-select message (bytes, including newline).
const MAX_MS_MSG_LEN: usize = 1024;

/// Maximum number of protocol proposals accepted before closing a misbehaving peer.
const MAX_PROPOSALS: usize = 32;

/// Error returned during multistream-select 1.0 negotiation.
#[derive(Debug)]
pub enum MultistreamError {
    Io(io::Error),
    InvalidHeader(String),
    MessageTooLong(usize),
    InvalidVarint,
    MissingNewline,
    InvalidUtf8,
    ProtocolNotSupported,
    TooManyProposals,
}

impl std::fmt::Display for MultistreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "multistream io error: {e}"),
            Self::InvalidHeader(got) => {
                write!(
                    f,
                    "multistream invalid header: expected {MULTISTREAM_PROTOCOL_ID}, got {got:?}"
                )
            }
            Self::MessageTooLong(n) => write!(f, "multistream message too long: {n} bytes"),
            Self::InvalidVarint => f.write_str("multistream invalid varint length"),
            Self::MissingNewline => f.write_str("multistream message missing trailing newline"),
            Self::InvalidUtf8 => f.write_str("multistream message invalid UTF-8"),
            Self::ProtocolNotSupported => f.write_str("multistream no common protocol supported"),
            Self::TooManyProposals => {
                f.write_str("multistream exceeded maximum protocol proposals")
            }
        }
    }
}

impl std::error::Error for MultistreamError {}

impl From<io::Error> for MultistreamError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Encodes an unsigned LEB128 varint into `out`.
pub(crate) fn encode_uvarint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Reads an unsigned LEB128 varint (up to `max_value`) from an async reader.
pub(crate) async fn read_uvarint<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_value: u64,
) -> Result<u64, MultistreamError> {
    let mut val = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte).await?;
        let b = byte[0];
        if shift == 63 && b > 1 {
            return Err(MultistreamError::InvalidVarint);
        }
        val |= u64::from(b & 0x7f) << shift;
        if val > max_value {
            return Err(MultistreamError::MessageTooLong(val as usize));
        }
        if b & 0x80 == 0 {
            return Ok(val);
        }
        shift += 7;
    }
    Err(MultistreamError::InvalidVarint)
}

/// Writes a single multistream-select length-prefixed newline-terminated message.
async fn write_ms_msg<W: AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &str,
) -> Result<(), MultistreamError> {
    let total_len = msg.len() + 1;
    let mut buf = Vec::with_capacity(10 + total_len);
    encode_uvarint(total_len as u64, &mut buf);
    buf.extend_from_slice(msg.as_bytes());
    buf.push(b'\n');
    writer.write_all(&buf).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads a single multistream-select message and strips the mandatory trailing `'\n'`.
async fn read_ms_msg<R: AsyncRead + Unpin>(reader: &mut R) -> Result<String, MultistreamError> {
    let len = read_uvarint(reader, MAX_MS_MSG_LEN as u64).await? as usize;
    if len == 0 {
        return Err(MultistreamError::MissingNewline);
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    if buf[len - 1] != b'\n' {
        return Err(MultistreamError::MissingNewline);
    }
    buf.pop();
    String::from_utf8(buf).map_err(|_| MultistreamError::InvalidUtf8)
}

/// Writes a multistream-select `ls` response listing all `supported` protocols.
async fn write_ls_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    supported: &[&str],
) -> Result<(), MultistreamError> {
    let mut inner = Vec::new();
    encode_uvarint(supported.len() as u64, &mut inner);
    for proto in supported {
        let line_len = proto.len() + 1;
        encode_uvarint(line_len as u64, &mut inner);
        inner.extend_from_slice(proto.as_bytes());
        inner.push(b'\n');
    }
    inner.push(b'\n');
    let mut framed = Vec::with_capacity(10 + inner.len());
    encode_uvarint(inner.len() as u64, &mut framed);
    framed.extend_from_slice(&inner);
    writer.write_all(&framed).await?;
    writer.flush().await?;
    Ok(())
}

/// Dialer-side multistream-select 1.0 negotiation selecting the first mutually supported protocol.
pub async fn dialer_select<S, P>(io: &mut S, candidates: &[P]) -> Result<String, MultistreamError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    P: AsRef<str>,
{
    if candidates.is_empty() {
        return Err(MultistreamError::ProtocolNotSupported);
    }
    // Send multistream header + first candidate (or sequential per v1.0).
    write_ms_msg(io, MULTISTREAM_PROTOCOL_ID).await?;
    let hdr = read_ms_msg(io).await?;
    if hdr != MULTISTREAM_PROTOCOL_ID {
        return Err(MultistreamError::InvalidHeader(hdr));
    }

    for candidate in candidates {
        let proto = candidate.as_ref();
        write_ms_msg(io, proto).await?;
        let reply = read_ms_msg(io).await?;
        if reply == proto {
            return Ok(reply);
        }
        if reply == NA_TOKEN {
            continue;
        }
        return Err(MultistreamError::InvalidHeader(reply));
    }
    Err(MultistreamError::ProtocolNotSupported)
}

/// Listener-side multistream-select 1.0 negotiation replying `na` until a supported protocol matches.
pub async fn listener_select<S>(io: &mut S, supported: &[&str]) -> Result<String, MultistreamError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    // Send our header proactively (valid under multistream-select 1.0, avoids extra RTT with
    // rust-libp2p's V1Lazy/V1 dialers which pipeline header + proposal).
    write_ms_msg(io, MULTISTREAM_PROTOCOL_ID).await?;
    let hdr = read_ms_msg(io).await?;
    if hdr != MULTISTREAM_PROTOCOL_ID {
        return Err(MultistreamError::InvalidHeader(hdr));
    }

    for _ in 0..MAX_PROPOSALS {
        let proposal = read_ms_msg(io).await?;
        if proposal == LS_TOKEN {
            write_ls_response(io, supported).await?;
            continue;
        }
        if supported.iter().any(|&s| s == proposal) {
            write_ms_msg(io, &proposal).await?;
            return Ok(proposal);
        }
        write_ms_msg(io, NA_TOKEN).await?;
    }
    Err(MultistreamError::TooManyProposals)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn multistream_negotiates_with_na_fallback() {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let listener = tokio::spawn(async move {
            listener_select(&mut b, &["/znn/eth/1", "/ipfs/ping/1.0.0"]).await
        });
        let dialer =
            tokio::spawn(
                async move { dialer_select(&mut a, &["/unsupported/1", "/znn/eth/1"]).await },
            );

        let (l_res, d_res) = tokio::join!(listener, dialer);
        assert_eq!(l_res.unwrap().unwrap(), "/znn/eth/1");
        assert_eq!(d_res.unwrap().unwrap(), "/znn/eth/1");
    }

    #[tokio::test]
    async fn multistream_rejects_when_no_protocol_matches() {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let listener = tokio::spawn(async move { listener_select(&mut b, &["/znn/eth/1"]).await });
        let dialer =
            tokio::spawn(async move { dialer_select(&mut a, &["/other/1", "/other/2"]).await });

        let (l_res, d_res) = tokio::join!(listener, dialer);
        assert!(matches!(
            d_res.unwrap(),
            Err(MultistreamError::ProtocolNotSupported)
        ));
        assert!(l_res.unwrap().is_err());
    }
}
