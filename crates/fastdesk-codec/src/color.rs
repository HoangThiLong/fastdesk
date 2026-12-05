use openh264::formats::YUVSource;

/// Reusable I420 (YUV420p) buffer for zero-allocation BGRA-to-I420 conversion.
pub struct BgraToI420Buffer {
    width: usize,
    height: usize,
    y_len: usize,
    u_len: usize,
    data: Vec<u8>,
}

impl BgraToI420Buffer {
    /// Allocates a buffer sized for `width x height` I420 planes.
    /// Requires even `width` and `height`.
    pub fn new(width: usize, height: usize) -> Self {
        let y_len = width * height;
        let uv_len = (width / 2) * (height / 2);
        Self {
            width,
            height,
            y_len,
            u_len: uv_len,
            data: vec![0u8; y_len + uv_len * 2],
        }
    }

    /// Converts tightly packed or strided BGRA8 into internal I420 planes using integer BT.601.
    /// Slice-bounded `chunks_exact` loops allow LLVM to auto-vectorize 1080p60 rows without bounds checks.
    pub fn convert_from_bgra(&mut self, bgra: &[u8], stride: usize) {
        let w = self.width;
        let h = self.height;
        let row_bytes = w * 4;
        let (y_plane, uv_planes) = self.data.split_at_mut(self.y_len);
        let (u_plane, v_plane) = uv_planes.split_at_mut(self.u_len);
        let half_w = w / 2;

        for row in (0..h).step_by(2) {
            let r0 = &bgra[row * stride..row * stride + row_bytes];
            let r1 = &bgra[(row + 1) * stride..(row + 1) * stride + row_bytes];
            let (y0, y1) = y_plane[row * w..(row + 2) * w].split_at_mut(w);
            let u_row = &mut u_plane[(row / 2) * half_w..(row / 2 + 1) * half_w];
            let v_row = &mut v_plane[(row / 2) * half_w..(row / 2 + 1) * half_w];

            for (((((p0, p1), y0_pair), y1_pair), u_dst), v_dst) in r0
                .chunks_exact(8)
                .zip(r1.chunks_exact(8))
                .zip(y0.chunks_exact_mut(2))
                .zip(y1.chunks_exact_mut(2))
                .zip(u_row.iter_mut())
                .zip(v_row.iter_mut())
            {
                let (b00, g00, r00) = (p0[0] as i32, p0[1] as i32, p0[2] as i32);
                let (b01, g01, r01) = (p0[4] as i32, p0[5] as i32, p0[6] as i32);
                let (b10, g10, r10) = (p1[0] as i32, p1[1] as i32, p1[2] as i32);
                let (b11, g11, r11) = (p1[4] as i32, p1[5] as i32, p1[6] as i32);

                y0_pair[0] =
                    (((66 * r00 + 129 * g00 + 25 * b00 + 128) >> 8) + 16).clamp(0, 255) as u8;
                y0_pair[1] =
                    (((66 * r01 + 129 * g01 + 25 * b01 + 128) >> 8) + 16).clamp(0, 255) as u8;
                y1_pair[0] =
                    (((66 * r10 + 129 * g10 + 25 * b10 + 128) >> 8) + 16).clamp(0, 255) as u8;
                y1_pair[1] =
                    (((66 * r11 + 129 * g11 + 25 * b11 + 128) >> 8) + 16).clamp(0, 255) as u8;

                let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
                let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
                let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;

                *u_dst = (((-38 * r_avg - 74 * g_avg + 112 * b_avg + 128) >> 8) + 128).clamp(0, 255)
                    as u8;
                *v_dst = (((112 * r_avg - 94 * g_avg - 18 * b_avg + 128) >> 8) + 128).clamp(0, 255)
                    as u8;
            }
        }
    }
}

impl YUVSource for BgraToI420Buffer {
    fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn strides(&self) -> (usize, usize, usize) {
        (self.width, self.width / 2, self.width / 2)
    }

    fn y(&self) -> &[u8] {
        &self.data[..self.y_len]
    }

    fn u(&self) -> &[u8] {
        &self.data[self.y_len..self.y_len + self.u_len]
    }

    fn v(&self) -> &[u8] {
        &self.data[self.y_len + self.u_len..]
    }
}

/// Converts I420 (YUV420p) planes with arbitrary strides into a pre-allocated RGBA8888 buffer.
pub fn i420_to_rgba(yuv: &impl YUVSource, rgba_out: &mut Vec<u8>) {
    let (w, h) = yuv.dimensions();
    let (y_stride, u_stride, v_stride) = yuv.strides();
    let y_plane = yuv.y();
    let u_plane = yuv.u();
    let v_plane = yuv.v();

    let needed = w * h * 4;
    if rgba_out.len() != needed {
        rgba_out.resize(needed, 255);
    }

    let half_w = w / 2;
    for row in 0..h {
        let y_row = &y_plane[row * y_stride..row * y_stride + w];
        let u_row = &u_plane[(row / 2) * u_stride..(row / 2) * u_stride + half_w];
        let v_row = &v_plane[(row / 2) * v_stride..(row / 2) * v_stride + half_w];
        let out_row = &mut rgba_out[row * w * 4..(row + 1) * w * 4];

        for (((y_pair, &u_val), &v_val), dst_pair) in y_row
            .chunks_exact(2)
            .zip(u_row.iter())
            .zip(v_row.iter())
            .zip(out_row.chunks_exact_mut(8))
        {
            let d = u_val as i32 - 128;
            let e = v_val as i32 - 128;
            let cr = 409 * e + 128;
            let cg = -100 * d - 208 * e + 128;
            let cb = 516 * d + 128;

            let c0 = (y_pair[0] as i32 - 16) * 298;
            dst_pair[0] = ((c0 + cr) >> 8).clamp(0, 255) as u8;
            dst_pair[1] = ((c0 + cg) >> 8).clamp(0, 255) as u8;
            dst_pair[2] = ((c0 + cb) >> 8).clamp(0, 255) as u8;
            dst_pair[3] = 255;

            let c1 = (y_pair[1] as i32 - 16) * 298;
            dst_pair[4] = ((c1 + cr) >> 8).clamp(0, 255) as u8;
            dst_pair[5] = ((c1 + cg) >> 8).clamp(0, 255) as u8;
            dst_pair[6] = ((c1 + cb) >> 8).clamp(0, 255) as u8;
            dst_pair[7] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_white_bgra_to_i420() {
        let mut buf = BgraToI420Buffer::new(4, 4);
        let bgra = vec![255u8; 4 * 4 * 4];
        buf.convert_from_bgra(&bgra, 16);
        assert_eq!(buf.dimensions(), (4, 4));
        assert!(buf.y().iter().all(|&v| (234..=236).contains(&v)));
        assert!(buf.u().iter().all(|&v| (127..=129).contains(&v)));
        assert!(buf.v().iter().all(|&v| (127..=129).contains(&v)));
    }
}
