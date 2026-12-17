//! Descriptor parsing: the device descriptor and a configuration's descriptor set, walked as the
//! host reads them (USB 2.0 §9.5, §9.6).
//!
//! A configuration is returned by GET_DESCRIPTOR(CONFIGURATION) as the configuration descriptor
//! followed by its interface, endpoint and class-specific descriptors, in order, `wTotalLength`
//! bytes in all (§9.4.3). Each descriptor starts with `bLength`, `bDescriptorType`. The parser
//! walks them by `bLength`, records every interface alternate setting with its endpoints and
//! keeps class-specific descriptors (`bDescriptorType` 0x24/0x25, USB 2.0 §9.5 leaves them to
//! the class specifications) as raw bytes for the bridges. Interface Association Descriptors
//! (type 11, the USB 2.0 ECN "Interface Association Descriptor", also in USB 3.x §9.6.4) group
//! the interfaces of one function of a composite device.

/// `bDescriptorType` values (USB 2.0 Table 9-5, the IAD ECN).
pub const TYPE_INTERFACE: u8 = 4;
pub const TYPE_ENDPOINT: u8 = 5;
pub const TYPE_IAD: u8 = 11;
/// Class-specific interface and endpoint descriptors (CDC 1.2 Table 12, USB-MIDI 1.0 §6.1.2).
pub const TYPE_CS_INTERFACE: u8 = 0x24;
pub const TYPE_CS_ENDPOINT: u8 = 0x25;

/// The fields of the device descriptor the host uses (USB 2.0 §9.6.1, Table 9-8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceDescriptor {
    pub usb: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub max_packet0: u8,
    pub vendor: u16,
    pub product: u16,
    pub device: u16,
    pub num_configurations: u8,
}

impl DeviceDescriptor {
    /// At least the first 8 bytes (enough for `bMaxPacketSize0`); missing fields read 0.
    pub fn parse(b: &[u8]) -> Option<DeviceDescriptor> {
        if b.len() < 8 || b[1] != 1 {
            return None;
        }
        let g = |i: usize| b.get(i).copied().unwrap_or(0);
        let w = |i: usize| u16::from_le_bytes([g(i), g(i + 1)]);
        Some(DeviceDescriptor {
            usb: w(2),
            class: g(4),
            subclass: g(5),
            protocol: g(6),
            max_packet0: g(7),
            vendor: w(8),
            product: w(10),
            device: w(12),
            num_configurations: g(17),
        })
    }
}

/// Endpoint transfer types (`bmAttributes` bits 1:0, USB 2.0 Table 9-13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferType {
    Control,
    Isochronous,
    Bulk,
    Interrupt,
}

/// An endpoint descriptor (USB 2.0 §9.6.6). Audio-class endpoints are 9 bytes long (USB Audio
/// 1.0 §4.6.1.1, used by USB-MIDI 1.0 §6.2.1); the two extra bytes are ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// `bEndpointAddress`: bit 7 set for IN.
    pub address: u8,
    pub transfer: TransferType,
    /// `wMaxPacketSize` bits 10:0.
    pub max_packet: u16,
    pub interval: u8,
    /// Class-specific endpoint descriptors that follow it.
    pub class_specific: Vec<Vec<u8>>,
}

impl Endpoint {
    pub fn is_in(&self) -> bool {
        self.address & 0x80 != 0
    }
    pub fn number(&self) -> u8 {
        self.address & 0x0f
    }
}

/// One alternate setting of one interface (USB 2.0 §9.6.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    pub number: u8,
    pub alternate: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub endpoints: Vec<Endpoint>,
    /// Class-specific interface descriptors that follow it.
    pub class_specific: Vec<Vec<u8>>,
}

impl Interface {
    /// The first endpoint of this type and direction.
    pub fn endpoint(&self, transfer: TransferType, dir_in: bool) -> Option<&Endpoint> {
        self.endpoints
            .iter()
            .find(|e| e.transfer == transfer && e.is_in() == dir_in)
    }
}

/// An Interface Association Descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Association {
    pub first_interface: u8,
    pub count: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
}

/// A configuration and everything in it (USB 2.0 §9.6.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Configuration {
    pub total_length: u16,
    pub num_interfaces: u8,
    pub value: u8,
    pub attributes: u8,
    pub max_power: u8,
    pub associations: Vec<Association>,
    /// Every interface and alternate setting, in descriptor order.
    pub interfaces: Vec<Interface>,
}

/// Why a descriptor set did not parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DescError {
    Short,
    NotConfiguration,
    BadLength(usize),
}

impl Configuration {
    /// `wTotalLength` from the first 9 bytes.
    pub fn total_length_of(head: &[u8]) -> Option<u16> {
        (head.len() >= 4 && head[1] == 2).then(|| u16::from_le_bytes([head[2], head[3]]))
    }

    pub fn parse(b: &[u8]) -> Result<Configuration, DescError> {
        if b.len() < 9 {
            return Err(DescError::Short);
        }
        if b[1] != 2 || b[0] < 9 {
            return Err(DescError::NotConfiguration);
        }
        let total = usize::from(u16::from_le_bytes([b[2], b[3]])).min(b.len());
        let mut c = Configuration {
            total_length: u16::from_le_bytes([b[2], b[3]]),
            num_interfaces: b[4],
            value: b[5],
            attributes: b[7],
            max_power: b[8],
            associations: Vec::new(),
            interfaces: Vec::new(),
        };
        let mut at = usize::from(b[0]);
        while at + 2 <= total {
            let len = usize::from(b[at]);
            if len < 2 || at + len > total {
                return Err(DescError::BadLength(at));
            }
            let d = &b[at..at + len];
            match d[1] {
                TYPE_INTERFACE if len >= 9 => c.interfaces.push(Interface {
                    number: d[2],
                    alternate: d[3],
                    class: d[5],
                    subclass: d[6],
                    protocol: d[7],
                    endpoints: Vec::new(),
                    class_specific: Vec::new(),
                }),
                TYPE_ENDPOINT if len >= 7 => {
                    let ep = Endpoint {
                        address: d[2],
                        transfer: match d[3] & 3 {
                            0 => TransferType::Control,
                            1 => TransferType::Isochronous,
                            2 => TransferType::Bulk,
                            _ => TransferType::Interrupt,
                        },
                        max_packet: u16::from_le_bytes([d[4], d[5]]) & 0x7ff,
                        interval: d[6],
                        class_specific: Vec::new(),
                    };
                    if let Some(i) = c.interfaces.last_mut() {
                        i.endpoints.push(ep);
                    }
                }
                TYPE_IAD if len >= 8 => c.associations.push(Association {
                    first_interface: d[2],
                    count: d[3],
                    class: d[4],
                    subclass: d[5],
                    protocol: d[6],
                }),
                TYPE_CS_ENDPOINT => {
                    if let Some(e) = c.interfaces.last_mut().and_then(|i| i.endpoints.last_mut()) {
                        e.class_specific.push(d.to_vec());
                    }
                }
                TYPE_CS_INTERFACE => {
                    if let Some(i) = c.interfaces.last_mut() {
                        i.class_specific.push(d.to_vec());
                    }
                }
                _ => {} // anything else (OTG, vendor) is not needed by a bridge
            }
            at += len;
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A composite of this test's own design: an IAD, an interface with a class-specific
    /// descriptor and an interrupt endpoint, a second interface with two bulk endpoints and two
    /// alternates, and a 9-byte audio-style endpoint with a class-specific endpoint descriptor.
    fn sample() -> Vec<u8> {
        let mut v = vec![9, 2, 0, 0, 3, 1, 0, 0x80, 50];
        v.extend([8, 11, 0, 2, 2, 2, 1, 0]);
        v.extend([9, 4, 0, 0, 1, 2, 2, 1, 0]);
        v.extend([5, 0x24, 0, 0x20, 0x01]);
        v.extend([7, 5, 0x82, 3, 16, 0, 9]);
        v.extend([9, 4, 1, 0, 2, 0x0a, 0, 0, 0]);
        v.extend([7, 5, 0x81, 2, 0, 2, 0]);
        v.extend([7, 5, 0x01, 2, 0, 2, 0]);
        v.extend([9, 4, 1, 1, 0, 0x0a, 0, 0, 0]);
        v.extend([9, 4, 2, 0, 1, 1, 3, 0, 0]);
        v.extend([9, 5, 0x04, 2, 64, 0, 0, 0, 0]);
        v.extend([5, 0x25, 1, 1, 1]);
        let n = v.len() as u16;
        v[2..4].copy_from_slice(&n.to_le_bytes());
        v
    }

    #[test]
    fn composite_configuration() {
        let b = sample();
        assert_eq!(
            Configuration::total_length_of(&b[..9]),
            Some(b.len() as u16)
        );
        let c = Configuration::parse(&b).expect("parse");
        assert_eq!((c.num_interfaces, c.value, c.max_power), (3, 1, 50));
        assert_eq!(c.associations.len(), 1);
        assert_eq!(c.associations[0].count, 2);
        assert_eq!(c.interfaces.len(), 4, "every alternate is kept");
        let comm = &c.interfaces[0];
        assert_eq!((comm.class, comm.subclass, comm.protocol), (2, 2, 1));
        assert_eq!(comm.class_specific, vec![vec![5, 0x24, 0, 0x20, 0x01]]);
        let int = comm.endpoint(TransferType::Interrupt, true).expect("int");
        assert_eq!((int.address, int.max_packet, int.interval), (0x82, 16, 9));
        let data = &c.interfaces[1];
        assert_eq!(
            data.endpoint(TransferType::Bulk, true).unwrap().max_packet,
            512
        );
        assert_eq!(data.endpoint(TransferType::Bulk, false).unwrap().address, 1);
        assert_eq!((c.interfaces[2].number, c.interfaces[2].alternate), (1, 1));
        let ms = &c.interfaces[3].endpoints[0];
        assert_eq!(ms.max_packet, 64, "a 9-byte endpoint descriptor");
        assert_eq!(ms.class_specific, vec![vec![5, 0x25, 1, 1, 1]]);
    }

    #[test]
    fn bad_lengths_are_errors() {
        let mut b = sample();
        b[9] = 0; // the IAD's bLength
        assert_eq!(Configuration::parse(&b), Err(DescError::BadLength(9)));
        assert_eq!(Configuration::parse(&b[..5]), Err(DescError::Short));
        let mut d = sample();
        d[1] = 1;
        assert_eq!(Configuration::parse(&d), Err(DescError::NotConfiguration));
    }

    #[test]
    fn device_descriptor_fields() {
        let d = [
            18, 1, 0x00, 0x02, 0xef, 2, 1, 64, 0x34, 0x12, 0x78, 0x56, 0x01, 0x00, 1, 2, 3, 1,
        ];
        let p = DeviceDescriptor::parse(&d).expect("parse");
        assert_eq!((p.usb, p.class, p.max_packet0), (0x0200, 0xef, 64));
        assert_eq!(
            (p.vendor, p.product, p.num_configurations),
            (0x1234, 0x5678, 1)
        );
        assert_eq!(DeviceDescriptor::parse(&d[..8]).unwrap().max_packet0, 64);
        assert!(DeviceDescriptor::parse(&d[..7]).is_none());
    }
}
