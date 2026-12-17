/// The wire carries a point within a pixel, normally its centre.
pub fn pixel(fraction: f32, extent: u32) -> i32 {
    ((fraction.clamp(0.0, 1.0) * extent as f32) as i32).min(extent as i32 - 1)
}

/// Accumulate native movement within one capture. A zero pair is the
/// capture boundary, while a single idle axis keeps its fraction.
pub fn relative(remainder: &mut (f32, f32), dx: f32, dy: f32) -> (i32, i32) {
    if dx == 0.0 && dy == 0.0 {
        *remainder = (0.0, 0.0);
        return (0, 0);
    }
    let (x, y) = (remainder.0 + dx, remainder.1 + dy);
    *remainder = (x.fract(), y.fract());
    (x as i32, y as i32)
}

/// Windows maps a code to floor(code * extent / 65536). Use the middle of
/// the codes for this pixel, including on monitors left or above the primary.
pub fn absolute(pixel: i32, origin: i32, extent: i32) -> i32 {
    let size = i64::from(extent.max(1));
    let offset = (i64::from(pixel) - i64::from(origin)).clamp(0, size - 1);
    let start = |p: i64| (p * 65536 + size - 1) / size;
    ((start(offset) + start(offset + 1)) / 2).min(65535) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_representable_pixel_round_trips() {
        for size in [
            1, 2, 3, 1080, 1198, 1920, 2232, 4480, 7680, 32769, 65535, 65536,
        ] {
            for offset in 0..size {
                let code = absolute(offset - 2560, -2560, size);
                assert!((0..65536).contains(&code));
                assert_eq!(i64::from(code) * i64::from(size) / 65536, i64::from(offset));
            }
        }
    }

    #[test]
    fn clamps_to_cell_centres_even_during_a_display_change() {
        assert_eq!(absolute(i32::MIN, 300, 4), 8192);
        assert_eq!(absolute(i32::MAX, -300, 4), 57344);
        assert_eq!(absolute(-1, -1, 1), 32768);
        assert_eq!(absolute(42, -7, 0), 32768);
        assert_eq!(absolute(i32::MAX, i32::MIN, i32::MAX), 65535);
    }
}
