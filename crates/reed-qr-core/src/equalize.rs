use rxing::{Point, common::BitMatrix, qrcode::common::Version};

use crate::track::{Gray, Grid};

const WEIGHTS: usize = 7;
const RIDGE: f64 = 0.02;
// Share of the fixed patterns that may come out wrong.
const MAX_PATTERN_ERRORS: f32 = 0.12;

/// Reads the modules of a symbol whose neighbors blur into each other.
///
/// The fixed patterns of a symbol have known colors. They are used to learn how a
/// module's brightness mixes with its neighbors and changes across the symbol, and
/// that relation then gives the color of every other module. Returns `None` if the
/// fixed patterns do not match the image.
pub(crate) fn read(gray: Gray, grid: &Grid) -> Option<BitMatrix> {
    let size = grid.dimension;
    let known = known_modules(size as u32)?;
    let samples = samples(gray, grid);

    let mut system = [[0.0; WEIGHTS + 1]; WEIGHTS];
    let mut count = 0;
    for (index, color) in known.iter().enumerate() {
        let Some(black) = *color else { continue };
        let inputs = inputs(&samples, size, index);
        let target = if black { 1.0 } else { -1.0 };
        for (row, &a) in system.iter_mut().zip(&inputs) {
            for (sum, &b) in row.iter_mut().zip(&inputs) {
                *sum += a * b;
            }
            row[WEIGHTS] += a * target;
        }
        count += 1;
    }
    let weights = solve(system)?;

    let mut bits = BitMatrix::new(size as u32, size as u32).ok()?;
    let mut errors = 0;
    for (index, color) in known.iter().enumerate() {
        let value: f64 = inputs(&samples, size, index)
            .iter()
            .zip(&weights)
            .map(|(a, b)| a * b)
            .sum();
        let black = value > 0.0;
        errors += u32::from(color.is_some_and(|color| color != black));
        if color.unwrap_or(black) {
            bits.set((index % size) as u32, (index / size) as u32);
        }
    }
    (errors as f32 <= MAX_PATTERN_ERRORS * count as f32).then_some(bits)
}

/// Brightness at the module centers, with a border of one module.
fn samples(gray: Gray, grid: &Grid) -> Vec<f64> {
    let size = grid.dimension;
    let mut samples = Vec::with_capacity((size + 2) * (size + 2));
    for row in 0..size + 2 {
        for column in 0..size + 2 {
            let inner = |index: usize| index.clamp(1, size) - 1;
            let (x, y) = (inner(column), inner(row));
            let mut position = grid.at(x, y);
            if column != x + 1 {
                let opposite = if x == 0 { 1 } else { x - 1 };
                position += grid.at(x, y) - grid.at(opposite, y);
            }
            if row != y + 1 {
                let opposite = if y == 0 { 1 } else { y - 1 };
                position += grid.at(x, y) - grid.at(x, opposite);
            }
            samples.push(f64::from(brightness(gray, position)) / 128.0 - 1.0);
        }
    }
    samples
}

fn brightness(gray: Gray, position: Point) -> f32 {
    let split = |value: f32, limit: usize| {
        let value = (value - 0.5).clamp(0.0, (limit - 1) as f32);
        let index = (value as usize).min(limit.saturating_sub(2));
        (index, value - index as f32)
    };
    let (x, fx) = split(position.x, gray.width);
    let (y, fy) = split(position.y, gray.height);
    let at = |x: usize, y: usize| f32::from(gray.pixels[y * gray.width + x]);
    (at(x, y) * (1.0 - fx) + at(x + 1, y) * fx) * (1.0 - fy)
        + (at(x, y + 1) * (1.0 - fx) + at(x + 1, y + 1) * fx) * fy
}

fn inputs(samples: &[f64], size: usize, index: usize) -> [f64; WEIGHTS] {
    let stride = size + 2;
    let (column, row) = (index % size, index / size);
    let center = (row + 1) * stride + column + 1;
    let across = |index: usize| samples[index - 1] + samples[index + 1];
    let place = |value: usize| value as f64 / size as f64 - 0.5;
    [
        1.0,
        place(column),
        place(row),
        samples[center],
        across(center),
        samples[center - stride] + samples[center + stride],
        across(center - stride) + across(center + stride),
    ]
}

/// Solves the normal equations of a ridge regression by Gauss-Jordan elimination.
fn solve(mut system: [[f64; WEIGHTS + 1]; WEIGHTS]) -> Option<[f64; WEIGHTS]> {
    // The matrix is positive definite, so no pivoting is needed.
    for (index, row) in system.iter_mut().enumerate() {
        row[index] += RIDGE;
    }
    for pivot in 0..WEIGHTS {
        let line = system[pivot];
        if line[pivot] <= 0.0 {
            return None;
        }
        for (index, row) in system.iter_mut().enumerate() {
            if index != pivot {
                let factor = row[pivot] / line[pivot];
                for (value, base) in row.iter_mut().zip(line) {
                    *value -= factor * base;
                }
            }
        }
    }
    Some(std::array::from_fn(|index| {
        system[index][WEIGHTS] / system[index][index]
    }))
}

/// The colors of the finder, separator, timing and alignment patterns.
fn known_modules(dimension: u32) -> Option<Vec<Option<bool>>> {
    let version = Version::getProvisionalVersionForDimension(dimension).ok()?;
    let mut known = vec![None; (dimension * dimension) as usize];
    let mut set = |x: u32, y: u32, black: bool| {
        known[(y * dimension + x) as usize] = Some(black);
    };
    for i in 8..dimension - 8 {
        set(i, 6, i % 2 == 0);
        set(6, i, i % 2 == 0);
    }
    for (left, top) in [(0, 0), (dimension - 8, 0), (0, dimension - 8)] {
        for y in 0..8 {
            for x in 0..8 {
                // Distance from the finder center, which is offset in the corners.
                let cx = if left == 0 { 3i32 } else { 4 };
                let cy = if top == 0 { 3i32 } else { 4 };
                let ring = (x as i32 - cx).abs().max((y as i32 - cy).abs());
                set(left + x, top + y, matches!(ring, 0 | 1 | 3));
            }
        }
    }
    let centers = version.getAlignmentPatternCenters();
    let last = centers.len().saturating_sub(1);
    for (row, &cy) in centers.iter().enumerate() {
        for (column, &cx) in centers.iter().enumerate() {
            if (row == 0 && (column == 0 || column == last)) || (row == last && column == 0) {
                continue;
            }
            for y in 0..5 {
                for x in 0..5 {
                    let ring = (x as i32 - 2).abs().max((y as i32 - 2).abs());
                    set(cx + x - 2, cy + y - 2, ring != 1);
                }
            }
        }
    }
    Some(known)
}
