//! Compose screenshots from fresh, session-owned window surfaces.

use backstage_launch::{Monitor, Window};
use std::fmt;

#[cfg(windows)]
mod native;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureSource {
    /// Production default until E6 qualifies a source.
    #[default]
    Unavailable,
    /// Experimental per-window route. E6 must qualify it with dynamic overlap
    /// and foreign descendants. HWND snapshots cannot attest to frame provenance.
    WindowsGraphicsCapture,
}

#[derive(Debug)]
pub struct CaptureError(String);

impl CaptureError {
    fn reason(detail: impl Into<String>) -> Self {
        Self(detail.into())
    }
}

impl fmt::Display for CaptureError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "capture unavailable: {}", self.0)
    }
}

impl std::error::Error for CaptureError {}

#[derive(Debug)]
pub struct Screenshot {
    pub png: Vec<u8>,
    pub origin: (i32, i32),
    pub scale: f64,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
}

#[derive(Debug)]
pub struct EncodedScreenshot {
    pub bytes: Vec<u8>,
    pub origin: (i32, i32),
    pub scale: f64,
    pub width: u32,
    pub height: u32,
}

/// Capture scoped windows as a PNG. See [`capture_as`] for the coordinate and ownership contract.
pub fn capture(
    bounds: Monitor,
    windows: &[Window],
    scale: f64,
    source: CaptureSource,
    in_scope: &dyn Fn(&Window) -> bool,
) -> Result<Screenshot, CaptureError> {
    let shot = capture_as(bounds, windows, scale, source, in_scope, ImageFormat::Png)?;
    Ok(Screenshot {
        png: shot.bytes,
        origin: shot.origin,
        scale: shot.scale,
        width: shot.width,
        height: shot.height,
    })
}

/// Capture a physical screen rectangle from scoped windows in bottom-to-top order.
/// The raster scale is independent of Windows DPI. Input coordinates are
/// `origin + image_pixel / scale` in the same per-monitor-aware screen units as
/// the supplied bounds. An intersecting window that fails capture fails the
/// entire request. The callback must validate current session ownership.
pub fn capture_as(
    bounds: Monitor,
    windows: &[Window],
    scale: f64,
    source: CaptureSource,
    in_scope: &dyn Fn(&Window) -> bool,
    format: ImageFormat,
) -> Result<EncodedScreenshot, CaptureError> {
    if source == CaptureSource::Unavailable {
        return Err(CaptureError::reason("no source has been qualified by E6"));
    }
    #[cfg(windows)]
    {
        let mut canvas = Canvas::new(bounds, scale)?;
        let windows: Vec<_> = windows
            .iter()
            .filter(|window| {
                window.visible && !window.minimized && intersect(bounds, window.bounds).is_some()
            })
            .collect();
        for window in &windows {
            require_scope(window, in_scope)?;
        }
        let mut captured = Vec::with_capacity(windows.len());
        if !windows.is_empty() {
            let mut capture = native::Capture::new()?;
            for window in windows {
                let (surface, state) = capture.window(window, in_scope)?;
                canvas.draw(&surface);
                captured.push((window, state));
            }
        }
        let screenshot = canvas.encode(format)?;
        for (window, state) in captured {
            state.verify_for_publication(window, in_scope)?;
        }
        Ok(screenshot)
    }
    #[cfg(not(windows))]
    {
        let _ = (bounds, windows, scale, in_scope, format);
        Err(CaptureError::reason("window capture requires Windows"))
    }
}

#[cfg(windows)]
fn require_scope(window: &Window, in_scope: &dyn Fn(&Window) -> bool) -> Result<(), CaptureError> {
    if !in_scope(window) {
        return Err(CaptureError::reason(
            "window is outside the requesting session",
        ));
    }
    Ok(())
}

#[cfg(any(windows, test))]
const MAX_PIXELS: usize = 64 * 1024 * 1024;
#[cfg(any(windows, test))]
const MAX_SIDE: usize = 16_384;
#[cfg(any(windows, test))]
const GREY: u8 = 128;

#[cfg(any(windows, test))]
fn size(bounds: Monitor) -> (i64, i64) {
    (
        i64::from(bounds.right) - i64::from(bounds.left),
        i64::from(bounds.bottom) - i64::from(bounds.top),
    )
}

#[cfg(any(windows, test))]
fn validate_size(width: usize, height: usize) -> Result<(), CaptureError> {
    if !(1..=MAX_SIDE).contains(&width)
        || !(1..=MAX_SIDE).contains(&height)
        || width * height > MAX_PIXELS
    {
        return Err(CaptureError::reason(
            "image dimensions are outside the supported range",
        ));
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn intersect(first: Monitor, second: Monitor) -> Option<Monitor> {
    let bounds = Monitor {
        left: first.left.max(second.left),
        top: first.top.max(second.top),
        right: first.right.min(second.right),
        bottom: first.bottom.min(second.bottom),
    };
    (bounds.right > bounds.left && bounds.bottom > bounds.top).then_some(bounds)
}

#[cfg(any(windows, test))]
struct Surface {
    bounds: Monitor,
    /// Tightly packed premultiplied BGRA pixels.
    bgra: Vec<u8>,
}

#[cfg(any(windows, test))]
struct Canvas {
    bounds: Monitor,
    scale: f64,
    width: usize,
    height: usize,
    rgb: Vec<u8>,
}

#[cfg(any(windows, test))]
impl Canvas {
    fn new(bounds: Monitor, scale: f64) -> Result<Self, CaptureError> {
        let (width, height) = size(bounds);
        if width <= 0 || height <= 0 || !scale.is_finite() || scale <= 0.0 {
            return Err(CaptureError::reason(
                "bounds and raster scale must be positive",
            ));
        }
        let width = (width as f64 * scale).ceil() as usize;
        let height = (height as f64 * scale).ceil() as usize;
        validate_size(width, height)?;
        Ok(Self {
            bounds,
            width,
            height,
            scale,
            rgb: vec![GREY; width * height * 3],
        })
    }

    fn draw(&mut self, surface: &Surface) {
        let Some(clip) = intersect(self.bounds, surface.bounds) else {
            return;
        };
        let (source_width, _) = size(surface.bounds);
        let x_offset = i64::from(clip.left) - i64::from(self.bounds.left);
        let x_end = i64::from(clip.right) - i64::from(self.bounds.left);
        let y_offset = i64::from(clip.top) - i64::from(self.bounds.top);
        let y_end = i64::from(clip.bottom) - i64::from(self.bounds.top);
        let scaled = |offset| (offset as f64 * self.scale).ceil() as usize;
        for y in scaled(y_offset)..scaled(y_end) {
            let screen_y = (y as f64 / self.scale).floor() as i64 + i64::from(self.bounds.top);
            let source_y = screen_y.clamp(i64::from(clip.top), i64::from(clip.bottom) - 1)
                - i64::from(surface.bounds.top);
            for x in scaled(x_offset)..scaled(x_end) {
                let screen_x = (x as f64 / self.scale).floor() as i64 + i64::from(self.bounds.left);
                let source_x = screen_x.clamp(i64::from(clip.left), i64::from(clip.right) - 1)
                    - i64::from(surface.bounds.left);
                let start = ((source_y * source_width + source_x) as usize) * 4;
                let [blue, green, red, alpha] = surface.bgra[start..start + 4].try_into().unwrap();
                let dest = (y * self.width + x) * 3;
                for (below, above) in self.rgb[dest..dest + 3].iter_mut().zip([red, green, blue]) {
                    let remaining = (u16::from(*below) * u16::from(255 - alpha) + 127) / 255;
                    *below = above.min(alpha).saturating_add(remaining as u8);
                }
            }
        }
    }

    fn encode(self, format: ImageFormat) -> Result<EncodedScreenshot, CaptureError> {
        let width = self.width as u32;
        let height = self.height as u32;
        let mut bytes = Vec::new();
        match format {
            ImageFormat::Png => {
                let mut encoder = png::Encoder::new(&mut bytes, width, height);
                encoder.set_color(png::ColorType::Rgb);
                let encode_error =
                    |error: png::EncodingError| CaptureError::reason(error.to_string());
                let mut writer = encoder.write_header().map_err(encode_error)?;
                writer.write_image_data(&self.rgb).map_err(encode_error)?;
                writer.finish().map_err(encode_error)?;
            }
            ImageFormat::Jpeg => {
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
                    .encode(&self.rgb, width, height, image::ExtendedColorType::Rgb8)
                    .map_err(|error| CaptureError::reason(error.to_string()))?;
            }
        }
        Ok(EncodedScreenshot {
            bytes,
            origin: (self.bounds.left, self.bounds.top),
            scale: self.scale,
            width,
            height,
        })
    }
}

#[cfg(test)]
mod tests;
