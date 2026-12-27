use rxing::{Point, common::BitMatrix};

const SUBDIVISIONS: i32 = 4;
const SEARCH_RADIUS: i32 = 3 * SUBDIVISIONS;
const MAX_PATTERN_ERRORS: u32 = 2;

/// Finds the alignment pattern nearest the corner without a finder pattern.
/// `finders` holds the bottom-left, top-left and top-right pattern centers.
pub(crate) fn locate(image: &BitMatrix, dimension: u32, finders: [Point; 3]) -> Option<Point> {
    // Only Model 2 versions 2–40 have an alignment pattern.
    if !(25..=177).contains(&dimension) || dimension % 4 != 1 {
        return None;
    }
    let [bottom_left, top_left, top_right] = finders;
    let finder_span = (dimension - 7) as f32;
    let across = (top_right - top_left) / finder_span;
    let down = (bottom_left - top_left) / finder_span;
    let alignment_offset = finder_span - 3.0;
    let estimate = top_left + across * alignment_offset + down * alignment_offset;
    find_alignment(image, estimate, across, down)
}

fn find_alignment(image: &BitMatrix, estimate: Point, across: Point, down: Point) -> Option<Point> {
    let mut best = None;
    // A cross of runs can also occur in data modules. Check the entire 5×5
    // pattern in the QR axes, searching in quarter-module steps around the
    // estimate from the three finders. Prefer the nearest center on ties.
    for y in -SEARCH_RADIUS..=SEARCH_RADIUS {
        for x in -SEARCH_RADIUS..=SEARCH_RADIUS {
            let center = estimate
                + across * (x as f32 / SUBDIVISIONS as f32)
                + down * (y as f32 / SUBDIVISIONS as f32);
            let errors = alignment_errors(image, center, across, down);
            let score = (errors, x * x + y * y);
            if errors <= MAX_PATTERN_ERRORS && best.is_none_or(|(rank, _)| score < rank) {
                best = Some((score, center));
            }
        }
    }
    best.map(|(_, center)| center)
}

fn alignment_errors(image: &BitMatrix, center: Point, across: Point, down: Point) -> u32 {
    let mut errors = 0;
    for row in -2i32..=2 {
        for col in -2i32..=2 {
            let sample = center + across * col as f32 + down * row as f32;
            let black = row.abs() == 2 || col.abs() == 2 || (row == 0 && col == 0);
            if !image.is_in(sample) || image.get_point(sample) != black {
                errors += 1;
                if errors > MAX_PATTERN_ERRORS {
                    return errors;
                }
            }
        }
    }
    errors
}
