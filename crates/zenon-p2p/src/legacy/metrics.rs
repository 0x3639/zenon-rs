//! Traffic meters and metered async stream wrapper (`p2p/legacy/metrics.go`).

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Lock-free counter tracking connection counts or transferred bytes.
#[derive(Debug, Default)]
pub struct Meter {
    count: AtomicI64,
}

impl Meter {
    pub const fn new() -> Self {
        Self {
            count: AtomicI64::new(0),
        }
    }

    pub fn mark(&self, n: i64) {
        self.count.fetch_add(n, Ordering::Relaxed);
    }

    pub fn count(&self) -> i64 {
        self.count.load(Ordering::Relaxed)
    }
}

/// Set of ingress/egress connection and traffic meters.
#[derive(Debug, Default)]
pub struct TrafficMeters {
    pub ingress_connects: Meter,
    pub ingress_traffic: Meter,
    pub egress_connects: Meter,
    pub egress_traffic: Meter,
}

impl TrafficMeters {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

/// Wrapper around an async transport stream that records ingress and egress byte counts.
pub struct MeteredStream<S> {
    inner: S,
    meters: Arc<TrafficMeters>,
}

impl<S> MeteredStream<S> {
    pub fn new(inner: S, meters: Arc<TrafficMeters>, ingress: bool) -> Self {
        if ingress {
            meters.ingress_connects.mark(1);
        } else {
            meters.egress_connects.mark(1);
        }
        Self { inner, meters }
    }

    pub fn into_inner(self) -> S {
        self.inner
    }

    pub fn inner(&self) -> &S {
        &self.inner
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for MeteredStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let res = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &res {
            let n = buf.filled().len().saturating_sub(before);
            if n > 0 {
                self.meters.ingress_traffic.mark(n as i64);
            }
        }
        res
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for MeteredStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let res = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = &res {
            if *n > 0 {
                self.meters.egress_traffic.mark(*n as i64);
            }
        }
        res
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
