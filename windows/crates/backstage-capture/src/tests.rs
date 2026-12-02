use super::*;
use std::io::Cursor;

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Monitor {
    Monitor {
        left,
        top,
        right,
        bottom,
    }
}

fn fill(bounds: Monitor, color: [u8; 4]) -> Surface {
    let (width, height) = size(bounds);
    Surface {
        bounds,
        bgra: color.repeat((width * height) as usize),
    }
}

fn decode(shot: &EncodedScreenshot) -> Vec<u8> {
    let mut reader = png::Decoder::new(Cursor::new(&shot.bytes))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((info.width, info.height), (shot.width, shot.height));
    assert_eq!(info.color_type, png::ColorType::Rgb);
    pixels
}

#[test]
fn clipped_premultiplied_layers_preserve_z_order_and_neutral_grey() {
    let mut canvas = Canvas::new(rect(-4, -2, 0, -1), 1.0).unwrap();
    canvas.draw(&fill(rect(-5, -2, -2, -1), [0, 0, 255, 255]));
    canvas.draw(&fill(rect(-3, -2, -1, -1), [128, 0, 0, 128]));
    canvas.draw(&fill(rect(-4, -3, 0, -2), [0, 255, 0, 255]));
    let shot = canvas.encode(ImageFormat::Png).unwrap();
    assert_eq!(shot.origin, (-4, -2));
    assert_eq!(shot.scale, 1.0);
    assert_eq!(
        decode(&shot),
        [255, 0, 0, 127, 0, 128, 64, 64, 192, 128, 128, 128]
    );
}

#[test]
fn raster_scale_maps_pixels_back_to_physical_coordinates() {
    let bounds = rect(-600, -100, -596, -99);
    let marker = fill(rect(-598, -100, -597, -99), [0, 255, 0, 255]);

    for (scale, expected_width, expected_marker_pixel) in [(1.0, 4, 2), (1.5, 6, 3), (2.0, 8, 4)] {
        let mut canvas = Canvas::new(bounds, scale).unwrap();
        canvas.draw(&marker);
        let shot = canvas.encode(ImageFormat::Png).unwrap();
        assert_eq!(shot.width, expected_width);
        assert_eq!(
            shot.origin.0 as f64 + expected_marker_pixel as f64 / shot.scale,
            -598.0
        );
        let pixels = decode(&shot);
        let first_marker = pixels
            .as_chunks::<3>()
            .0
            .iter()
            .position(|color| *color == [0, 255, 0])
            .unwrap();
        assert_eq!(first_marker, expected_marker_pixel);
    }
}

#[test]
fn invalid_dimensions_and_scale_fail_before_allocation() {
    for scale in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e300] {
        assert!(Canvas::new(rect(0, 0, 1, 1), scale).is_err());
    }
    assert!(Canvas::new(rect(10, 10, 1, 1), 1.0).is_err());
    assert!(Canvas::new(rect(i32::MIN, 0, i32::MAX, 1), 1.0).is_err());
}

#[test]
fn default_source_stays_unavailable_before_e6() {
    let result = capture(
        rect(0, 0, 1, 1),
        &[],
        1.0,
        CaptureSource::default(),
        &|_| panic!("an unqualified source must not check or capture windows"),
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "capture unavailable: no source has been qualified by E6"
    );
}

#[cfg(windows)]
#[test]
fn out_of_scope_window_is_rejected_before_native_setup() {
    let bounds = rect(-600, -100, -596, -99);
    let window = Window {
        hwnd: 0,
        pid: 0,
        birth: 0,
        title: String::new(),
        bounds,
        visible: true,
        minimized: false,
    };
    let result = capture(
        bounds,
        &[window],
        1.0,
        CaptureSource::WindowsGraphicsCapture,
        &|_| false,
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "capture unavailable: window is outside the requesting session"
    );
}

#[test]
fn jpeg_preserves_dimensions_metadata_and_composited_colours() {
    let mut canvas = Canvas::new(rect(-40, 80, -24, 88), 2.0).unwrap();
    canvas.draw(&fill(rect(-40, 80, -32, 88), [10, 80, 220, 255]));
    let shot = canvas.encode(ImageFormat::Jpeg).unwrap();
    let decoded = image::load_from_memory_with_format(&shot.bytes, image::ImageFormat::Jpeg)
        .unwrap()
        .into_rgb8();

    assert_eq!(decoded.dimensions(), (32, 16));
    assert_eq!(decoded.dimensions(), (shot.width, shot.height));
    assert_eq!((shot.origin, shot.scale), ((-40, 80), 2.0));
    for (sample, expected) in [
        (decoded.get_pixel(4, 4), [220, 80, 10]),
        (decoded.get_pixel(28, 4), [GREY; 3]),
    ] {
        assert!(
            sample
                .0
                .into_iter()
                .zip(expected)
                .all(|(a, b)| a.abs_diff(b) <= 4),
            "decoded JPEG pixel {:?} differs from {expected:?}",
            sample.0
        );
    }
}
