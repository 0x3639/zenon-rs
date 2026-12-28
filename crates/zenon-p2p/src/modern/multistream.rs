//! Multistream-select 1.0 protocol negotiation (`/multistream/1.0.0`, `na` fallback).
//!
//! Wire format per message: `<uvarint(len(msg) + 1)><msg>\n` (unsigned LEB128 varint length
//! prefix including trailing `0x0a` newline).

#![forbid(unsafe_code)]

use std::io;
use std::pin::Pin;
use std::task::{ready, Context, Poll};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

use super::recovered;

/// Multistream-select 1.0 header protocol ID.
pub const MULTISTREAM_PROTOCOL_ID: &str = "/multistream/1.0.0";

/// Rejection token returned when a proposed protocol is unsupported.
pub const NA_TOKEN: &str = "na";

/// Hard ceiling on a single multistream-select message (bytes, including newline).
const MAX_MS_MSG_LEN: usize = 1024;

/// Error returned during multistream-select 1.0 negotiation.
#[derive(Debug)]
pub enum MultistreamError {
    Io(io::Error),
    InvalidHeader(String),
    MessageTooLong(usize),
    InvalidVarint,
    MissingNewline,
    ProtocolNotSupported,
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
            Self::ProtocolNotSupported => f.write_str("multistream no common protocol supported"),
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

/// Reads an unsigned LEB128 varint (up to `max_value`) from an async reader. As in go-varint, it has
/// at most nine bytes and only the shortest form counts.
pub(crate) async fn read_uvarint<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_value: u64,
) -> Result<u64, MultistreamError> {
    let mut val = 0u64;
    for i in 0..9 {
        let b = reader.read_u8().await?;
        val |= u64::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return match val {
                _ if b == 0 && i > 0 => Err(MultistreamError::InvalidVarint),
                _ if val > max_value => Err(MultistreamError::MessageTooLong(val as usize)),
                _ => Ok(val),
            };
        }
    }
    Err(MultistreamError::InvalidVarint)
}

/// Appends one multistream-select length-prefixed newline-terminated message to `out`.
fn encode_ms_msg(msg: &str, out: &mut Vec<u8>) {
    encode_uvarint(msg.len() as u64 + 1, out);
    out.extend_from_slice(msg.as_bytes());
    out.push(b'\n');
}

/// Writes a single multistream-select length-prefixed newline-terminated message.
async fn write_ms_msg<W: AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &str,
) -> Result<(), MultistreamError> {
    let mut buf = Vec::with_capacity(11 + msg.len());
    encode_ms_msg(msg, &mut buf);
    writer.write_all(&buf).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads a single multistream-select message and strips the mandatory trailing `'\n'`. What is not
/// UTF-8 comes back as a name nobody has.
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
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Our header and the first protocol we propose.
fn encode_opening(protocol: &str) -> Vec<u8> {
    let mut opening = Vec::new();
    encode_ms_msg(MULTISTREAM_PROTOCOL_ID, &mut opening);
    encode_ms_msg(protocol, &mut opening);
    opening
}

/// Dialer-side multistream-select 1.0 negotiation selecting the first mutually supported protocol.
pub async fn dialer_select<S, P>(io: &mut S, candidates: &[P]) -> Result<String, MultistreamError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    P: AsRef<str>,
{
    recovered(select_one_of(io, candidates)).await
}

async fn select_one_of<S, P>(io: &mut S, candidates: &[P]) -> Result<String, MultistreamError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    P: AsRef<str>,
{
    let Some((first, rest)) = candidates.split_first() else {
        return Err(MultistreamError::ProtocolNotSupported);
    };
    // Header and first proposal in one write (go-multistream `SelectOneOf` / `NewMSSelect`): one
    // round trip instead of two.
    io.write_all(&encode_opening(first.as_ref())).await?;
    io.flush().await?;
    let hdr = read_ms_msg(io).await?;
    let mut reply = read_ms_msg(io).await?;
    if hdr != MULTISTREAM_PROTOCOL_ID {
        return Err(MultistreamError::InvalidHeader(hdr));
    }

    let mut proto = first.as_ref();
    let mut rest = rest.iter();
    loop {
        if reply == proto {
            return Ok(reply);
        }
        if reply != NA_TOKEN {
            return Err(MultistreamError::InvalidHeader(reply));
        }
        proto = rest
            .next()
            .ok_or(MultistreamError::ProtocolNotSupported)?
            .as_ref();
        write_ms_msg(io, proto).await?;
        reply = read_ms_msg(io).await?;
    }
}

/// Listener-side multistream-select 1.0 negotiation replying `na` until a supported protocol
/// matches (go-multistream `MultistreamMuxer.Negotiate`). The caller bounds how long that may take.
pub async fn listener_select<'a, S>(
    io: &mut S,
    supported: &[&'a str],
) -> Result<&'a str, MultistreamError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    recovered(negotiate(io, supported)).await
}

async fn negotiate<'a, S>(io: &mut S, supported: &[&'a str]) -> Result<&'a str, MultistreamError>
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

    loop {
        let proposal = read_ms_msg(io).await?;
        if let Some(protocol) = supported.iter().find(|&&s| s == proposal) {
            write_ms_msg(io, protocol).await?;
            return Ok(protocol);
        }
        write_ms_msg(io, NA_TOKEN).await?;
    }
}

/// How much of the first write goes out together with the proposal. A handshake fits.
const FIRST_WRITE: usize = 4096;

/// A stream on which a protocol is proposed without waiting for the answer (go-multistream
/// `NewMSSelect`), for a remote that is known to speak it. The proposal goes out with the first
/// write, or before the first read, and the answer has to arrive before anything can be read.
#[derive(Debug)]
pub struct LazyStream<S> {
    io: S,
    /// The rest of the proposal.
    unsent: Vec<u8>,
    /// The rest of the answer. If the remote agrees, it is what we have sent.
    awaited: Vec<u8>,
    refused: bool,
}

impl<S> LazyStream<S> {
    /// Proposes `protocol` on `io`.
    pub fn proposing(io: S, protocol: &str) -> Self {
        let unsent = encode_opening(protocol);
        Self {
            io,
            awaited: unsent.clone(),
            unsent,
            refused: false,
        }
    }

    /// `io` with its protocol agreed on.
    pub fn agreed(io: S) -> Self {
        Self {
            io,
            unsent: Vec::new(),
            awaited: Vec::new(),
            refused: false,
        }
    }

    pub fn get_ref(&self) -> &S {
        &self.io
    }
}

impl<S: AsyncWrite + Unpin> LazyStream<S> {
    /// Sends the proposal and as much of `data` as fits along. `Ready(Ok(0))` means that the
    /// proposal is out, but no data.
    fn poll_propose(&mut self, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        while !self.unsent.is_empty() {
            let data = &data[..data.len().min(FIRST_WRITE)];
            let out = [&self.unsent[..], data].concat();
            let n = ready!(Pin::new(&mut self.io).poll_write(cx, &out))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            let proposed = n.min(self.unsent.len());
            self.unsent.drain(..proposed);
            if n > proposed {
                return Poll::Ready(Ok(n - proposed));
            }
        }
        Poll::Ready(Ok(0))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for LazyStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        ready!(this.poll_propose(cx, &[]))?;
        while !this.awaited.is_empty() && !this.refused {
            let mut said = [0u8; 64];
            let want = this.awaited.len().min(said.len());
            let mut said = ReadBuf::new(&mut said[..want]);
            ready!(Pin::new(&mut this.io).poll_read(cx, &mut said))?;
            let said = said.filled();
            if said.is_empty() {
                return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
            }
            this.refused = !this.awaited.starts_with(said);
            this.awaited.drain(..said.len());
        }
        if this.refused {
            let err = "the remote does not agree on the protocol";
            return Poll::Ready(Err(io::Error::new(io::ErrorKind::InvalidData, err)));
        }
        Pin::new(&mut this.io).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for LazyStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match ready!(self.poll_propose(cx, buf))? {
            0 => Pin::new(&mut self.io).poll_write(cx, buf),
            n => Poll::Ready(Ok(n)),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.poll_propose(cx, &[]))?;
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.poll_propose(cx, &[]))?;
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// go-multistream sends its header and first proposal in one write, so opening a stream costs
    /// one round trip: the proposal must not wait for the listener's header.
    #[tokio::test]
    async fn dialer_sends_header_and_first_proposal_without_waiting() {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let dialer = tokio::spawn(async move { dialer_select(&mut a, &["/znn/eth/1"]).await });

        // This side stays silent until the whole opening has arrived.
        let want = b"\x13/multistream/1.0.0\n\x0b/znn/eth/1\n";
        let mut got = vec![0u8; want.len()];
        tokio::time::timeout(std::time::Duration::from_secs(2), b.read_exact(&mut got))
            .await
            .expect("the dialer waited for our header before proposing")
            .unwrap();
        assert_eq!(got, want);

        write_ms_msg(&mut b, MULTISTREAM_PROTOCOL_ID).await.unwrap();
        write_ms_msg(&mut b, "/znn/eth/1").await.unwrap();
        assert_eq!(dialer.await.unwrap().unwrap(), "/znn/eth/1");
    }

    /// Lengths as go-varint's `ReadUvarint` reads them, printed by the real one: nine bytes are the
    /// most, and a number has only its shortest form. go-multistream, Identify and go-msgio, which
    /// Kademlia uses, all read their lengths with it.
    #[tokio::test]
    async fn lengths_are_read_as_go_varint_does() {
        let long = |rest: &[u8]| [&[0xff; 8], rest].concat();
        for (bytes, value) in [
            (vec![0x00], Some(0)),
            (vec![0x7f], Some(127)),
            (vec![0x80, 0x01], Some(128)),
            (vec![0xff, 0x7f], Some(16_383)),
            (long(&[0x7f]), Some(9_223_372_036_854_775_807)),
            (vec![0x80, 0x00], None),
            (vec![0x8b, 0x00], None),
            (vec![0x8b, 0x80, 0x00], None),
            ([&[0x80; 8][..], &[0x00]].concat(), None),
            (long(&[0x80, 0x01]), None),
            (long(&[0xff, 0x01]), None),
        ] {
            let read = read_uvarint(&mut &bytes[..], u64::MAX).await;
            match value {
                Some(value) => assert_eq!(read.unwrap(), value, "{bytes:x?}"),
                None => assert!(
                    matches!(read, Err(MultistreamError::InvalidVarint)),
                    "{bytes:x?}: {read:?}"
                ),
            }
        }
        for cut_off in [&[0x8b][..], &[]] {
            let read = read_uvarint(&mut &cut_off[..], u64::MAX).await;
            assert!(matches!(read, Err(MultistreamError::Io(_))));
        }
        assert_eq!(
            read_uvarint(&mut &[0x80, 0x08][..], 1024).await.unwrap(),
            1024
        );
        let over = read_uvarint(&mut &[0x81, 0x08][..], 1024).await;
        assert!(matches!(over, Err(MultistreamError::MessageTooLong(1025))));
    }

    /// Flushing sends a proposal that nothing was written after (go-multistream
    /// `lazyClientConn.Flush`).
    #[tokio::test]
    async fn a_flush_sends_the_proposal() {
        let (a, mut b) = tokio::io::duplex(4096);
        let mut stream = LazyStream::proposing(a, "/znn/eth/1");
        stream.flush().await.unwrap();
        let mut got = [0; 128];
        let read = tokio::time::timeout(std::time::Duration::from_secs(2), b.read(&mut got));
        let n = read.await.expect("nothing was sent").unwrap();
        assert_eq!(got[..n], encode_opening("/znn/eth/1"));
    }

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

    /// go-multistream answers anything it does not know with `na`, for as long as the caller lets
    /// it: any number of protocols, `ls`, and what is not even text.
    #[tokio::test]
    async fn a_listener_turns_down_whatever_it_does_not_know() {
        let mut asked = Vec::new();
        encode_ms_msg(MULTISTREAM_PROTOCOL_ID, &mut asked);
        for i in 0..1000 {
            encode_ms_msg(&format!("/none/{i}"), &mut asked);
        }
        asked.extend_from_slice(b"\x04\xff\xfe\xfd\n");
        encode_ms_msg("ls", &mut asked);
        encode_ms_msg(&"x".repeat(MAX_MS_MSG_LEN - 1), &mut asked);
        encode_ms_msg("/ipfs/ping/1.0.0", &mut asked);
        let (mut a, mut b) = tokio::io::duplex(1 << 20);
        a.write_all(&asked).await.unwrap();
        let agreed = listener_select(&mut b, &["/znn/eth/1", "/ipfs/ping/1.0.0"]).await;
        assert_eq!(agreed.unwrap(), "/ipfs/ping/1.0.0");
        drop(b);

        let mut said = Vec::new();
        a.read_to_end(&mut said).await.unwrap();
        let turned_down = b"\x03na\n".repeat(1003);
        let want = [
            b"\x13/multistream/1.0.0\n",
            &turned_down[..],
            b"\x11/ipfs/ping/1.0.0\n",
        ];
        assert_eq!(said, want.concat());
    }
}
