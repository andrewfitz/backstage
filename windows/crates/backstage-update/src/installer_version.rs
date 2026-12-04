//! Read the outer launcher's signed VERSIONINFO bytes from the same PE image
//! that the verifier will stage.

use object::endian::LittleEndian;
use object::pe::{IMAGE_DIRECTORY_ENTRY_RESOURCE, RT_VERSION};
use object::read::pe::{PeFile64, ResourceDirectory, ResourceDirectoryTable};

use crate::Result;

pub fn require(bytes: &[u8], expected: [u16; 3]) -> Result<()> {
    let pe = PeFile64::parse(bytes)?;
    let sections = pe.section_table();
    let resource = pe
        .data_directory(IMAGE_DIRECTORY_ENTRY_RESOURCE)
        .ok_or("installer is missing its VERSIONINFO resource")?;
    let directory_data = resource.data(bytes, &sections)?;
    let directory = ResourceDirectory::new(directory_data);
    let root = directory.root()?;
    let mut types = root
        .entries
        .iter()
        .filter(|entry| entry.name_or_id().id() == Some(RT_VERSION));
    let version_type = types
        .next()
        .ok_or("installer is missing its VERSIONINFO resource")?;
    if types.next().is_some() {
        return Err("installer has duplicate VERSIONINFO resources".into());
    }

    let names = version_type
        .data(directory)?
        .table()
        .ok_or("installer has malformed VERSIONINFO resources")?;
    let name = single_entry(&names)?;
    if name.name_or_id().id() != Some(1) {
        return Err("installer VERSIONINFO resource must use ID 1".into());
    }
    let languages = name
        .data(directory)?
        .table()
        .ok_or("installer has malformed VERSIONINFO languages")?;
    let language = single_entry(&languages)?;
    if language.name_or_id().id().is_none() {
        return Err("installer VERSIONINFO language must use a numeric ID".into());
    }
    let data = language
        .data(directory)?
        .data()
        .ok_or("installer is missing its VERSIONINFO data")?;
    let rva = data.offset_to_data.get(LittleEndian);
    let size = data.size.get(LittleEndian) as usize;
    let offset =
        rva.checked_sub(resource.virtual_address.get(LittleEndian))
            .ok_or("installer VERSIONINFO is outside the resource directory")? as usize;
    let payload = directory_data
        .get(offset..)
        .and_then(|tail| tail.get(..size))
        .ok_or("installer VERSIONINFO is outside the resource directory")?;

    let (file, product) = fixed_versions(payload).ok_or("installer has malformed VERSIONINFO")?;
    let [major, minor, patch] = expected;
    if file != [major, minor, patch, 0] || product != file {
        return Err("installer VERSIONINFO version does not match the signed manifest".into());
    }
    Ok(())
}

fn single_entry<'a>(
    table: &ResourceDirectoryTable<'a>,
) -> Result<&'a object::pe::ImageResourceDirectoryEntry> {
    let [entry] = table.entries else {
        return Err("installer must have exactly one VERSIONINFO ID and language".into());
    };
    Ok(entry)
}

fn fixed_versions(data: &[u8]) -> Option<([u16; 4], [u16; 4])> {
    let word = |offset| {
        Some(u16::from_le_bytes(
            data.get(offset..offset + 2)?.try_into().ok()?,
        ))
    };
    let dword = |offset| {
        Some(u32::from_le_bytes(
            data.get(offset..offset + 4)?.try_into().ok()?,
        ))
    };
    // VS_VERSION_INFO contains three WORDs, a NUL-terminated UTF-16 key,
    // then padding to a DWORD boundary before its 52-byte VS_FIXEDFILEINFO.
    let key_valid = "VS_VERSION_INFO"
        .encode_utf16()
        .chain(Some(0))
        .enumerate()
        .all(|(index, unit)| word(6 + index * 2) == Some(unit));
    if !key_valid
        || usize::from(word(0)?) != data.len()
        || data.len() < 92
        || word(2)? != 52
        || word(4)? != 0
        || dword(40)? != 0xFEEF04BD
        || dword(44)? != 0x00010000
    {
        return None;
    }
    let version = |offset| {
        Some([
            word(offset + 2)?,
            word(offset)?,
            word(offset + 6)?,
            word(offset + 4)?,
        ])
    };
    Some((version(48)?, version(56)?))
}
