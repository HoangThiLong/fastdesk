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
    pub fn convert_from_bgra(&mut self, bgra: &[u8], stride: usize) {
        let w = self.width;
        let h = self.height;
        let (y_plane, uv_planes) = self.data.split_at_mut(self.y_len);
        let (u_plane, v_plane) = uv_planes.split_at_mut(self.u_len);
        let half_w = w / 2;

        for row in (0..h).step_by(2) {
            let r0 = &bgra[row * stride..];
            let r1 = &bgra[(row + 1) * stride..];
            let (y0, y1) = y_plane[row * w..(row + 2) * w].split_at_mut(w);
            let u_row = &mut u_plane[(row / 2) * half_w..(row / 2 + 1) * half_w];
            let v_row = &mut v_plane[(row / 2) * half_w..(row / 2 + 1) * half_w];

            for col in (0..w).step_by(2) {
                let c00 = col * 4;
                let c01 = c00 + 4;

                let (b00, g00, r00) = (r0[c00] as i32, r0[c00 + 1] as i32, r0[c00 + 2] as i32);
                let (b01, g01, r01) = (r0[c01] as i32, r0[c01 + 1] as i32, r0[c01 + 2] as i32);
                let (b10, g10, r10) = (r1[c00] as i32, r1[c00 + 1] as i32, r1[c00 + 2] as i32);
                let (b11, g11, r11) = (r1[c01] as i32, r1[c01 + 1] as i32, r1[c01 + 2] as i32);

                y0[col] = (((66 * r00 + 129 * g00 + 25 * b00 + 128) >> 8) + 16).clamp(0, 255) as u8;
                y0[col + 1] =
                    (((66 * r01 + 129 * g01 + 25 * b01 + 128) >> 8) + 16).clamp(0, 255) as u8;
                y1[col] = (((66 * r10 + 129 * g10 + 25 * b10 + 128) >> 8) + 16).clamp(0, 255) as u8;
                y1[col + 1] =
                    (((66 * r11 + 129 * g11 + 25 * b11 + 128) >> 8) + 16).clamp(0, 255) as u8;

                let r_avg = (r00 + r01 + r10 + r11) >> 2;
                let g_avg = (g00 + g01 + g10 + g11) >> 2;
                let b_avg = (b00 + b01 + b10 + b11) >> 2;

                let uv_idx = col / 2;
                u_row[uv_idx] = (((-38 * r_avg - 74 * g_avg + 112 * b_avg + 128) >> 8) + 128)
                    .clamp(0, 255) as u8;
                v_row[uv_idx] = (((112 * r_avg - 94 * g_avg - 18 * b_avg + 128) >> 8) + 128)
                    .clamp(0, 255) as u8;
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

    for row in 0..h {
        let y_row = &y_plane[row * y_stride..];
        let u_row = &u_plane[(row / 2) * u_stride..];
        let v_row = &v_plane[(row / 2) * v_stride..];
        let out_row = &mut rgba_out[row * w * 4..(row + 1) * w * 4];

        for col in 0..w {
            let c = y_row[col] as i32 - 16;
            let d = u_row[col / 2] as i32 - 128;
            let e = v_row[col / 2] as i32 - 128;

            let c298 = 298 * c;
            let r = ((c298 + 409 * e + 128) >> 8).clamp(0, 255) as u8;
            let g = ((c298 - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
            let b = ((c298 + 516 * d + 128) >> 8).clamp(0, 255) as u8;

            let off = col * 4;
            out_row[off] = r;
            out_row[off + 1] = g;
            out_row[off + 2] = b;
            out_row[off + 3] = 255;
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
