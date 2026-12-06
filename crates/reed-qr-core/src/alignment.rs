use rxing::{
    Point,
    common::{
        BitMatrix, DefaultGridSampler, DetectorRXingResult, GridSampler, PerspectiveTransform,
        Quadrilateral, SamplerControl,
    },
    point,
    qrcode::detector::QRCodeDetectorResult,
};

const SUBDIVISIONS: i32 = 4;
const SEARCH_RADIUS: i32 = 3 * SUBDIVISIONS;
const MAX_PATTERN_ERRORS: u32 = 2;

pub(crate) fn resample(
    image: &BitMatrix,
    candidate: &QRCodeDetectorResult,
) -> Option<QRCodeDetectorResult> {
    let &[bottom_left, top_left, top_right, original_alignment] = candidate.getPoints() else {
        return None;
    };
    let dimension = candidate.getBits().getWidth();
    // Only Model 2 versions 2–40 have an alignment pattern to reconsider.
    if !(25..=177).contains(&dimension) || dimension % 4 != 1 {
        return None;
    }

    let finder_span = (dimension - 7) as f32;
    let across = (top_right - top_left) / finder_span;
    let down = (bottom_left - top_left) / finder_span;
    let alignment_offset = finder_span - 3.0;
    let estimate = top_left + across * alignment_offset + down * alignment_offset;
    let alignment = find_alignment(image, estimate, across, down)?;
    if alignment == original_alignment {
        return None;
    }

    let near = 3.5;
    let far = dimension as f32 - near;
    let alignment_center = far - 3.0;
    let grid = Quadrilateral::new(
        point(near, near),
        point(far, near),
        point(alignment_center, alignment_center),
        point(near, far),
    );
    let observed = Quadrilateral::new(top_left, top_right, alignment, bottom_left);
    let transform = PerspectiveTransform::quadrilateralToQuadrilateral(grid, observed).ok()?;
    let (bits, _) = DefaultGridSampler
        .sample_grid(
            image,
            dimension,
            dimension,
            &[SamplerControl::new(dimension, dimension, transform)],
        )
        .ok()?;
    Some(QRCodeDetectorResult::new(
        bits,
        vec![bottom_left, top_left, top_right, alignment],
    ))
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
