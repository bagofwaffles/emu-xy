//! Snapshot primitives: little-endian integers and length-prefixed byte strings over
//! `std::io::Write`/`Read`. Every snapshot in the workspace is built from these so that one
//! reader can walk any of them. No versioning here; each owner writes its own header.

use std::io::{self, Read, Write};

/// Writing side.
pub trait SnapWrite {
    /// One byte.
    fn put_u8(&mut self, v: u8) -> io::Result<()>;
    /// Little-endian u16.
    fn put_u16(&mut self, v: u16) -> io::Result<()>;
    /// Little-endian u32.
    fn put_u32(&mut self, v: u32) -> io::Result<()>;
    /// Little-endian u64.
    fn put_u64(&mut self, v: u64) -> io::Result<()>;
    /// A u64 length then the bytes.
    fn put_bytes(&mut self, v: &[u8]) -> io::Result<()>;
    /// A length-prefixed UTF-8 string.
    fn put_str(&mut self, v: &str) -> io::Result<()> {
        self.put_bytes(v.as_bytes())
    }
}

impl<W: Write + ?Sized> SnapWrite for W {
    fn put_u8(&mut self, v: u8) -> io::Result<()> {
        self.write_all(&[v])
    }
    fn put_u16(&mut self, v: u16) -> io::Result<()> {
        self.write_all(&v.to_le_bytes())
    }
    fn put_u32(&mut self, v: u32) -> io::Result<()> {
        self.write_all(&v.to_le_bytes())
    }
    fn put_u64(&mut self, v: u64) -> io::Result<()> {
        self.write_all(&v.to_le_bytes())
    }
    fn put_bytes(&mut self, v: &[u8]) -> io::Result<()> {
        self.put_u64(v.len() as u64)?;
        self.write_all(v)
    }
}

/// Reading side.
pub trait SnapRead {
    /// One byte.
    fn get_u8(&mut self) -> io::Result<u8>;
    /// Little-endian u16.
    fn get_u16(&mut self) -> io::Result<u16>;
    /// Little-endian u32.
    fn get_u32(&mut self) -> io::Result<u32>;
    /// Little-endian u64.
    fn get_u64(&mut self) -> io::Result<u64>;
    /// A length-prefixed byte string, refusing lengths above `max`.
    fn get_bytes(&mut self, max: usize) -> io::Result<Vec<u8>>;
    /// A length-prefixed UTF-8 string.
    fn get_str(&mut self, max: usize) -> io::Result<String> {
        let b = self.get_bytes(max)?;
        String::from_utf8(b).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
    /// Read a tag and fail with `what` if it is not `expected`.
    fn expect_tag(&mut self, expected: &[u8], what: &str) -> io::Result<()> {
        let mut got = vec![0u8; expected.len()];
        self.read_exact_into(&mut got)?;
        if got == expected {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("snapshot: bad {what} tag"),
            ))
        }
    }
    /// Fill `buf` exactly.
    fn read_exact_into(&mut self, buf: &mut [u8]) -> io::Result<()>;
}

impl<R: Read + ?Sized> SnapRead for R {
    fn get_u8(&mut self) -> io::Result<u8> {
        let mut b = [0u8; 1];
        self.read_exact(&mut b)?;
        Ok(b[0])
    }
    fn get_u16(&mut self) -> io::Result<u16> {
        let mut b = [0u8; 2];
        self.read_exact(&mut b)?;
        Ok(u16::from_le_bytes(b))
    }
    fn get_u32(&mut self) -> io::Result<u32> {
        let mut b = [0u8; 4];
        self.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    fn get_u64(&mut self) -> io::Result<u64> {
        let mut b = [0u8; 8];
        self.read_exact(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }
    fn get_bytes(&mut self, max: usize) -> io::Result<Vec<u8>> {
        let n = self.get_u64()?;
        if n > max as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("snapshot: byte string of {n} exceeds {max}"),
            ));
        }
        let mut v = vec![0u8; n as usize];
        self.read_exact(&mut v)?;
        Ok(v)
    }
    fn read_exact_into(&mut self, buf: &mut [u8]) -> io::Result<()> {
        self.read_exact(buf)
    }
}

/// A snapshot error with a message.
pub fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut v = Vec::new();
        v.put_u8(1).unwrap();
        v.put_u16(0x1234).unwrap();
        v.put_u32(0xdead_beef).unwrap();
        v.put_u64(u64::MAX - 1).unwrap();
        v.put_bytes(b"abc").unwrap();
        v.put_str("xyz").unwrap();
        let mut r = v.as_slice();
        assert_eq!(r.get_u8().unwrap(), 1);
        assert_eq!(r.get_u16().unwrap(), 0x1234);
        assert_eq!(r.get_u32().unwrap(), 0xdead_beef);
        assert_eq!(r.get_u64().unwrap(), u64::MAX - 1);
        assert_eq!(r.get_bytes(10).unwrap(), b"abc");
        assert_eq!(r.get_str(10).unwrap(), "xyz");
        assert!(r.get_u8().is_err());
    }

    #[test]
    fn bytes_limit() {
        let mut v = Vec::new();
        v.put_bytes(&[0u8; 100]).unwrap();
        assert!(v.as_slice().get_bytes(10).is_err());
    }
}
