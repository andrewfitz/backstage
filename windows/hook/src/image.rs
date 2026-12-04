use std::io::{self, Read, Seek, SeekFrom};

use crate::wire::Machine;

pub(crate) fn verify_dll(image: &mut (impl Read + Seek), machine: Machine) -> io::Result<()> {
    verify(image, machine, true)
}

#[cfg(feature = "abi-fixture-matrix")]
#[doc(hidden)]
pub fn verify_fixture_exe(image: &mut (impl Read + Seek), machine: Machine) -> io::Result<()> {
    verify(image, machine, false)
}

fn verify(image: &mut (impl Read + Seek), machine: Machine, dll: bool) -> io::Result<()> {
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
    let (expected_machine, expected_magic, minimum_optional_size): (u16, u16, u16) = match machine {
        #[cfg(feature = "abi-fixture-matrix")]
        Machine::X86 => (0x014c, 0x010b_u16, 96),
        #[cfg(feature = "abi-fixture-matrix")]
        Machine::Arm64Ec => (0x8664, 0x020b, 112),
        _ => (machine as u16, 0x020b, 112),
    };
    if &pe[..4] != b"PE\0\0"
        || encoded_machine != expected_machine
        || optional_header_size < minimum_optional_size
        || characteristics & 2 == 0 // executable image
        || (characteristics & 0x2000 != 0) != dll
        || pe[24..26] != expected_magic.to_le_bytes()
        || image.seek(SeekFrom::End(0))? < offset + 24 + u64::from(optional_header_size)
    {
        return Err(invalid_image());
    }
    #[cfg(feature = "abi-fixture-matrix")]
    if matches!(machine, Machine::X64 | Machine::Arm64Ec)
        && has_arm64ec_metadata(image, offset, &pe, optional_header_size)?
            != (machine == Machine::Arm64Ec)
    {
        return Err(invalid_image());
    }
    Ok(())
}

#[cfg(feature = "abi-fixture-matrix")]
fn has_arm64ec_metadata(
    image: &mut (impl Read + Seek),
    pe_offset: u64,
    pe: &[u8; 26],
    optional_size: u16,
) -> io::Result<bool> {
    const DIRECTORY_COUNT: u64 = 108;
    const LOAD_CONFIG_DIRECTORY: u64 = 112 + 10 * 8;
    const CHPE_POINTER: u64 = 200;
    let optional = pe_offset + 24;
    let count = u32::from_le_bytes(read_at(image, optional + DIRECTORY_COUNT)?);
    if count <= 10 {
        return Ok(false);
    }
    if u64::from(optional_size) < LOAD_CONFIG_DIRECTORY + 8 {
        return Err(invalid_image());
    }
    let directory: [u8; 8] = read_at(image, optional + LOAD_CONFIG_DIRECTORY)?;
    let load_config = u32::from_le_bytes(directory[..4].try_into().unwrap());
    let load_config_size = u32::from_le_bytes(directory[4..].try_into().unwrap());
    if load_config == 0 && load_config_size == 0 {
        return Ok(false);
    }
    if load_config == 0 || load_config_size < 4 {
        return Err(invalid_image());
    }
    let sections = optional + u64::from(optional_size);
    let section_count = u16::from_le_bytes([pe[6], pe[7]]);
    let config_offset = section_offset(
        image,
        sections,
        section_count,
        load_config,
        load_config_size,
    )?;
    let actual_size = u32::from_le_bytes(read_at(image, config_offset)?);
    if actual_size < 4 || actual_size > load_config_size {
        return Err(invalid_image());
    }
    if u64::from(actual_size) < CHPE_POINTER + 8 {
        return Ok(false);
    }
    let pointer = u64::from_le_bytes(read_at(image, config_offset + CHPE_POINTER)?);
    if pointer == 0 {
        return Ok(false);
    }
    let image_base = u64::from_le_bytes(read_at(image, optional + 24)?);
    let rva = pointer
        .checked_sub(image_base)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(invalid_image)?;
    let metadata = section_offset(image, sections, section_count, rva, 12)?;
    let header: [u8; 12] = read_at(image, metadata)?;
    let version = u32::from_le_bytes(header[..4].try_into().unwrap());
    let map_rva = u32::from_le_bytes(header[4..8].try_into().unwrap());
    let map_count = u32::from_le_bytes(header[8..12].try_into().unwrap());
    if version == 0 || map_rva == 0 || map_count == 0 {
        return Err(invalid_image());
    }
    let map_size = map_count.checked_mul(8).ok_or_else(invalid_image)?;
    section_offset(image, sections, section_count, map_rva, map_size)?;
    Ok(true)
}

#[cfg(feature = "abi-fixture-matrix")]
fn section_offset(
    image: &mut (impl Read + Seek),
    table: u64,
    count: u16,
    rva: u32,
    length: u32,
) -> io::Result<u64> {
    // Windows images may contain at most 96 sections.
    if count == 0 || count > 96 {
        return Err(invalid_image());
    }
    let image_len = image.seek(SeekFrom::End(0))?;
    let mut matched = None;
    for index in 0..u64::from(count) {
        let section: [u8; 40] = read_at(image, table + index * 40)?;
        let read_u32 = |offset| u32::from_le_bytes(section[offset..offset + 4].try_into().unwrap());
        let virtual_address = read_u32(12);
        let file_size = read_u32(16);
        let file_offset = u64::from(read_u32(20));
        if let Some(delta) = rva.checked_sub(virtual_address)
            && let Some(end) = delta.checked_add(length)
            && end <= file_size
            && end <= read_u32(8)
        {
            if file_offset + u64::from(end) > image_len || matched.is_some() {
                return Err(invalid_image());
            }
            matched = Some(file_offset + u64::from(delta));
        }
    }
    matched.ok_or_else(invalid_image)
}

#[cfg(feature = "abi-fixture-matrix")]
fn read_at<const N: usize>(image: &mut (impl Read + Seek), offset: u64) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    image.seek(SeekFrom::Start(offset))?;
    image.read_exact(&mut bytes)?;
    Ok(bytes)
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

    #[cfg(feature = "abi-fixture-matrix")]
    #[test]
    fn distinguishes_pe32_x86_and_amd64_hybrid_images() {
        fn put(image: &mut [u8], offset: usize, bytes: impl AsRef<[u8]>) {
            let bytes = bytes.as_ref();
            image[offset..offset + bytes.len()].copy_from_slice(bytes);
        }
        const OPTIONAL: usize = 88;
        const SECTION: usize = OPTIONAL + 240;
        let mut image = [0_u8; 1024];
        put(&mut image, 0, b"MZ");
        put(&mut image, 60, 64_u32.to_le_bytes());
        put(&mut image, 64, b"PE\0\0");
        put(&mut image, 68, 0x014c_u16.to_le_bytes());
        put(&mut image, 70, 1_u16.to_le_bytes());
        put(&mut image, 84, 240_u16.to_le_bytes());
        put(&mut image, 86, 0x2002_u16.to_le_bytes());
        put(&mut image, OPTIONAL, 0x010b_u16.to_le_bytes());
        assert!(verify(&image, Machine::X86));
        assert!(!verify(&image, Machine::X64));
        assert!(verify_fixture_exe(&mut Cursor::new(image), Machine::X86).is_err());
        put(&mut image, 86, 2_u16.to_le_bytes());
        assert!(verify_fixture_exe(&mut Cursor::new(image), Machine::X86).is_ok());
        put(&mut image, 86, 0x2002_u16.to_le_bytes());
        put(&mut image, 68, 0x8664_u16.to_le_bytes());
        put(&mut image, OPTIONAL, 0x020b_u16.to_le_bytes());
        assert!(verify(&image, Machine::X64));
        assert!(!verify(&image, Machine::Arm64Ec));
        assert!(!verify(&image, Machine::X86));
        put(&mut image, OPTIONAL + 24, 0x180000000_u64.to_le_bytes());
        put(&mut image, OPTIONAL + 108, 16_u32.to_le_bytes());
        put(&mut image, OPTIONAL + 192, 0x1000_u32.to_le_bytes());
        put(&mut image, OPTIONAL + 196, 208_u32.to_le_bytes());
        put(&mut image, SECTION + 8, 512_u32.to_le_bytes());
        put(&mut image, SECTION + 12, 0x1000_u32.to_le_bytes());
        put(&mut image, SECTION + 16, 512_u32.to_le_bytes());
        put(&mut image, SECTION + 20, 512_u32.to_le_bytes());
        put(&mut image, 512, 208_u32.to_le_bytes());
        put(&mut image, 712, 0x1800010d0_u64.to_le_bytes());
        put(&mut image, 720, 1_u32.to_le_bytes());
        put(&mut image, 724, 0x10dc_u32.to_le_bytes());
        put(&mut image, 728, 1_u32.to_le_bytes());
        assert!(verify(&image, Machine::Arm64Ec));
        assert!(!verify(&image, Machine::X64));
        put(&mut image, 68, 0xa641_u16.to_le_bytes());
        assert!(!verify(&image, Machine::Arm64Ec));
        put(&mut image, 68, 0x8664_u16.to_le_bytes());
        put(&mut image, 724, 0x1200_u32.to_le_bytes());
        assert!(!verify(&image, Machine::Arm64Ec));
        assert!(!verify(&image, Machine::X64));
    }
}
