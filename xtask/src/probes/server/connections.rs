//! Which connections of the probe server are open: how the runner knows that everything a client sent before it
//! exited has been read and logged.
//!
//! A client can write a request and exit before the server's thread gets its turn. The request then waits in the
//! accept queue or in the socket, and a slice of the log that is cut at once does not have it. [`Connections::drain`]
//! therefore connects to the server itself: the accept queue is first in, first out, so once that connection was
//! accepted, so were all that came before it. Then it waits until none is open. A client that is gone has closed its
//! connections, and the server closes its side only when it has read what was sent and answered it (or found out
//! that nobody waits for the answer).
//!
//! hyper drops a request whose client has closed its side before the handler first ran: it reads the request, then the
//! end, and the handler never starts. On a busy machine both are there when the server's thread gets its turn, so a
//! [`Connection`] holds the end back until the request is logged ([`Unlogged::logged`]), for up to [`END_WAIT`].

use std::collections::VecDeque;
use std::future::Future as _;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker, ready};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use axum::extract::connect_info::Connected;
use axum::serve::IncomingStream;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};

/// How long the server may take to accept a connection: long, because on a busy machine its thread may be late.
const ACCEPT_WAIT: Duration = Duration::from_secs(30);

/// How long the end of a connection waits for what was read before it to become a request that is logged. Half a
/// request never does.
const END_WAIT: Duration = Duration::from_secs(2);

/// How many accepted connections are remembered.
const REMEMBERED: usize = 1024;

#[derive(Debug, Default)]
struct State {
    /// Connections that the server has not closed.
    open: usize,
    /// Handlers of streams that still run (their client can be gone).
    running: usize,
    /// How many connections were accepted.
    count: u64,
    /// The connections that were accepted last: their number and the port of the client. Ports are used again.
    accepted: VecDeque<(u64, u16)>,
}

/// The connections of one server.
#[derive(Debug, Default)]
pub(crate) struct Connections {
    state: Mutex<State>,
    changed: Condvar,
}

/// A handler that runs; ends when it is dropped.
#[derive(Debug)]
pub(crate) struct Running(Arc<Connections>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.change(|state| state.running -= 1);
    }
}

impl Connections {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.lock());
        self.changed.notify_all();
    }

    /// Notes a connection of a client with `port`.
    fn accepted(&self, port: u16) {
        self.change(|state| {
            state.open += 1;
            state.accepted.push_back((state.count, port));
            state.count += 1;
            if state.accepted.len() > REMEMBERED {
                state.accepted.pop_front();
            }
        });
    }

    /// Notes a handler that runs on its own.
    pub(crate) fn begin(self: &Arc<Self>) -> Running {
        self.change(|state| state.running += 1);
        Running(Arc::clone(self))
    }

    /// Waits until `done`, for up to `wait`. The state, and whether it came to that.
    fn wait(&self, wait: Duration, done: impl Fn(&State) -> bool) -> (MutexGuard<'_, State>, bool) {
        let deadline = Instant::now() + wait;
        let mut state = self.lock();
        while !done(&state) {
            let now = Instant::now();
            if now >= deadline {
                return (state, false);
            }
            state = self
                .changed
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        (state, true)
    }

    /// Waits until everything that the clients sent before this call is read and answered: until a connection
    /// of its own is accepted (for up to [`ACCEPT_WAIT`]), then until none is open and no handler runs (for up to
    /// `wait`). A handler that runs longer is not waited for: its request is logged, and its answer comes when it
    /// comes.
    ///
    /// # Errors
    ///
    /// Fails when the server does not accept a connection, or when one is still open after `wait`.
    pub(crate) fn drain(&self, server: SocketAddr, wait: Duration) -> anyhow::Result<()> {
        self.drain_for(server, ACCEPT_WAIT, wait)
    }

    /// [`Connections::drain`], waiting up to `accept_wait` for the marker.
    fn drain_for(
        &self,
        server: SocketAddr,
        accept_wait: Duration,
        wait: Duration,
    ) -> anyhow::Result<()> {
        let before = self.lock().count;
        let marker = std::net::TcpStream::connect_timeout(&server, accept_wait)
            .context("the probe server does not accept connections")?;
        let port = marker
            .local_addr()
            .context("reading the address of a connection")?
            .port();
        self.wait_for_marker(before, port, accept_wait)?;
        drop(marker);
        let (state, closed) = self.wait(wait, |state| state.open == 0 && state.running == 0);
        if !closed && state.open > 0 {
            anyhow::bail!(
                "{} connection(s) of the probe server are still open {} s after the client's end",
                state.open,
                wait.as_secs()
            );
        }
        Ok(())
    }

    /// Waits until a connection from `port` is accepted that is not one of the first `before`.
    fn wait_for_marker(&self, before: u64, port: u16, accept_wait: Duration) -> anyhow::Result<()> {
        let (state, accepted) = self.wait(accept_wait, |state| {
            let new = |&(number, p): &(u64, u16)| number >= before && p == port;
            state.accepted.iter().any(new)
        });
        drop(state);
        if !accepted {
            anyhow::bail!(
                "the probe server accepted no connection for {} s",
                accept_wait.as_secs()
            );
        }
        Ok(())
    }
}

/// The server's listener, counting.
#[derive(Debug)]
pub(crate) struct Listener {
    pub(crate) inner: TcpListener,
    pub(crate) connections: Arc<Connections>,
}

impl axum::serve::Listener for Listener {
    type Io = Connection;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (stream, addr) = axum::serve::Listener::accept(&mut self.inner).await;
        self.connections.accepted(addr.port());
        let connections = Arc::clone(&self.connections);
        let connection = Connection {
            stream,
            connections,
            unlogged: Arc::default(),
            end_wait: None,
        };
        (connection, addr)
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// What was read from a connection and is not a logged request yet.
#[derive(Debug, Default)]
struct UnloggedState {
    bytes: bool,
    waker: Option<Waker>,
    /// The server hung up ([`Unlogged::close`]): nothing more is read from the connection or written to it.
    closed: bool,
    /// The task that waits for something to read.
    reading: Option<Waker>,
}

/// The handle with which the pipeline says that a connection's request is logged.
#[derive(Debug, Clone, Default)]
pub(crate) struct Unlogged(Arc<Mutex<UnloggedState>>);

impl Unlogged {
    fn lock(&self) -> MutexGuard<'_, UnloggedState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Closes the connection without an answer: every read and write of it fails from now on.
    pub(crate) fn close(&self) {
        let wakers = {
            let mut state = self.lock();
            state.closed = true;
            [state.reading.take(), state.waker.take()]
        };
        wakers.into_iter().flatten().for_each(Waker::wake);
    }

    /// Whether [`Unlogged::close`] was called; if not, `cx` is woken when it is.
    fn closed_or_wake(&self, cx: &Context<'_>) -> bool {
        let mut state = self.lock();
        if !state.closed {
            state.reading = Some(cx.waker().clone());
        }
        state.closed
    }

    /// The request that was read is in the log: the end of the connection may be seen.
    pub(crate) fn logged(&self) {
        let waker = {
            let mut state = self.lock();
            state.bytes = false;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl Connected<IncomingStream<'_, Listener>> for Unlogged {
    fn connect_info(stream: IncomingStream<'_, Listener>) -> Self {
        Self(Arc::clone(&stream.io().unlogged))
    }
}

/// One connection of the server; closed when it is dropped.
#[derive(Debug)]
pub(crate) struct Connection {
    stream: TcpStream,
    connections: Arc<Connections>,
    unlogged: Arc<Mutex<UnloggedState>>,
    /// Runs while the end is held back.
    end_wait: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl Connection {
    fn is_closed(&self) -> bool {
        Unlogged(Arc::clone(&self.unlogged)).lock().closed
    }
}

/// What hyper is told about a connection that the server hung up.
fn hung_up() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::ConnectionAborted,
        "the probe server hung up",
    )
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.connections.change(|state| state.open -= 1);
    }
}

impl AsyncRead for Connection {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if Unlogged(Arc::clone(&self.unlogged)).closed_or_wake(cx) {
            return Poll::Ready(Err(hung_up()));
        }
        let before = buf.filled().len();
        let room = buf.remaining() > 0;
        let read = ready!(Pin::new(&mut self.stream).poll_read(cx, buf));
        let unlogged = Unlogged(Arc::clone(&self.unlogged));
        if buf.filled().len() > before {
            unlogged.lock().bytes = true;
            return Poll::Ready(read);
        }
        // The end, or an error of the connection.
        {
            let mut state = unlogged.lock();
            if !room || !state.bytes {
                return Poll::Ready(read);
            }
            state.waker = Some(cx.waker().clone());
        }
        let wait = self
            .end_wait
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(END_WAIT)));
        ready!(wait.as_mut().poll(cx));
        unlogged.lock().bytes = false;
        Poll::Ready(read)
    }
}

impl AsyncWrite for Connection {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if self.is_closed() {
            return Poll::Ready(Err(hung_up()));
        }
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        if self.is_closed() {
            return Poll::Ready(Err(hung_up()));
        }
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Client ports are used again: an older connection with the marker's port is not the marker.
    #[test]
    fn a_marker_with_a_port_that_was_seen_before_is_waited_for() {
        let connections = Connections::default();
        let wait = Duration::from_millis(20);
        connections.accepted(50_000);
        let before = connections.lock().count;
        let err = connections.wait_for_marker(before, 50_000, wait);
        assert!(
            err.unwrap_err()
                .to_string()
                .contains("accepted no connection")
        );
        connections.accepted(50_001);
        connections.accepted(50_000);
        connections.wait_for_marker(before, 50_000, wait).unwrap();
    }
}
