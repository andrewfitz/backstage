//! Standard Win32 VERSIONINFO and .res framing for the native MSVC launcher.
//! Encoding this directly lets the same Cargo build work with link.exe and lld-link.

const LANGUAGE: u16 = 0x0409;
const CODEPAGE: u16 = 1200;

pub fn res(version: &str) -> Vec<u8> {
    let parts: Vec<u16> = version
        .split('.')
        .map(|component| component.parse().expect("numeric launcher version"))
        .collect();
    let [major, minor, patch] = parts.as_slice() else {
        panic!("launcher version must have three numeric components");
    };
    let high = (u32::from(*major) << 16) | u32::from(*minor);
    let low = u32::from(*patch) << 16;
    let version_string = format!("{version}.0");
    let string_table = block(
        &format!("{LANGUAGE:04X}{CODEPAGE:04X}"),
        true,
        &[],
        &[
            block("FileVersion", true, &wide(&version_string), &[]),
            block("ProductVersion", true, &wide(&version_string), &[]),
        ],
    );
    let fixed: Vec<u8> = [
        0xFEEF04BD_u32, // VS_FIXEDFILEINFO signature
        0x00010000,     // structure version 1.0
        high,
        low,
        high,
        low, // file and product versions
        0x3F,
        0, // recognized file flags, no flags set
        0x00040004,
        1, // VOS_NT_WINDOWS32, VFT_APP
        0,
        0,
        0, // subtype and file date
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    let translation = [LANGUAGE.to_le_bytes(), CODEPAGE.to_le_bytes()].concat();
    let data = block(
        "VS_VERSION_INFO",
        false,
        &fixed,
        &[
            block("StringFileInfo", true, &[], &[string_table]),
            block(
                "VarFileInfo",
                true,
                &[],
                &[block("Translation", false, &translation, &[])],
            ),
        ],
    );

    let mut file = res_header(0, 0, 0, 0);
    file.extend(res_header(data.len() as u32, 16, 1, LANGUAGE));
    file.extend(data);
    align(&mut file);
    file
}

fn res_header(size: u32, kind: u16, id: u16, language: u16) -> Vec<u8> {
    let mut header = [size.to_le_bytes(), 32_u32.to_le_bytes()].concat();
    for word in [u16::MAX, kind, u16::MAX, id] {
        header.extend(word.to_le_bytes());
    }
    header.extend(0_u32.to_le_bytes()); // data version
    header.extend(0_u16.to_le_bytes()); // memory flags
    header.extend(language.to_le_bytes());
    header.extend([0; 8]); // version and characteristics
    header
}

fn block(key: &str, text: bool, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let value_length = if text { value.len() / 2 } else { value.len() };
    let mut bytes = vec![0, 0]; // block size, filled after writing
    bytes.extend(u16::try_from(value_length).unwrap().to_le_bytes());
    bytes.extend(u16::from(text).to_le_bytes());
    bytes.extend(wide(key));
    align(&mut bytes);
    bytes.extend(value);
    for child in children {
        align(&mut bytes);
        bytes.extend(child);
    }
    let size = u16::try_from(bytes.len()).unwrap();
    bytes[..2].copy_from_slice(&size.to_le_bytes());
    bytes
}

fn wide(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn align(bytes: &mut Vec<u8>) {
    bytes.resize(bytes.len().next_multiple_of(4), 0);
}
