/// Copies mapped BGRA8 rows with arbitrary `src_stride` into a tightly packed `dst` buffer.
pub fn copy_bgra_rows(src: &[u8], src_stride: usize, width: usize, height: usize, dst: &mut [u8]) {
    let row_bytes = width * 4;
    debug_assert!(dst.len() >= row_bytes * height);
    if src_stride == row_bytes {
        let total = row_bytes * height;
        dst[..total].copy_from_slice(&src[..total]);
        return;
    }

    for y in 0..height {
        let src_off = y * src_stride;
        let dst_off = y * row_bytes;
        dst[dst_off..dst_off + row_bytes].copy_from_slice(&src[src_off..src_off + row_bytes]);
    }
}

/// CPU fallback nearest-neighbor BGRA8 downscaler when D3D11 VideoProcessor is unavailable.
pub fn downscale_bgra_nearest(
    src: &[u8],
    src_stride: usize,
    src_w: usize,
    src_h: usize,
    dst: &mut [u8],
    dst_w: usize,
    dst_h: usize,
) {
    if src_w == dst_w && src_h == dst_h {
        copy_bgra_rows(src, src_stride, dst_w, dst_h, dst);
        return;
    }

    let dst_row_bytes = dst_w * 4;
    debug_assert!(dst.len() >= dst_row_bytes * dst_h);

    for dy in 0..dst_h {
        let sy = (dy * src_h) / dst_h;
        let src_row = &src[sy * src_stride..];
        let dst_row = &mut dst[dy * dst_row_bytes..(dy + 1) * dst_row_bytes];

        for dx in 0..dst_w {
            let sx = (dx * src_w) / dst_w;
            let s_off = sx * 4;
            let d_off = dx * 4;
            dst_row[d_off..d_off + 4].copy_from_slice(&src_row[s_off..s_off + 4]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_bgra_respects_stride() {
        let width = 2;
        let height = 2;
        let src_stride = 12; // 8 bytes pixel + 4 bytes padding
        let mut src = vec![0u8; src_stride * height];
        src[0..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        src[12..20].copy_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16]);

        let mut dst = vec![0u8; width * height * 4];
        copy_bgra_rows(&src, src_stride, width, height, &mut dst);
        assert_eq!(
            dst,
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]
        );
    }

    #[test]
    fn downscale_halves_dimensions() {
        let src_w = 4;
        let src_h = 4;
        let src = vec![42u8; src_w * src_h * 4];
        let mut dst = vec![0u8; 2 * 2 * 4];
        downscale_bgra_nearest(&src, src_w * 4, src_w, src_h, &mut dst, 2, 2);
        assert!(dst.iter().all(|&b| b == 42));
    }
}
