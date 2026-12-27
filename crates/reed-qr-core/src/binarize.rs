use rxing::{
    Binarizer, Exceptions, Luma8Source, LuminanceSource,
    common::{BitArray, BitMatrix, HybridBinarizer},
};

const BLOCK: usize = 8;
const MIN_HYBRID_SIZE: usize = BLOCK * 5;
const MIN_CONTRAST: u8 = 24;
const WORD: usize = usize::BITS as usize;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Polarity {
    DarkOnLight,
    LightOnDark,
}

#[derive(Clone, Copy)]
struct Block {
    sum: u16,
    min: u8,
    max: u8,
}

/// Local thresholding with the same output as rxing's `HybridBinarizer`.
///
/// The block statistics are gathered once and shared by both polarities, so a
/// light-on-dark pass needs no inverted copy of the image.
pub(crate) struct LocalBinarizer<'a> {
    pixels: &'a [u8],
    width: usize,
    height: usize,
    columns: usize,
    blocks: Vec<Block>,
}

impl<'a> LocalBinarizer<'a> {
    /// `pixels` must hold exactly `width * height` bytes, both nonzero.
    pub(crate) fn new(pixels: &'a [u8], width: u32, height: u32) -> Self {
        let (width, height) = (width as usize, height as usize);
        let columns = width.div_ceil(BLOCK);
        let blocks = if width >= MIN_HYBRID_SIZE && height >= MIN_HYBRID_SIZE {
            block_statistics(pixels, width, height, columns)
        } else {
            Vec::new()
        };
        Self {
            pixels,
            width,
            height,
            columns,
            blocks,
        }
    }

    pub(crate) fn matrix(&self, polarity: Polarity) -> Result<BitMatrix, Exceptions> {
        let (width, height) = (self.width as u32, self.height as u32);
        if self.blocks.is_empty() {
            // Too small for local blocks; rxing falls back to a global histogram.
            let mut source = Luma8Source::new_with_slice(self.pixels, width, height)?;
            if polarity == Polarity::LightOnDark {
                source.invert();
            }
            return match HybridBinarizer::new(source).get_black_matrix() {
                Ok(matrix) => Ok(matrix.clone()),
                // Without enough contrast there is nothing to detect.
                Err(Exceptions::NotFoundException(_)) => BitMatrix::new(width, height),
                Err(e) => Err(e),
            };
        }
        let thresholds = self.thresholds(polarity);
        let mut matrix = BitMatrix::new(width, height)?;
        match polarity {
            Polarity::DarkOnLight => self.fill(&mut matrix, &thresholds, |p, t| p <= t),
            Polarity::LightOnDark => self.fill(&mut matrix, &thresholds, |p, t| 255 - p <= t),
        }
        Ok(matrix)
    }

    /// One threshold per block, averaged over the surrounding 5×5 blocks.
    fn thresholds(&self, polarity: Polarity) -> Vec<u8> {
        let columns = self.columns;
        let rows = self.blocks.len() / columns;
        let mut points = vec![0u32; self.blocks.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            let (sum, min) = match polarity {
                Polarity::DarkOnLight => (block.sum, block.min),
                Polarity::LightOnDark => (255 * 64 - block.sum, 255 - block.max),
            };
            points[index] = if block.max - block.min > MIN_CONTRAST {
                u32::from(sum) / 64
            } else {
                // A flat block is assumed to be background unless it is darker
                // than the black points already estimated around it.
                let background = u32::from(min) / 2;
                if index >= columns && !index.is_multiple_of(columns) {
                    let neighbors = (points[index - columns]
                        + 2 * points[index - 1]
                        + points[index - columns - 1])
                        / 4;
                    if u32::from(min) < neighbors {
                        neighbors
                    } else {
                        background
                    }
                } else {
                    background
                }
            };
        }

        let mut thresholds = vec![0u8; self.blocks.len()];
        let mut sums = vec![0u32; columns];
        for (row, output) in thresholds.chunks_exact_mut(columns).enumerate() {
            let top = row.clamp(2, rows - 3) - 2;
            sums.fill(0);
            for line in points[top * columns..(top + 5) * columns].chunks_exact(columns) {
                for (sum, point) in sums.iter_mut().zip(line) {
                    *sum += point;
                }
            }
            for (column, threshold) in output.iter_mut().enumerate() {
                let left = column.clamp(2, columns - 3) - 2;
                *threshold = (sums[left..left + 5].iter().sum::<u32>() / 25) as u8;
            }
        }
        thresholds
    }

    fn fill(&self, matrix: &mut BitMatrix, thresholds: &[u8], black: impl Fn(u8, u8) -> bool) {
        let width = self.width;
        let mut rows = thresholds
            .chunks_exact(self.columns)
            .map(|row| self.spread(row));
        let mut current = rows.next().unwrap_or_default();
        let last_start = self.height - BLOCK;
        let mut bits = BitArray::with_size(width);
        for (y, line) in self.pixels.chunks_exact(width).enumerate() {
            if y > 0 && y.is_multiple_of(BLOCK) {
                current = rows.next().unwrap_or_default();
            } else if y == last_start {
                // The last row of blocks is aligned to the bottom edge, so it
                // overlaps the row above. A pixel is black if either says so.
                if let Some(next) = rows.clone().next() {
                    for (a, b) in current.iter_mut().zip(next) {
                        *a = (*a).max(b);
                    }
                }
            }
            for (index, (pixels, limits)) in line.chunks(WORD).zip(current.chunks(WORD)).enumerate()
            {
                bits.setBulk(index * WORD, pack(pixels, limits, &black));
            }
            matrix.setRow(y as u32, &bits);
        }
    }

    /// Expands a row of block thresholds to one per pixel.
    fn spread(&self, row: &[u8]) -> Vec<u8> {
        let mut limits: Vec<u8> = row.iter().flat_map(|&t| [t; BLOCK]).collect();
        limits.truncate(self.width);
        // As with rows, the last block is aligned to the right edge.
        let last = row[row.len() - 1];
        for limit in &mut limits[self.width - BLOCK..] {
            *limit = (*limit).max(last);
        }
        limits
    }
}

/// Packs up to one word of comparisons, lowest bit first.
fn pack(pixels: &[u8], limits: &[u8], black: impl Fn(u8, u8) -> bool) -> usize {
    let mut flags = [0u8; WORD];
    for (flag, (&pixel, &limit)) in flags.iter_mut().zip(pixels.iter().zip(limits)) {
        *flag = u8::from(black(pixel, limit));
    }
    let mut word = 0;
    for (index, group) in flags.as_chunks::<8>().0.iter().enumerate() {
        // Gathers the low bit of each byte into the top byte.
        let byte = u64::from_le_bytes(*group).wrapping_mul(0x0102_0408_1020_4080) >> 56;
        word |= (byte as usize) << (index * 8);
    }
    word
}

fn block_statistics(pixels: &[u8], width: usize, height: usize, columns: usize) -> Vec<Block> {
    let mut blocks = Vec::with_capacity(columns * height.div_ceil(BLOCK));
    // Combining whole rows first lets the compiler vectorize the bulk of the work.
    let mut sums = vec![0u16; width];
    let mut lows = vec![0u8; width];
    let mut highs = vec![0u8; width];
    for top in (0..height).step_by(BLOCK) {
        let top = top.min(height - BLOCK);
        sums.fill(0);
        lows.fill(u8::MAX);
        highs.fill(u8::MIN);
        for line in pixels[top * width..(top + BLOCK) * width].chunks_exact(width) {
            for (sum, &pixel) in sums.iter_mut().zip(line) {
                *sum += u16::from(pixel);
            }
            for (low, &pixel) in lows.iter_mut().zip(line) {
                *low = (*low).min(pixel);
            }
            for (high, &pixel) in highs.iter_mut().zip(line) {
                *high = (*high).max(pixel);
            }
        }
        blocks.extend((0..columns).map(|column| {
            let left = (column * BLOCK).min(width - BLOCK);
            let range = left..left + BLOCK;
            Block {
                sum: sums[range.clone()].iter().sum(),
                min: lows[range.clone()].iter().fold(u8::MAX, |a, &b| a.min(b)),
                max: highs[range].iter().fold(u8::MIN, |a, &b| a.max(b)),
            }
        }));
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(length: usize, low: u8, high: u8, seed: u32) -> Vec<u8> {
        let mut state = seed | 1;
        (0..length)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                low + (state % (u32::from(high - low) + 1)) as u8
            })
            .collect()
    }

    fn reference(pixels: &[u8], width: u32, height: u32, invert: bool) -> BitMatrix {
        let mut source = Luma8Source::new_with_slice(pixels, width, height).unwrap();
        if invert {
            source.invert();
        }
        HybridBinarizer::new(source)
            .get_black_matrix()
            .cloned()
            .unwrap_or_else(|_| BitMatrix::new(width, height).unwrap())
    }

    #[test]
    fn output_matches_rxing_in_both_polarities() {
        let sizes = [
            (40, 40),
            (41, 47),
            (63, 64),
            (64, 65),
            (65, 63),
            (127, 40),
            (40, 129),
            (200, 131),
            (30, 90),
            (21, 21),
        ];
        for (seed, (width, height)) in (1..).zip(sizes) {
            let length = (width * height) as usize;
            let mut images = vec![
                vec![0; length],
                vec![255; length],
                noise(length, 0, 255, seed),
                noise(length, 100, 120, seed),
                noise(length, 90, 140, seed),
            ];
            // Flat areas beside textured ones exercise the neighbor estimate.
            let texture = noise(length, 0, 255, seed + 100);
            images.push(
                (0..length)
                    .map(|i| {
                        let (x, y) = (i % width as usize, i / width as usize);
                        match (x / 13 + y / 11) % 3 {
                            0 => texture[i],
                            1 => 30,
                            _ => 220,
                        }
                    })
                    .collect(),
            );
            for (index, pixels) in images.iter().enumerate() {
                let binarizer = LocalBinarizer::new(pixels, width, height);
                for polarity in [Polarity::DarkOnLight, Polarity::LightOnDark] {
                    let expected =
                        reference(pixels, width, height, polarity == Polarity::LightOnDark);
                    assert!(
                        binarizer.matrix(polarity).unwrap() == expected,
                        "image {index} at {width}x{height}"
                    );
                }
            }
        }
    }
}
