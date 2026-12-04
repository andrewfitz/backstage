//! Test-only adapter for the E5 fixture, linked only into the cloaked proof runner.

#[cfg(windows)]
mod native;

#[cfg(any(windows, test))]
fn samples(rgb: &[u8], width: usize, height: usize) -> Option<[u8; 48]> {
    if !(4..=2048).contains(&width)
        || !(4..=2048).contains(&height)
        || rgb.len() != width * height * 3
    {
        return None;
    }
    let mut result = [0; 48];
    for y in 0..4 {
        for x in 0..4 {
            let row = (2 * y + 1) * height / 8;
            let column = (2 * x + 1) * width / 8;
            let pixel = 3 * (row * width + column);
            let output = 3 * (y * 4 + x);
            result[output..output + 3].copy_from_slice(&rgb[pixel..pixel + 3]);
        }
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::samples;

    #[test]
    fn samples_physical_tile_centers_and_rejects_bad_geometry() {
        let pixels: Vec<_> = (0..8 * 8).flat_map(|value| [value as u8, 31, 63]).collect();
        let rgb = samples(&pixels, 8, 8).unwrap();
        assert_eq!(rgb[0..3], [9, 31, 63]);
        assert_eq!(rgb[45..48], [63, 31, 63]);
        assert_eq!(samples(&pixels, 3, 8), None);
        assert_eq!(samples(&pixels, 8, 7), None);
        assert_eq!(samples(&[], usize::MAX, 8), None);
    }
}
