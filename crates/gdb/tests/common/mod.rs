//! A scripted RSP client over the in-memory pipe. Single-threaded: each request queues a
//! framed packet, runs the stub until its input is used up, then checks the stub's `+`, the
//! reply's framing and checksum, and acknowledges it.
#![allow(dead_code)]

use gdb::packet::{frame, Decoder, Event};
use gdb::{pipe, MemClient, MemTransport, Session, Stub, Target};

pub struct Client {
    pub stub: Stub,
    pub io: MemTransport,
    pub peer: MemClient,
    pub acks: bool,
}

impl Client {
    pub fn new() -> Client {
        let (io, peer) = pipe();
        Client {
            stub: Stub::new(),
            io,
            peer,
            acks: true,
        }
    }

    /// Send raw bytes, run the stub; returns what it wrote and how `serve` ended.
    pub fn raw(&mut self, t: &mut dyn Target, bytes: &[u8]) -> (Vec<u8>, Session) {
        self.peer.send(bytes);
        let s = self.stub.serve(t, &mut self.io).expect("serve");
        (self.peer.take(), s)
    }

    /// One request and its reply payload.
    pub fn req(&mut self, t: &mut dyn Target, payload: &str) -> String {
        self.req_then(t, payload, b"")
    }

    /// One request, `extra` bytes queued right behind it (the interrupt byte), its reply.
    pub fn req_then(&mut self, t: &mut dyn Target, payload: &str, extra: &[u8]) -> String {
        let mut bytes = frame(payload.as_bytes());
        bytes.extend_from_slice(extra);
        let (out, s) = self.raw(t, &bytes);
        assert_eq!(s, Session::InputEnd, "{payload}");
        let events = decode(&out);
        let mut it = events.into_iter();
        if self.acks {
            assert_eq!(it.next(), Some(Event::Ack), "stub acknowledges {payload}");
        }
        let r = match it.next() {
            Some(Event::Packet(p)) => String::from_utf8(p).expect("utf-8 reply"),
            other => panic!("{payload}: expected a reply packet, got {other:?}"),
        };
        assert_eq!(it.next(), None, "{payload}: one reply only");
        if self.acks {
            self.peer.send(b"+");
        }
        if payload == "QStartNoAckMode" {
            self.acks = false;
        }
        r
    }

    /// A register by GDB number, as a little-endian 32-bit value.
    pub fn reg32(&mut self, t: &mut dyn Target, n: usize) -> u32 {
        let h = self.req(t, &format!("p{n:x}"));
        let b = gdb::packet::from_hex(h.as_bytes()).expect("hex");
        u32::from_le_bytes(b[..4].try_into().unwrap())
    }
}

/// Every event in a byte string (checksums verified by the decoder).
pub fn decode(bytes: &[u8]) -> Vec<Event> {
    let mut d = Decoder::new();
    bytes.iter().filter_map(|&b| d.feed(b)).collect()
}

/// A 32-bit value as the 8 hex digits of its little-endian bytes.
pub fn le_hex(v: u32) -> String {
    gdb::packet::to_hex(&v.to_le_bytes())
}
