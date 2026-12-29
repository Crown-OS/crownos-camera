use crownos_camera_frame::{MemoryFrame, PixelFormat};

#[test]
fn padded_rows_exclude_alignment_bytes_and_the_next_frame() {
    let frame = MemoryFrame {
        bytes: &[1, 2, 3, 4, 90, 91, 5, 6, 7, 8, 92, 93, 9, 10, 11, 12],
        width: 1,
        height: 2,
        stride: 6,
        format: PixelFormat::Bgra,
    };
    let mut rows = frame.rows();
    assert_eq!(rows.next(), Some(&[1, 2, 3, 4][..]));
    assert_eq!(rows.next(), Some(&[5, 6, 7, 8][..]));
    assert_eq!(rows.next(), None);
}

#[test]
fn drm_argb_and_abgr_keep_the_correct_byte_order() {
    for (code, memory) in [
        (*b"AR24", PixelFormat::Bgra),
        (*b"AB24", PixelFormat::Rgba),
        (*b"XR24", PixelFormat::Bgrx),
        (*b"XB24", PixelFormat::Rgbx),
    ] {
        assert_eq!(
            PixelFormat::from_drm_fourcc(u32::from_le_bytes(code)),
            Some(memory)
        );
        assert_eq!(memory.drm_fourcc().to_le_bytes(), code);
    }
    assert_eq!(
        PixelFormat::from_drm_fourcc(u32::from_le_bytes(*b"NV12")),
        None
    );
}
