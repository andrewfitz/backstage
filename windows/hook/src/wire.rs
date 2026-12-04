//! Versioned wire records for the cooperative developer fixture.

use std::fmt;

pub const MAGIC: u32 = 0x4b48_5342;
pub const VERSION: u16 = 1;
pub const REQUEST_LEN: usize = 64;
pub const RESPONSE_LEN: usize = 56;
pub const FLAG_TASKBAR: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Machine {
    #[cfg(feature = "abi-fixture-matrix")]
    X86 = 0x014c,
    X64 = 0x8664,
    Arm64 = 0xaa64,
    #[cfg(feature = "abi-fixture-matrix")]
    Arm64Ec = 0xa641,
}

impl Machine {
    /// Interprets the process and native machine values from IsWow64Process2.
    pub fn from_windows_machines(process_machine: u16, native_machine: u16) -> Result<Self, Error> {
        match (process_machine, native_machine) {
            (0, 0x8664) => Ok(Self::X64),
            (0, 0xaa64) => Ok(Self::Arm64),
            _ => Err(Error::Machine),
        }
    }

    /// Cross-check the kernel machine report against an independently identified fixture image.
    #[cfg(feature = "abi-fixture-matrix")]
    pub fn fixture_abi_matches(self, process: u16, native: u16) -> bool {
        match self {
            Self::X86 => matches!((process, native), (0, 0x014c) | (0x014c, 0x8664 | 0xaa64)),
            Self::X64 => matches!((process, native), (0, 0x8664) | (0 | 0x8664, 0xaa64)),
            Self::Arm64 => (process, native) == (0, 0xaa64),
            Self::Arm64Ec => matches!((process, native), (0 | 0x8664, 0xaa64)),
        }
    }

    /// ABI of this cooperating fixture build, independently of Windows emulation reporting.
    #[cfg(feature = "abi-fixture-matrix")]
    pub fn compiled_fixture() -> Option<Self> {
        if cfg!(target_arch = "x86") {
            Some(Self::X86)
        } else if cfg!(target_arch = "x86_64") {
            Some(Self::X64)
        } else if cfg!(target_arch = "aarch64") {
            Some(Self::Arm64)
        } else if cfg!(target_arch = "arm64ec") {
            Some(Self::Arm64Ec)
        } else {
            None
        }
    }
}

impl TryFrom<u16> for Machine {
    type Error = Error;

    fn try_from(value: u16) -> Result<Self, Error> {
        match value {
            #[cfg(feature = "abi-fixture-matrix")]
            0x014c => Ok(Self::X86),
            0x8664 => Ok(Self::X64),
            0xaa64 => Ok(Self::Arm64),
            #[cfg(feature = "abi-fixture-matrix")]
            0xa641 => Ok(Self::Arm64Ec),
            _ => Err(Error::Machine),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub capability: [u8; 16],
    pub pid: u32,
    pub machine: Machine,
    pub flags: u16,
    pub birth: u64,
    pub bounds: Bounds,
}

impl Request {
    pub fn encode(&self) -> Result<[u8; REQUEST_LEN], Error> {
        self.validate()?;
        let mut bytes = encode_header(
            self.capability,
            self.pid,
            self.machine,
            self.flags,
            self.birth,
        );
        bytes[40..44].copy_from_slice(&self.bounds.left.to_le_bytes());
        bytes[44..48].copy_from_slice(&self.bounds.top.to_le_bytes());
        bytes[48..52].copy_from_slice(&self.bounds.right.to_le_bytes());
        bytes[52..56].copy_from_slice(&self.bounds.bottom.to_le_bytes());
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let header = Header::decode(bytes, REQUEST_LEN)?;
        let request = Self {
            capability: header.capability,
            pid: header.pid,
            machine: header.machine,
            flags: header.field,
            birth: header.birth,
            bounds: Bounds {
                left: i32::from_le_bytes(read(bytes, 40)),
                top: i32::from_le_bytes(read(bytes, 44)),
                right: i32::from_le_bytes(read(bytes, 48)),
                bottom: i32::from_le_bytes(read(bytes, 52)),
            },
        };
        request.validate()?;
        Ok(request)
    }

    pub fn validate_identity(&self, pid: u32, machine: Machine, birth: u64) -> Result<(), Error> {
        self.validate()?;
        if (self.pid, self.machine, self.birth) != (pid, machine, birth) {
            return Err(Error::Identity);
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), Error> {
        validate_header_fields(self.capability, self.pid, self.birth)?;
        if self.flags & !FLAG_TASKBAR != 0 {
            return Err(Error::Flags);
        }
        if self.bounds.left >= self.bounds.right || self.bounds.top >= self.bounds.bottom {
            return Err(Error::Bounds);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Phase {
    Ready = 1,
    Released = 2,
}

impl TryFrom<u16> for Phase {
    type Error = Error;

    fn try_from(value: u16) -> Result<Self, Error> {
        match value {
            1 => Ok(Self::Ready),
            2 => Ok(Self::Released),
            _ => Err(Error::Phase),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Response {
    pub capability: [u8; 16],
    pub pid: u32,
    pub machine: Machine,
    pub phase: Phase,
    pub birth: u64,
    pub qpc: u64,
}

impl Response {
    pub fn encode(&self) -> Result<[u8; RESPONSE_LEN], Error> {
        self.validate()?;
        let mut bytes = encode_header(
            self.capability,
            self.pid,
            self.machine,
            self.phase as u16,
            self.birth,
        );
        bytes[40..48].copy_from_slice(&self.qpc.to_le_bytes());
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let header = Header::decode(bytes, RESPONSE_LEN)?;
        let response = Self {
            capability: header.capability,
            pid: header.pid,
            machine: header.machine,
            phase: Phase::try_from(header.field)?,
            birth: header.birth,
            qpc: u64::from_le_bytes(read(bytes, 40)),
        };
        response.validate()?;
        Ok(response)
    }

    pub fn correlate(&self, request: &Request, phase: Phase) -> Result<(), Error> {
        self.validate()?;
        request.validate_identity(self.pid, self.machine, self.birth)?;
        if self.capability != request.capability {
            return Err(Error::Capability);
        }
        if self.phase != phase {
            return Err(Error::Phase);
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), Error> {
        validate_header_fields(self.capability, self.pid, self.birth)?;
        if self.qpc == 0 {
            return Err(Error::Qpc);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Size,
    Magic,
    Version,
    Capability,
    Identity,
    Machine,
    Flags,
    Bounds,
    Phase,
    Qpc,
    Reserved,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Size => "invalid hook record size",
            Self::Magic => "invalid hook record magic",
            Self::Version => "unsupported hook protocol version",
            Self::Capability => "missing or mismatched hook capability",
            Self::Identity => "missing or mismatched hook process identity",
            Self::Machine => "unsupported hook process architecture",
            Self::Flags => "unsupported hook flags",
            Self::Bounds => "invalid hook monitor bounds",
            Self::Phase => "invalid or unexpected hook response phase",
            Self::Qpc => "missing hook performance counter",
            Self::Reserved => "nonzero reserved hook record bytes",
        })
    }
}

impl std::error::Error for Error {}

struct Header {
    capability: [u8; 16],
    pid: u32,
    machine: Machine,
    field: u16,
    birth: u64,
}

impl Header {
    fn decode(bytes: &[u8], size: usize) -> Result<Self, Error> {
        if bytes.len() != size || usize::from(u16::from_le_bytes(read(bytes, 6))) != size {
            return Err(Error::Size);
        }
        if u32::from_le_bytes(read(bytes, 0)) != MAGIC {
            return Err(Error::Magic);
        }
        if u16::from_le_bytes(read(bytes, 4)) != VERSION {
            return Err(Error::Version);
        }
        if bytes[size - 8..].iter().any(|&byte| byte != 0) {
            return Err(Error::Reserved);
        }
        Ok(Self {
            capability: read(bytes, 8),
            pid: u32::from_le_bytes(read(bytes, 24)),
            machine: Machine::try_from(u16::from_le_bytes(read(bytes, 28)))?,
            field: u16::from_le_bytes(read(bytes, 30)),
            birth: u64::from_le_bytes(read(bytes, 32)),
        })
    }
}

fn validate_header_fields(capability: [u8; 16], pid: u32, birth: u64) -> Result<(), Error> {
    if capability == [0; 16] {
        return Err(Error::Capability);
    }
    if pid == 0 || birth == 0 {
        return Err(Error::Identity);
    }
    Ok(())
}

fn encode_header<const N: usize>(
    capability: [u8; 16],
    pid: u32,
    machine: Machine,
    field: u16,
    birth: u64,
) -> [u8; N] {
    let mut bytes = [0; N];
    bytes[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    bytes[4..6].copy_from_slice(&VERSION.to_le_bytes());
    bytes[6..8].copy_from_slice(&(N as u16).to_le_bytes());
    bytes[8..24].copy_from_slice(&capability);
    bytes[24..28].copy_from_slice(&pid.to_le_bytes());
    bytes[28..30].copy_from_slice(&(machine as u16).to_le_bytes());
    bytes[30..32].copy_from_slice(&field.to_le_bytes());
    bytes[32..40].copy_from_slice(&birth.to_le_bytes());
    bytes
}

fn read<const N: usize>(bytes: &[u8], offset: usize) -> [u8; N] {
    bytes[offset..offset + N]
        .try_into()
        .expect("fixed field within a validated record")
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST: Request = Request {
        capability: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        pid: 0x4433_2211,
        machine: Machine::Arm64,
        flags: FLAG_TASKBAR,
        birth: 0x0807_0605_0403_0201,
        bounds: Bounds {
            left: -2,
            top: -1,
            right: 0x0102,
            bottom: 0x0304,
        },
    };

    const RESPONSE: Response = Response {
        capability: REQUEST.capability,
        pid: REQUEST.pid,
        machine: REQUEST.machine,
        phase: Phase::Released,
        birth: REQUEST.birth,
        qpc: 0x1817_1615_1413_1211,
    };

    #[test]
    fn fixed_little_endian_layout() {
        let request_bytes = [
            b'B', b'S', b'H', b'K', 1, 0, 64, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14,
            15, 0x11, 0x22, 0x33, 0x44, 0x64, 0xaa, 1, 0, 1, 2, 3, 4, 5, 6, 7, 8, 0xfe, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 2, 1, 0, 0, 4, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let response_bytes = [
            b'B', b'S', b'H', b'K', 1, 0, 56, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14,
            15, 0x11, 0x22, 0x33, 0x44, 0x64, 0xaa, 2, 0, 1, 2, 3, 4, 5, 6, 7, 8, 0x11, 0x12, 0x13,
            0x14, 0x15, 0x16, 0x17, 0x18, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(REQUEST.encode().unwrap(), request_bytes);
        assert_eq!(Request::decode(&request_bytes), Ok(REQUEST));
        assert_eq!(RESPONSE.encode().unwrap(), response_bytes);
        assert_eq!(Response::decode(&response_bytes), Ok(RESPONSE));
    }

    #[test]
    fn rejects_skew_and_malformed_records() {
        let request_bytes = REQUEST.encode().unwrap();
        let response_bytes = RESPONSE.encode().unwrap();
        assert_eq!(Request::decode(&request_bytes[..63]), Err(Error::Size));
        assert_eq!(Response::decode(&response_bytes[..55]), Err(Error::Size));
        assert_eq!(Request::decode(&[0; 65]), Err(Error::Size));
        assert_eq!(Response::decode(&[0; 57]), Err(Error::Size));
        for (offset, replacement, error) in [
            (0, 0, Error::Magic),
            (4, 2, Error::Version),
            (6, 56, Error::Size),
            (28, 0, Error::Machine),
            (30, 2, Error::Flags),
            (56, 1, Error::Reserved),
        ] {
            let mut malformed = request_bytes;
            malformed[offset] = replacement;
            assert_eq!(Request::decode(&malformed), Err(error));
        }
        for (offset, replacement, error) in [
            (0, 0, Error::Magic),
            (4, 2, Error::Version),
            (6, 64, Error::Size),
            (28, 0, Error::Machine),
            (30, 3, Error::Phase),
            (48, 1, Error::Reserved),
        ] {
            let mut malformed = response_bytes;
            malformed[offset] = replacement;
            assert_eq!(Response::decode(&malformed), Err(error));
        }

        let mut malformed = request_bytes;
        malformed[8..24].fill(0);
        assert_eq!(Request::decode(&malformed), Err(Error::Capability));
        let mut malformed = request_bytes;
        malformed[24..28].fill(0);
        assert_eq!(Request::decode(&malformed), Err(Error::Identity));
        let mut malformed = request_bytes;
        malformed[32..40].fill(0);
        assert_eq!(Request::decode(&malformed), Err(Error::Identity));
        let mut malformed = request_bytes;
        malformed[48..52].copy_from_slice(&REQUEST.bounds.left.to_le_bytes());
        assert_eq!(Request::decode(&malformed), Err(Error::Bounds));
        let mut malformed = response_bytes;
        malformed[40..48].fill(0);
        assert_eq!(Response::decode(&malformed), Err(Error::Qpc));
    }

    #[test]
    fn rejects_spoofed_identity_capability_and_phase() {
        assert_eq!(RESPONSE.correlate(&REQUEST, Phase::Released), Ok(()));
        assert_eq!(
            RESPONSE.correlate(&REQUEST, Phase::Ready),
            Err(Error::Phase)
        );

        for response in [
            Response {
                pid: REQUEST.pid + 1,
                ..RESPONSE
            },
            Response {
                machine: Machine::X64,
                ..RESPONSE
            },
            Response {
                birth: REQUEST.birth + 1,
                ..RESPONSE
            },
        ] {
            assert_eq!(
                response.correlate(&REQUEST, Phase::Released),
                Err(Error::Identity)
            );
            assert_eq!(
                REQUEST.validate_identity(response.pid, response.machine, response.birth),
                Err(Error::Identity),
            );
        }
        let response = Response {
            capability: [1; 16],
            ..RESPONSE
        };
        assert_eq!(
            response.correlate(&REQUEST, Phase::Released),
            Err(Error::Capability)
        );
    }

    #[test]
    fn unsupported_process_abis_cannot_use_the_hook() {
        assert_eq!(Machine::from_windows_machines(0, 0x8664), Ok(Machine::X64));
        assert_eq!(
            Machine::from_windows_machines(0, 0xaa64),
            Ok(Machine::Arm64)
        );
        for (process, native) in [(0x014c, 0x8664), (0x8664, 0xaa64), (0, 0x014c), (0, 0)] {
            assert_eq!(
                Machine::from_windows_machines(process, native),
                Err(Error::Machine)
            );
        }
    }

    #[cfg(feature = "abi-fixture-matrix")]
    #[test]
    fn fixture_image_disambiguates_emulation_without_changing_the_native_gate() {
        assert!(Machine::X86.fixture_abi_matches(0x014c, 0x8664));
        assert!(Machine::X86.fixture_abi_matches(0x014c, 0xaa64));
        assert!(Machine::Arm64Ec.fixture_abi_matches(0x8664, 0xaa64));
        assert!(!Machine::Arm64Ec.fixture_abi_matches(0, 0x8664));
        assert!(!Machine::Arm64.fixture_abi_matches(0x8664, 0xaa64));
        assert!(Machine::from_windows_machines(0x014c, 0xaa64).is_err());
        assert!(Machine::from_windows_machines(0xa641, 0xaa64).is_err());
    }
}
