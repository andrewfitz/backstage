//! A minimal PE32+ image with the same resource layout as the launcher.
//! This is a format fixture with no executable code.
pub fn installer(machine: u16, version: [u16; 3]) -> Vec<u8> {
    const PE: usize = 64;
    const OPTIONAL: usize = PE + 24;
    const SECTION: usize = OPTIONAL + 240;
    const RESOURCE: usize = 512;
    const RESOURCE_RVA: u32 = 4096;
    let mut image = vec![0; 1024];
    image[..2].copy_from_slice(b"MZ");

    let word = |image: &mut [u8], offset, value: u16| {
        image[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    };
    let dword = |image: &mut [u8], offset, value: u32| {
        image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    };
    dword(&mut image, 0x3c, PE as u32);
    image[PE..PE + 4].copy_from_slice(b"PE\0\0");
    word(&mut image, PE + 4, machine);
    word(&mut image, PE + 6, 1); // one section
    word(&mut image, PE + 20, 240); // complete optional header and data directories
    word(&mut image, PE + 22, 2);
    word(&mut image, OPTIONAL, 0x020b);
    dword(&mut image, OPTIONAL + 108, 16); // number of data directories
    dword(&mut image, OPTIONAL + 128, RESOURCE_RVA);
    dword(&mut image, OPTIONAL + 132, 180);

    image[SECTION..SECTION + 5].copy_from_slice(b".rsrc");
    dword(&mut image, SECTION + 8, 180);
    dword(&mut image, SECTION + 12, RESOURCE_RVA);
    dword(&mut image, SECTION + 16, RESOURCE as u32);
    dword(&mut image, SECTION + 20, RESOURCE as u32);

    // Resource type -> resource ID -> language -> data entry.
    for (offset, id, target) in [(0, 16, 0x8000_0018), (24, 1, 0x8000_0030), (48, 0x0409, 72)] {
        word(&mut image, RESOURCE + offset + 14, 1);
        dword(&mut image, RESOURCE + offset + 16, id);
        dword(&mut image, RESOURCE + offset + 20, target);
    }
    dword(&mut image, RESOURCE + 72, RESOURCE_RVA + 88);
    dword(&mut image, RESOURCE + 76, 92);

    let info = RESOURCE + 88;
    word(&mut image, info, 92);
    word(&mut image, info + 2, 52);
    for (index, unit) in "VS_VERSION_INFO".encode_utf16().enumerate() {
        word(&mut image, info + 6 + index * 2, unit);
    }
    dword(&mut image, info + 40, 0xFEEF04BD);
    dword(&mut image, info + 44, 0x00010000);
    let [major, minor, patch] = version.map(u32::from);
    for offset in [info + 48, info + 56] {
        dword(&mut image, offset, (major << 16) | minor);
        dword(&mut image, offset + 4, patch << 16);
    }
    image
}
