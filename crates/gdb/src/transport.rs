//! Byte transports for the stub: the [`Transport`] trait, the in-memory [`pipe`] every test
//! uses, and (feature `tcp`) a TCP listener for a real GDB.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::rc::Rc;
use std::time::Duration;

/// What [`Transport::wait`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waited {
    /// A byte.
    Byte(u8),
    /// Nothing within the time.
    Nothing,
    /// No more input will come (the peer closed, or an in-memory script is used up).
    Closed,
}

/// A byte stream to and from the client.
pub trait Transport {
    /// The next byte if one is available without waiting, `Ok(None)` if not. The stub polls
    /// it while the target runs, for the interrupt byte.
    fn try_read(&mut self) -> io::Result<Option<u8>>;
    /// The next byte, waiting for it; `Ok(None)` when no more input will come (the peer
    /// closed, or an in-memory script is used up).
    fn read(&mut self) -> io::Result<Option<u8>>;
    /// Send bytes.
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    /// The next byte, waiting at most `timeout` for it. The default waits as [`Transport::read`]
    /// does (an in-memory pipe has nothing to wait for).
    fn wait(&mut self, timeout: Duration) -> io::Result<Waited> {
        let _ = timeout;
        Ok(match self.read()? {
            Some(b) => Waited::Byte(b),
            None => Waited::Closed,
        })
    }
}

type Queue = Rc<RefCell<VecDeque<u8>>>;

/// The stub's end of an in-memory pipe. `read` returns `None` once the client's bytes are
/// used up, which ends [`crate::Stub::serve`] so a single-threaded test can check the reply
/// and send the next packet.
#[derive(Debug)]
pub struct MemTransport {
    rx: Queue,
    tx: Queue,
}

/// The client's end of an in-memory pipe.
#[derive(Debug)]
pub struct MemClient {
    tx: Queue,
    rx: Queue,
}

/// A connected in-memory pair.
pub fn pipe() -> (MemTransport, MemClient) {
    let a: Queue = Rc::default();
    let b: Queue = Rc::default();
    (
        MemTransport {
            rx: a.clone(),
            tx: b.clone(),
        },
        MemClient { tx: a, rx: b },
    )
}

impl Transport for MemTransport {
    fn try_read(&mut self) -> io::Result<Option<u8>> {
        Ok(self.rx.borrow_mut().pop_front())
    }
    fn read(&mut self) -> io::Result<Option<u8>> {
        self.try_read()
    }
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.tx.borrow_mut().extend(data);
        Ok(())
    }
}

impl MemClient {
    /// Queue bytes for the stub.
    pub fn send(&self, data: &[u8]) {
        self.tx.borrow_mut().extend(data);
    }
    /// Everything the stub has written since the last call.
    pub fn take(&self) -> Vec<u8> {
        self.rx.borrow_mut().drain(..).collect()
    }
}

#[cfg(feature = "tcp")]
pub use tcp::TcpTransport;

#[cfg(feature = "tcp")]
mod tcp {
    use super::{Transport, Waited};
    use std::io::{self, Read, Write};
    use std::net::{TcpListener, TcpStream, ToSocketAddrs};
    use std::time::Duration;

    /// One accepted GDB connection.
    #[derive(Debug)]
    pub struct TcpTransport {
        stream: TcpStream,
    }

    impl TcpTransport {
        /// Bind `addr` and wait for one client. Binding may fail with `PermissionDenied`
        /// where local listening is not allowed (some sandboxes).
        pub fn accept_one(addr: impl ToSocketAddrs) -> io::Result<TcpTransport> {
            let listener = TcpListener::bind(addr)?;
            let (stream, _) = listener.accept()?;
            TcpTransport::from_stream(stream)
        }

        /// The client's address.
        pub fn peer_addr(&self) -> io::Result<std::net::SocketAddr> {
            self.stream.peer_addr()
        }

        /// Wrap a connected stream.
        pub fn from_stream(stream: TcpStream) -> io::Result<TcpTransport> {
            stream.set_nodelay(true)?;
            Ok(TcpTransport { stream })
        }
    }

    impl Transport for TcpTransport {
        fn try_read(&mut self) -> io::Result<Option<u8>> {
            self.stream.set_nonblocking(true)?;
            let mut b = [0u8; 1];
            let r = self.stream.read(&mut b);
            self.stream.set_nonblocking(false)?;
            match r {
                Ok(1) => Ok(Some(b[0])),
                // the peer closed: no interrupt byte will ever come, and the target must not run
                // on for a client that is gone
                Ok(_) => Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the GDB client closed the connection",
                )),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
                Err(e) => Err(e),
            }
        }
        fn read(&mut self) -> io::Result<Option<u8>> {
            let mut b = [0u8; 1];
            loop {
                match self.stream.read(&mut b) {
                    Ok(0) => return Ok(None),
                    Ok(_) => return Ok(Some(b[0])),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        fn write(&mut self, data: &[u8]) -> io::Result<()> {
            self.stream.write_all(data)?;
            self.stream.flush()
        }
        fn wait(&mut self, timeout: Duration) -> io::Result<Waited> {
            self.stream
                .set_read_timeout(Some(timeout.max(Duration::from_millis(1))))?;
            let mut b = [0u8; 1];
            let r = loop {
                match self.stream.read(&mut b) {
                    Ok(0) => break Ok(Waited::Closed),
                    Ok(_) => break Ok(Waited::Byte(b[0])),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        break Ok(Waited::Nothing)
                    }
                    Err(e) => break Err(e),
                }
            };
            self.stream.set_read_timeout(None)?;
            r
        }
    }
}
