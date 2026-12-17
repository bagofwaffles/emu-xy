//! The TCP transport (feature `tcp`): a client thread connects over loopback and runs a short
//! session. Where binding a local port is not permitted (some sandboxes answer EPERM), the
//! test reports itself skipped.
#![cfg(feature = "tcp")]

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};

use cpu_api::Cpu;
use cpu_bf::interp::Interp;
use gdb::packet::{frame, Decoder, Event};
use gdb::transport::TcpTransport;
use gdb::{CoreTarget, Session, Stub};

#[path = "../../cpu-bf/tests/harness/mod.rs"]
mod harness;

/// Read until one reply packet has arrived; returns its payload.
fn reply(s: &mut TcpStream, d: &mut Decoder) -> Vec<u8> {
    let mut b = [0u8; 1];
    loop {
        assert_eq!(s.read(&mut b).expect("read"), 1, "stub closed early");
        match d.feed(b[0]) {
            Some(Event::Packet(p)) => return p,
            Some(Event::Ack) | None => {}
            Some(e) => panic!("unexpected {e:?}"),
        }
    }
}

#[test]
fn session_over_loopback() {
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) if e.kind() == ErrorKind::PermissionDenied || e.raw_os_error() == Some(1) => {
            eprintln!("SKIPPED: binding a local port is not permitted here: {e}");
            return;
        }
        Err(e) => panic!("bind: {e}"),
    };
    let addr = listener.local_addr().unwrap();
    let client = std::thread::spawn(move || {
        let mut s = TcpStream::connect(addr).expect("connect");
        let mut d = Decoder::new();
        s.write_all(&frame(b"qC")).unwrap();
        let qc = reply(&mut s, &mut d);
        s.write_all(b"+").unwrap();
        s.write_all(&frame(b"p36")).unwrap();
        let pc = reply(&mut s, &mut d);
        s.write_all(b"+").unwrap();
        s.write_all(&frame(b"D")).unwrap();
        let ok = reply(&mut s, &mut d);
        (qc, pc, ok)
    });
    let (stream, _) = listener.accept().expect("accept");
    let mut io = TcpTransport::from_stream(stream).expect("stream");
    let mut cpu = Interp::new();
    cpu.reset(harness::CODE_BASE);
    let mut t = CoreTarget {
        cpu,
        bus: harness::RamBus::new(),
    };
    let s = Stub::new().serve(&mut t, &mut io).expect("serve");
    assert_eq!(s, Session::Detached);
    let (qc, pc, ok) = client.join().unwrap();
    assert_eq!(qc, b"QC1");
    assert_eq!(pc, b"0000a011");
    assert_eq!(ok, b"OK");
}

#[test]
fn waiting_with_a_timeout_and_a_closed_peer() {
    use gdb::{Transport, Waited};
    use std::time::Duration;
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) if e.kind() == ErrorKind::PermissionDenied || e.raw_os_error() == Some(1) => {
            eprintln!("SKIPPED: binding a local port is not permitted here: {e}");
            return;
        }
        Err(e) => panic!("bind: {e}"),
    };
    let addr = listener.local_addr().unwrap();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let client = std::thread::spawn(move || {
        let mut s = TcpStream::connect(addr).expect("connect");
        go_rx.recv().unwrap();
        s.write_all(b"+").unwrap();
        go_rx.recv().unwrap();
        // dropped: closed
    });
    let (stream, _) = listener.accept().expect("accept");
    let mut io = TcpTransport::from_stream(stream).expect("stream");
    assert_eq!(io.peer_addr().unwrap().ip(), addr.ip());
    assert_eq!(
        io.wait(Duration::from_millis(20)).unwrap(),
        Waited::Nothing,
        "nothing within the time"
    );
    assert_eq!(io.try_read().unwrap(), None);
    go_tx.send(()).unwrap();
    assert_eq!(
        io.wait(Duration::from_secs(10)).unwrap(),
        Waited::Byte(b'+')
    );
    go_tx.send(()).unwrap();
    client.join().unwrap();
    assert_eq!(io.wait(Duration::from_secs(10)).unwrap(), Waited::Closed);
    assert_eq!(
        io.try_read().map_err(|e| e.kind()),
        Err(ErrorKind::UnexpectedEof),
        "a closed peer is an error while running, not silence"
    );
}
