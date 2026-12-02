pub const MAX_TEST_CHARACTERS: usize = 200;
pub const MAX_TEST_EDGES: usize = MAX_TEST_CHARACTERS * 2;

pub fn test_character(code: usize) -> Option<char> {
    let byte = u8::try_from(code).ok()?;
    b"asdfjkl".contains(&byte).then(|| char::from(byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_the_e8_test_alphabet() {
        for byte in b"asdfjkl" {
            assert_eq!(test_character(usize::from(*byte)), Some(char::from(*byte)));
        }
        for code in [0x00, 0x41, 0x62, 0xE9, 0xD800, 0x1_0061] {
            assert_eq!(test_character(code), None);
        }
        assert_eq!(MAX_TEST_EDGES, MAX_TEST_CHARACTERS * 2);
    }
}
