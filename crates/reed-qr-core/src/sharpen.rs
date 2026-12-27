const RADIUS: usize = 4;
const MIN_DIFFERENCE: i32 = 6;
const GAIN: i32 = 4;
const WINDOW: u32 = (2 * RADIUS as u32 + 1) * (2 * RADIUS as u32 + 1);

/// Raises local contrast so that modules that blur into each other separate again.
///
/// Every pixel moves away from the average of the 9×9 pixels around it by `GAIN`
/// times its distance, unless that is very small. A border of `RADIUS` pixels is copied. Returns `None` for images that
/// have only a border.
pub(crate) fn sharpen(pixels: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    let size = 2 * RADIUS + 1;
    if width < size || height < size {
        return None;
    }
    let mut output = pixels.to_vec();
    // Sums of the pixels above and below, one per column.
    let mut columns = vec![0u16; width];
    for line in pixels.chunks_exact(width).take(size - 1) {
        for (sum, &pixel) in columns.iter_mut().zip(line) {
            *sum += u16::from(pixel);
        }
    }
    let mut sums = vec![0u16; width - size + 1];
    for row in RADIUS..height - RADIUS {
        let line = |row: usize| &pixels[row * width..][..width];
        for (sum, &pixel) in columns.iter_mut().zip(line(row + RADIUS)) {
            *sum += u16::from(pixel);
        }
        sums.fill(0);
        for shift in 0..size {
            for (sum, &column) in sums.iter_mut().zip(&columns[shift..]) {
                *sum += column;
            }
        }
        let range = row * width + RADIUS..(row + 1) * width - RADIUS;
        for ((out, &pixel), &sum) in output[range.clone()]
            .iter_mut()
            .zip(&pixels[range])
            .zip(&sums)
        {
            // An exact division in fixed point.
            let average = (u32::from(sum) * ((1 << 24) / WINDOW + 1)) >> 24;
            let difference = i32::from(pixel) - average as i32;
            // Amplifying the faint noise of plain areas would only cost time.
            let boost = if difference.abs() > MIN_DIFFERENCE {
                GAIN * difference
            } else {
                0
            };
            *out = (i32::from(pixel) + boost).clamp(0, 255) as u8;
        }
        for (sum, &pixel) in columns.iter_mut().zip(line(row - RADIUS)) {
            *sum -= u16::from(pixel);
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_matches_a_direct_calculation() {
        for (width, height) in [(9, 9), (10, 23), (67, 12)] {
            let mut state = 1u32;
            let pixels: Vec<u8> = (0..width * height)
                .map(|_| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (state >> 24) as u8
                })
                .collect();
            let output = sharpen(&pixels, width, height).unwrap();
            for (index, &actual) in output.iter().enumerate() {
                let (x, y) = (index % width, index / width);
                let inside =
                    (RADIUS..width - RADIUS).contains(&x) && (RADIUS..height - RADIUS).contains(&y);
                let pixel = i32::from(pixels[index]);
                let expected = if inside {
                    let sum: i32 = (y - RADIUS..=y + RADIUS)
                        .flat_map(|y| &pixels[y * width + x - RADIUS..=y * width + x + RADIUS])
                        .map(|&pixel| i32::from(pixel))
                        .sum();
                    let difference = pixel - sum / WINDOW as i32;
                    let boost = if difference.abs() > MIN_DIFFERENCE {
                        GAIN * difference
                    } else {
                        0
                    };
                    (pixel + boost).clamp(0, 255) as u8
                } else {
                    pixels[index]
                };
                assert_eq!(actual, expected, "{width}x{height} at {x}, {y}");
            }
        }
        assert!(sharpen(&[0; 8 * 40], 8, 40).is_none());
    }
}
