use rxing::{
    common::{
        BitMatrix,
        cpp_essentials::{ConcentricPattern, LocateConcentricPattern},
    },
    point,
    qrcode::cpp_port::detector::FinderPatternSet,
};

const ROW_STEP: usize = 3;
const MAX_TILTED_PATTERNS: usize = 6;
const MAX_TILTED_SETS: usize = 3;
const MAX_SIDE_RATIO: f32 = 2.5;
// 45 to 135 degrees between the sides.
const MAX_COSINE: f32 = 0.71;

pub(crate) struct Scan {
    pub(crate) patterns: Vec<ConcentricPattern>,
    /// Color changes per pixel along the scanned rows.
    pub(crate) detail: f32,
}

/// Finds the centers of the square finder patterns in a binary image.
///
/// This is the row scan of rxing's `FindFinderPatterns` working on whole words
/// of pixels. Candidate rows are confirmed by the same rxing routine.
pub(crate) fn find_patterns(image: &BitMatrix) -> Scan {
    let mut found: Vec<ConcentricPattern> = Vec::new();
    let mut changes = 0;
    let mut edges = Vec::new();
    for y in (ROW_STEP - 1..image.height() as usize).step_by(ROW_STEP) {
        row_edges(image, y as u32, &mut edges);
        changes += edges.len() - 1;
        // edges[n] starts a black run when n is even, a white run when odd.
        let mut first = 0;
        while first + 5 < edges.len() {
            let runs: [u32; 5] = std::array::from_fn(|i| edges[first + i + 1] - edges[first + i]);
            let gap = edges[first] - if first == 0 { 0 } else { edges[first - 1] };
            if !is_finder_row(&runs, gap, first == 0) {
                first += 2;
                continue;
            }
            let center = point(
                (edges[first + 2]) as f32 + runs[2] as f32 / 2.0,
                y as f32 + 0.5,
            );
            let inside_known = found
                .iter()
                .any(|old| rxing::Point::distance(center, old.p) < old.size as f32 / 2.0);
            let width: u32 = runs.iter().sum();
            if !inside_known && is_concentric(image, center.x as u32, y as u32, width * 3) {
                // The range allows for strongly skewed symbols.
                found.extend(LocateConcentricPattern::<true, 5, 7>(
                    image,
                    &[1, 1, 3, 1, 1],
                    center,
                    width as i32 * 3,
                ));
            }
            first += 4;
        }
    }
    let scanned = image.width() as usize * (image.height() as usize / ROW_STEP).max(1);
    Scan {
        patterns: found,
        detail: changes as f32 / scanned as f32,
    }
}

/// Groups patterns whose symbol is tilted too far for rxing's grouping.
///
/// Every pattern is tried as the top left one, and the few sets closest to a right
/// angle are kept. Returns nothing if there are too many patterns to compare.
pub(crate) fn tilted_sets(patterns: &[ConcentricPattern]) -> Vec<FinderPatternSet> {
    let count = patterns.len();
    if count > MAX_TILTED_PATTERNS {
        return Vec::new();
    }
    let mut sets = Vec::new();
    for (corner, &tl) in patterns.iter().enumerate() {
        for first in (0..count).filter(|&index| index != corner) {
            for second in (first + 1..count).filter(|&index| index != corner) {
                let (a, b) = (patterns[first], patterns[second]);
                let (to_a, to_b) = (a.p - tl.p, b.p - tl.p);
                let (long, short) = (
                    to_a.length().max(to_b.length()),
                    to_a.length().min(to_b.length()),
                );
                let cosine = (to_a.dot(to_b) / (long * short)).abs();
                let apart = short > 1.5 * tl.size.max(a.size).max(b.size) as f32;
                if !apart || long > MAX_SIDE_RATIO * short || cosine > MAX_COSINE {
                    continue;
                }
                // Image rows count downwards, so the top right pattern comes first.
                let clockwise = to_a.x * to_b.y - to_a.y * to_b.x > 0.0;
                let (tr, bl) = if clockwise { (a, b) } else { (b, a) };
                sets.push((cosine, FinderPatternSet { bl, tl, tr }));
            }
        }
    }
    sets.sort_by(|a, b| a.0.total_cmp(&b.0));
    sets.into_iter()
        .map(|(_, set)| set)
        .take(MAX_TILTED_SETS)
        .collect()
}

/// Repeats the cross checks that rxing's full test starts with. Nearly all false
/// candidates in a noisy frame fail here, at a fraction of the cost.
fn is_concentric(image: &BitMatrix, x: u32, y: u32, range: u32) -> bool {
    let mut center = (x as i32, y as i32);
    for direction in [(0, 1), (1, 0)] {
        let Some(shift) = cross_check(image, center, direction, range) else {
            return false;
        };
        center.0 += direction.0 * shift;
        center.1 += direction.1 * shift;
    }
    [(1, 1), (1, -1)]
        .into_iter()
        .all(|direction| cross_check(image, center, direction, range * 2).is_some())
}

/// Measures the five runs through `center` along one line. Returns how far the
/// middle of the central run lies from `center` if the proportions fit.
fn cross_check(
    image: &BitMatrix,
    center: (i32, i32),
    direction: (i32, i32),
    range: u32,
) -> Option<i32> {
    let color = |distance: i32| {
        let x = center.0 + direction.0 * distance;
        let y = center.1 + direction.1 * distance;
        let inside = x >= 0 && y >= 0 && x < image.width() as i32 && y < image.height() as i32;
        inside.then(|| image.get(x as u32, y as u32))
    };
    let start = color(0)?;
    // The first positions beyond the central run in both directions.
    let (mut ahead, mut behind) = (1, 1);
    let mut runs = [0; 5];
    let mut shift = 0;
    let mut expected = start;
    for step in 0..3 {
        let (from_ahead, from_behind) = (ahead, behind);
        while color(ahead) == Some(expected) {
            ahead += 1;
        }
        while color(-behind) == Some(expected) {
            behind += 1;
        }
        if step == 0 {
            runs[2] = (ahead + behind - 1) as u32;
            shift = (ahead + behind - 1) / 2 - (behind - 1);
        } else {
            // As in rxing, a run cut off by the image edge counts as one pixel.
            runs[2 + step] = (ahead - from_ahead).max(1) as u32;
            runs[2 - step] = (behind - from_behind).max(1) as u32;
        }
        if runs[2 - step].max(runs[2 + step]) > range {
            return None;
        }
        expected = !expected;
    }
    has_finder_proportions(&runs).then_some(shift)
}

/// Collects the positions where the row changes color, starting from white and
/// ending with the image edge.
fn row_edges(image: &BitMatrix, y: u32, edges: &mut Vec<u32>) {
    edges.clear();
    let width = image.width();
    let row = image.getRow(y);
    let mut previous = 0;
    for (index, &word) in row.getBitArray().iter().enumerate() {
        let mut changes = word ^ ((word << 1) | previous);
        previous = word >> (usize::BITS - 1);
        while changes != 0 {
            let x = index as u32 * usize::BITS + changes.trailing_zeros();
            if x < width {
                edges.push(x);
            }
            changes &= changes - 1;
        }
    }
    edges.push(width);
}

/// Tests a row for a finder pattern that starts after a white gap.
fn is_finder_row(runs: &[u32; 5], gap: u32, at_edge: bool) -> bool {
    let &[a, b, center, d, e] = runs;
    if center < 3 || center < 2 * a.max(e) || center < b.max(d) {
        return false;
    }
    if !at_edge && f64::from(gap) < 0.1 * f64::from(b + d) / 2.0 {
        return false;
    }
    has_finder_proportions(runs)
}

/// Compares the runs with 1:1:3:1:1, scaling black and white separately to
/// allow for uneven exposure.
fn has_finder_proportions(&[a, b, center, d, e]: &[u32; 5]) -> bool {
    let black = f64::from(a + center + e) / 5.0;
    let white = f64::from(b + d) / 2.0;
    if black.max(white) > 4.0 * black.min(white) {
        return false;
    }
    let black_error = black * 0.75 + 0.5;
    let white_error = white / 3.0 + 0.5;
    (f64::from(a) - black).abs() <= black_error
        && (f64::from(e) - black).abs() <= black_error
        && (f64::from(center) - 3.0 * black).abs() <= black_error
        && (f64::from(b) - white).abs() <= white_error
        && (f64::from(d) - white).abs() <= white_error
}

#[cfg(test)]
mod tests {
    use super::*;
    use rxing::qrcode::cpp_port::detector::FindFinderPatterns;

    #[test]
    fn patterns_match_rxing_on_noise_and_finder_like_shapes() {
        let mut state = 9u32;
        let mut random = move |limit: u32| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state % limit
        };
        let mut total = 0;
        for round in 0..120 {
            let (width, height) = (60 + random(200), 60 + random(200));
            let mut image = BitMatrix::new(width, height).unwrap();
            // Finder patterns of many sizes, some cut off by the image edges.
            for _ in 0..8 {
                let module = 1 + random(7);
                let (left, top) = (random(width), random(height));
                for y in 0..7 * module {
                    for x in 0..7 * module {
                        let (column, row) = (x / module, y / module);
                        let ring = column.min(row).min(6 - column).min(6 - row);
                        if ring != 1 && left + x < width && top + y < height {
                            image.set(left + x, top + y);
                        }
                    }
                }
            }
            for _ in 0..width * height * (round % 6) / 40 {
                image.flip_coords(random(width), random(height));
            }
            let patterns = find_patterns(&image).patterns;
            assert!(
                patterns == FindFinderPatterns(&image, true, 0),
                "round {round}"
            );
            total += patterns.len();
        }
        assert!(total > 100, "only {total} patterns were compared");
    }
}
