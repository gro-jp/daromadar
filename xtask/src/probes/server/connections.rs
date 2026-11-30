//! Which connections of the probe server are open: how the runner knows that everything a client sent before it
//! exited has been read and logged.
//!
//! A client can write a request and exit before the server's thread gets its turn. The request then waits in the
//! accept queue or in the socket, and a slice of the log that is cut at once does not have it. [`Connections::drain`]
//! therefore connects to the server itself: the accept queue is first in, first out, so once that connection was
//! accepted, so were all that came before it. Then it waits until none is open. A client that is gone has closed its
//! connections, and the server closes its side only when it has read what was sent and answered it (or found out
//! that nobody waits for the answer).

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};

/// How long the server may take to accept a connection: long, because on a busy machine its thread may be late.
const ACCEPT_WAIT: Duration = Duration::from_secs(30);

/// How many accepted connections are remembered.
const REMEMBERED: usize = 1024;

#[derive(Debug, Default)]
struct State {
    /// Connections that the server has not closed.
    open: usize,
    /// Handlers of streams that still run (their client can be gone).
    running: usize,
    /// The ports of the clients that were accepted last.
    accepted: VecDeque<u16>,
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
        let marker = std::net::TcpStream::connect_timeout(&server, ACCEPT_WAIT)
            .context("the probe server does not accept connections")?;
        let port = marker
            .local_addr()
            .context("reading the address of a connection")?
            .port();
        let (state, accepted) = self.wait(ACCEPT_WAIT, |state| state.accepted.contains(&port));
        drop(state);
        if !accepted {
            anyhow::bail!(
                "the probe server accepted no connection for {} s",
                ACCEPT_WAIT.as_secs()
            );
        }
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
        self.connections.change(|state| {
            state.open += 1;
            state.accepted.push_back(addr.port());
            if state.accepted.len() > REMEMBERED {
                state.accepted.pop_front();
            }
        });
        let connections = Arc::clone(&self.connections);
        (
            Connection {
                stream,
                connections,
            },
            addr,
        )
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// One connection of the server; closed when it is dropped.
#[derive(Debug)]
pub(crate) struct Connection {
    stream: TcpStream,
    connections: Arc<Connections>,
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
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Connection {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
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
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
}
