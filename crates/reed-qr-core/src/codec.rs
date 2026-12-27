use rxing::{
    DecodeHints, Exceptions, Point,
    common::{BitMatrix, DecoderRXingResult, DetectorRXingResult},
    qrcode::{
        cpp_port::detector::{FinderPatternSet, GenerateFinderPatternSets, SampleQR},
        decoder::{QRCodeDecoderMetaData, qrcode_decoder},
    },
};

use crate::{
    Detection, Error, Landmark, PayloadStatus, alignment,
    binarize::{LocalBinarizer, Polarity},
    equalize,
    finder::{Scan, find_patterns, tilted_sets},
    payload,
    sharpen::sharpen,
    track::{FLEXIBLE, Gray, STIFF, Stiffness, Symbol},
};

// Bounds the work on frames with many false finder patterns.
const MAX_FAILED_CANDIDATES: usize = 64;
const MAX_FOLLOWED_SYMBOLS: usize = 12;
// A larger symbol is still tried if it is the first.
const MAX_FOLLOWED_MODULES: usize = 10_000;
// Share of color changes per pixel, for telling blurred images from others.
const BLURRED_DETAIL: f32 = 0.04;
const NOISY_DETAIL: f32 = 0.25;
const MIN_SYMBOL_MODULES: u32 = 21;

/// Remaining work for symbols that were located but not read as flat.
struct Budget {
    symbols: usize,
    modules: usize,
}

/// One rendering of the image to search.
struct View<'a> {
    matrix: &'a BitMatrix,
    /// The grayscale image that `matrix` comes from.
    shown: Gray<'a>,
    stiffness: Stiffness,
    /// The same image without sharpening.
    original: Gray<'a>,
}

/// What a search saw besides the symbols it read.
struct Summary {
    has_patterns: bool,
    detail: f32,
}

struct Found {
    decoded: DecoderRXingResult,
    version: u32,
    points: Vec<Point>,
}

fn codec_error(error: Exceptions) -> Error {
    Error::Codec(error.to_string())
}

pub(crate) fn decode(pixels: &[u8], width: u32, height: u32) -> Result<Vec<Detection>, Error> {
    let original = Gray {
        pixels,
        width: width as usize,
        height: height as usize,
    };
    let mut budget = Budget {
        symbols: MAX_FOLLOWED_SYMBOLS,
        modules: MAX_FOLLOWED_MODULES,
    };
    let mut search =
        |shown: Gray, original: Gray, binarizer: &LocalBinarizer, polarity, stiffness| {
            let matrix = binarizer.matrix(polarity).map_err(codec_error)?;
            let view = View {
                matrix: &matrix,
                shown,
                stiffness,
                original,
            };
            Ok(decode_view(&view, &mut budget))
        };

    let binarizer = LocalBinarizer::new(pixels, width, height);
    let mut scans = Vec::new();
    for polarity in [Polarity::DarkOnLight, Polarity::LightOnDark] {
        let (detections, scan) = search(original, original, &binarizer, polarity, FLEXIBLE)?;
        if !detections.is_empty() {
            return Ok(detections);
        }
        scans.push(scan);
    }

    // Averaging 2×2 pixels suppresses noise that breaks up the finder patterns.
    let (half_width, half_height) = (width / 2, height / 2);
    if half_width.min(half_height) >= MIN_SYMBOL_MODULES {
        let half = half_size(pixels, width as usize);
        let binarizer = LocalBinarizer::new(&half, half_width, half_height);
        let half = Gray {
            pixels: &half,
            width: half_width as usize,
            height: half_height as usize,
        };
        let (mut detections, scan) =
            search(half, half, &binarizer, Polarity::DarkOnLight, FLEXIBLE)?;
        for landmark in detections.iter_mut().flat_map(|d| &mut d.landmarks) {
            landmark.x *= 2.0;
            landmark.y *= 2.0;
        }
        if !detections.is_empty() {
            return Ok(detections);
        }
        scans.push(scan);
    }

    // Blur closes the light rings of the finder patterns; sharpening opens them.
    // It cannot help an image without contrast or one full of noise, and it is
    // unlikely to if a detailed image shows no finder pattern at all.
    let detail = scans[0].detail;
    let has_patterns = scans.iter().any(|scan| scan.has_patterns);
    if detail == 0.0 || detail > NOISY_DETAIL || (detail > BLURRED_DETAIL && !has_patterns) {
        return Ok(Vec::new());
    }
    let Some(sharp) = sharpen(pixels, original.width, original.height) else {
        return Ok(Vec::new());
    };
    let binarizer = LocalBinarizer::new(&sharp, width, height);
    let shown = Gray {
        pixels: &sharp,
        ..original
    };
    let (detections, _) = search(shown, original, &binarizer, Polarity::DarkOnLight, STIFF)?;
    if !detections.is_empty() || !scans[1].has_patterns {
        return Ok(detections);
    }
    Ok(search(shown, original, &binarizer, Polarity::LightOnDark, STIFF)?.0)
}

// An odd final row or column is dropped.
fn half_size(pixels: &[u8], width: usize) -> Vec<u8> {
    let mut half = Vec::with_capacity(pixels.len() / 4);
    for rows in pixels.chunks_exact(width * 2) {
        let (upper, lower) = rows.split_at(width);
        let pairs = upper
            .as_chunks::<2>()
            .0
            .iter()
            .zip(lower.as_chunks::<2>().0);
        half.extend(pairs.map(|(a, b)| {
            let sum = u16::from(a[0]) + u16::from(a[1]) + u16::from(b[0]) + u16::from(b[1]);
            ((sum + 2) / 4) as u8
        }));
    }
    half
}

fn decode_view(view: &View, budget: &mut Budget) -> (Vec<Detection>, Summary) {
    let mut detections = Vec::new();
    let mut used = Vec::new();
    let mut failures = 0;
    let Scan {
        mut patterns,
        detail,
    } = find_patterns(view.matrix);
    let summary = Summary {
        has_patterns: !patterns.is_empty(),
        detail,
    };
    let mut sets = GenerateFinderPatternSets(&mut patterns);
    if sets.is_empty() {
        sets = tilted_sets(&patterns);
    }
    for set in &sets {
        // The sets are ordered by plausibility and share patterns.
        if [set.bl, set.tl, set.tr].iter().any(|p| used.contains(p)) {
            continue;
        }
        let found = decode_flat(view.matrix, set).or_else(|| decode_bent(view, set, budget));
        let Some(mut found) = found else {
            failures += 1;
            if failures == MAX_FAILED_CANDIDATES {
                break;
            }
            continue;
        };
        used.extend([set.bl, set.tl, set.tr]);
        if let Some(other) = found.decoded.getOther()
            && let Some(metadata) = other.downcast_ref::<QRCodeDecoderMetaData>()
        {
            metadata.applyMirroredCorrection(&mut found.points);
        }
        detections.push(detection(&found.decoded, found.version, found.points));
    }
    (detections, summary)
}

/// Reads a symbol that lies flat in the image.
fn decode_flat(matrix: &BitMatrix, set: &FinderPatternSet) -> Option<Found> {
    let sampled = SampleQR(matrix, set).ok()?;
    let dimension = sampled.getBits().getWidth();
    if dimension < MIN_SYMBOL_MODULES {
        return None;
    }
    let decoded = decode_bits(sampled.getBits())?;
    let finders = [set.bl.p, set.tl.p, set.tr.p];
    let mut points = finders.to_vec();
    points.extend(alignment::locate(matrix, dimension, finders));
    Some(Found {
        decoded,
        version: (dimension - 17) / 4,
        points,
    })
}

/// Reads a symbol that is bent, blurred or unevenly lit.
fn decode_bent(view: &View, set: &FinderPatternSet, budget: &mut Budget) -> Option<Found> {
    if budget.symbols == 0 {
        return None;
    }
    budget.symbols -= 1;
    let finders = [set.bl, set.tl, set.tr];
    let symbol = Symbol::new(
        view.shown,
        view.matrix,
        finders.map(|f| (f.p, f.size)),
        view.stiffness,
    )?;
    for &dimension in &symbol.dimensions {
        if budget.modules == 0 {
            break;
        }
        budget.modules = budget.modules.saturating_sub(dimension * dimension);
        let grid = symbol.grid(dimension);
        // A grid of the wrong size does not match the fixed patterns.
        let Some(bits) = equalize::read(view.original, &grid) else {
            continue;
        };
        let mut points = finders.map(|f| f.p).to_vec();
        if dimension > MIN_SYMBOL_MODULES as usize {
            points.push(grid.at(dimension - 7, dimension - 7));
        }
        return Some(Found {
            decoded: decode_bits(&bits)?,
            version: (dimension as u32 - 17) / 4,
            points,
        });
    }
    None
}

fn decode_bits(bits: &BitMatrix) -> Option<DecoderRXingResult> {
    let hints = DecodeHints {
        TryHarder: Some(true),
        ..Default::default()
    };
    qrcode_decoder::decode_bitmatrix_with_hints(bits, &hints).ok()
}

fn detection(decoded: &DecoderRXingResult, version: u32, points: Vec<Point>) -> Detection {
    let segments = decoded.getByteSegments().clone();
    let (payload_bytes, text) = if decoded.hasStructuredAppend() {
        (None, None)
    } else if segments.is_empty() {
        (None, Some(decoded.getText().to_owned()))
    } else {
        match payload::read(decoded.getRawBytes(), version, &segments) {
            Some(payload) => (payload.is_bytes.then(|| segments.concat()), payload.text),
            None => (None, None),
        }
    };
    let status = if payload_bytes.is_some() {
        PayloadStatus::ExactBytes
    } else if text.is_some() {
        PayloadStatus::TextOnly
    } else {
        PayloadStatus::Unsupported
    };
    Detection {
        format: "QR_CODE",
        payload_bytes,
        text,
        payload_status: status,
        byte_segments: segments,
        landmarks: points
            .iter()
            .enumerate()
            .map(|(index, point)| Landmark {
                x: point.x,
                y: point.y,
                kind: match index {
                    0 => "finder_bottom_left",
                    1 => "finder_top_left",
                    2 => "finder_top_right",
                    _ => "alignment",
                },
            })
            .collect(),
        corners: None,
    }
}
