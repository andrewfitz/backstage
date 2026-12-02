use std::io::{self, Read, Seek, SeekFrom};

use crate::wire::Machine;

pub(crate) fn verify_dll(image: &mut (impl Read + Seek), machine: Machine) -> io::Result<()> {
    let mut dos = [0_u8; 64];
    image.read_exact(&mut dos)?;
    let offset = u64::from(u32::from_le_bytes(dos[60..64].try_into().unwrap()));
    if &dos[..2] != b"MZ" || offset < dos.len() as u64 {
        return Err(invalid_image());
    }
    image.seek(SeekFrom::Start(offset))?;
    let mut pe = [0_u8; 26];
    image.read_exact(&mut pe)?;
    let encoded_machine = u16::from_le_bytes([pe[4], pe[5]]);
    let optional_header_size = u16::from_le_bytes([pe[20], pe[21]]);
    let characteristics = u16::from_le_bytes([pe[22], pe[23]]);
    if &pe[..4] != b"PE\0\0"
        || encoded_machine != machine as u16
        || optional_header_size < 112
        || characteristics & 0x2002 != 0x2002 // executable image and DLL
        || pe[24..26] != 0x020b_u16.to_le_bytes()
        || image.seek(SeekFrom::End(0))? < offset + 24 + u64::from(optional_header_size)
    {
        return Err(invalid_image());
    }
    Ok(())
}

fn invalid_image() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid or mismatched native fixture hook DLL",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn verify(image: &[u8], machine: Machine) -> bool {
        verify_dll(&mut Cursor::new(image), machine).is_ok()
    }

    #[test]
    fn refuses_other_machine_exes_and_malformed_headers() {
        let mut image = [0_u8; 64 + 24 + 112];
        image[..2].copy_from_slice(b"MZ");
        image[60] = 64;
        image[64..68].copy_from_slice(b"PE\0\0");
        image[68..70].copy_from_slice(&(Machine::Arm64 as u16).to_le_bytes());
        image[84] = 112;
        image[86..90].copy_from_slice(&[0x02, 0x20, 0x0b, 0x02]);
        assert!(verify(&image, Machine::Arm64));
        assert!(!verify(&image, Machine::X64));
        assert!(!verify(&image[..88], Machine::Arm64));
        assert!(!verify(&image[..90], Machine::Arm64));
        image[87] = 0;
        assert!(!verify(&image, Machine::Arm64));
        image[60] = 63;
        assert!(!verify(&image, Machine::Arm64));
    }
}
