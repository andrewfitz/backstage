use std::ptr::NonNull;

fn frame_pointer<T, E>(status: Result<(), E>, raw: *mut T) -> Result<Option<NonNull<T>>, E> {
    status.map(|()| NonNull::new(raw))
}

/// Dequeue one frame from a WinRT WGC pool. An empty pool is a successful
/// null out pointer at the ABI. The generated WinRT projection converts that
/// to an empty error with code S_OK. The ABI leaves real errors available.
#[cfg(all(windows, feature = "wgc"))]
pub fn try_get_next_frame(
    pool: &windows::Graphics::Capture::Direct3D11CaptureFramePool,
) -> windows::core::Result<Option<windows::Graphics::Capture::Direct3D11CaptureFrame>> {
    use windows::Graphics::Capture::Direct3D11CaptureFrame;
    use windows::core::Interface;

    let mut raw = std::ptr::null_mut();
    let status = unsafe { (pool.vtable().TryGetNextFrame)(pool.as_raw(), &mut raw) };
    // With a successful HRESULT, a non-null out pointer owns one reference
    // to the returned frame. from_raw takes over that reference.
    Ok(frame_pointer(status.ok(), raw)?
        .map(|frame| unsafe { Direct3D11CaptureFrame::from_raw(frame.as_ptr()) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_successful_empty_dequeue_from_real_failure() {
        let null = std::ptr::null_mut::<u8>();
        assert_eq!(frame_pointer::<_, i32>(Ok(()), null), Ok(None));
        for hresult in [0x8000_4003u32, 0x8000_4005, 0x887a_0026] {
            assert_eq!(frame_pointer(Err(hresult), null), Err(hresult));
        }
    }

    #[test]
    fn preserves_the_exact_frame_pointer_from_success() {
        let mut frame = 1u8;
        let pointer = NonNull::from(&mut frame);
        assert_eq!(
            frame_pointer::<_, i32>(Ok(()), pointer.as_ptr()),
            Ok(Some(pointer))
        );
    }
}
