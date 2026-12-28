use rxing::{
    DecodeHints, Exceptions, Point,
    common::{
        BitMatrix, DecoderRXingResult, DetectorRXingResult,
        cpp_essentials::ConcentricPattern,
        reedsolomon::{PredefinedGenericGF, ReedSolomonDecoder},
    },
    qrcode::{
        common::ErrorCorrectionLevel,
        cpp_port::detector::{FinderPatternSet, GenerateFinderPatternSets, SampleQR},
        decoder::{BitMatrixParser, QRCodeDecoderMetaData, qrcode_decoder},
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
// A larger symbol is still tried unless most of this has been used.
const MAX_FOLLOWED_MODULES: usize = 10_000;
// Share of color changes per pixel, for telling blurred images from others.
const BLURRED_DETAIL: f32 = 0.04;
const NOISY_DETAIL: f32 = 0.25;
const MAX_TILTED_SETS: usize = 3;
const LARGEST_LIMITED_MODULES: u32 = 25;
const MIN_SYMBOL_MODULES: u32 = 21;

/// Remaining work for symbols that were located but not read as flat.
struct Budget {
    symbols: usize,
    modules: usize,
}

impl Budget {
    /// Reserves the work for one grid. A grid that exceeds what is left, such as that
    /// of a very large symbol, may use up the rest if that is at least a quarter of the budget.
    fn take(&mut self, modules: usize) -> bool {
        if modules > self.modules && self.modules < MAX_FOLLOWED_MODULES / 4 {
            return false;
        }
        self.modules = self.modules.saturating_sub(modules);
        true
    }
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
    let Scan {
        mut patterns,
        detail,
    } = find_patterns(view.matrix);
    let summary = Summary {
        has_patterns: !patterns.is_empty(),
        detail,
    };
    let mut search = Search::default();
    // The sets are ordered by plausibility and share patterns.
    let sets = GenerateFinderPatternSets(&mut patterns);
    search.read(view, &sets, budget);
    // What is left may belong to symbols that are tilted too far for this grouping.
    patterns.retain(|pattern| !search.used.contains(pattern));
    let mut tilted = tilted_sets(&patterns);
    tilted.retain(|set| !sets.iter().any(|other| has_same_patterns(set, other)));
    tilted.truncate(MAX_TILTED_SETS);
    search.read(view, &tilted, budget);
    (search.detections, summary)
}

fn has_same_patterns(a: &FinderPatternSet, b: &FinderPatternSet) -> bool {
    [a.bl, a.tl, a.tr]
        .iter()
        .all(|p| [b.bl, b.tl, b.tr].contains(p))
}

/// The state of one pass over a view.
#[derive(Default)]
struct Search {
    detections: Vec<Detection>,
    /// Finder patterns of the symbols that were read.
    used: Vec<ConcentricPattern>,
    failures: usize,
}

impl Search {
    fn read(&mut self, view: &View, sets: &[FinderPatternSet], budget: &mut Budget) {
        for set in sets {
            let patterns = [set.bl, set.tl, set.tr];
            if patterns.iter().any(|p| self.used.contains(p)) {
                continue;
            }
            if self.failures == MAX_FAILED_CANDIDATES {
                break;
            }
            let found = decode_flat(view.matrix, set).or_else(|| decode_bent(view, set, budget));
            let Some(mut found) = found else {
                self.failures += 1;
                continue;
            };
            self.used.extend(patterns);
            if let Some(other) = found.decoded.getOther()
                && let Some(metadata) = other.downcast_ref::<QRCodeDecoderMetaData>()
            {
                metadata.applyMirroredCorrection(&mut found.points);
            }
            self.detections
                .push(detection(&found.decoded, found.version, found.points));
        }
    }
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
    if budget.symbols == 0 || budget.modules == 0 {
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
        let before = budget.modules;
        if !budget.take(dimension * dimension) {
            continue;
        }
        let grid = symbol.grid(dimension);
        // A grid of the wrong size does not match the fixed patterns.
        let Some(bits) = equalize::read(view.original, &grid) else {
            continue;
        };
        let Some(decoded) = decode_bits(&bits) else {
            continue;
        };
        // Only failures count.
        budget.modules = before;
        let mut points = finders.map(|f| f.p).to_vec();
        if dimension > MIN_SYMBOL_MODULES as usize {
            points.push(grid.at(dimension - 7, dimension - 7));
        }
        return Some(Found {
            decoded,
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
    let decoded = qrcode_decoder::decode_bitmatrix_with_hints(bits, &hints).ok()?;
    is_reliable(bits, is_mirrored(&decoded))
        .unwrap_or(false)
        .then_some(decoded)
}

fn is_mirrored(decoded: &DecoderRXingResult) -> bool {
    decoded
        .getOther()
        .is_some_and(|other| other.downcast_ref::<QRCodeDecoderMetaData>().is_some())
}

/// Checks the number of corrected codewords in the smallest symbols.
///
/// They have so few error correction codewords that damage can turn one payload into
/// another. ISO/IEC 18004 therefore allows fewer corrections than would be possible,
/// a limit that rxing does not apply. For other symbols both numbers are the same.
fn is_reliable(bits: &BitMatrix, mirrored: bool) -> Result<bool, Exceptions> {
    if bits.getWidth() > LARGEST_LIMITED_MODULES {
        return Ok(true);
    }
    let mut parser = BitMatrixParser::new(bits.clone())?;
    parser.setMirror(mirrored);
    let version = parser.readVersion()?.getVersionNumber();
    let level = parser.readFormatInformation()?.getErrorCorrectionLevel();
    let (check_codewords, limit) = match (version, level) {
        (1, ErrorCorrectionLevel::L) => (7, 2),
        (1, ErrorCorrectionLevel::M) | (2, ErrorCorrectionLevel::L) => (10, 4),
        _ => return Ok(true),
    };
    if mirrored {
        parser.mirror();
    }
    // These symbols have a single block.
    let mut codewords = parser.readCodewords()?;
    let field = PredefinedGenericGF::QrCodeField256.into();
    let corrected = ReedSolomonDecoder::new(field).decode(&mut codewords, check_codewords)?;
    Ok(corrected <= limit)
}

fn detection(decoded: &DecoderRXingResult, version: u32, points: Vec<Point>) -> Detection {
    let segments = decoded.getByteSegments().clone();
    let (payload_bytes, text) = if decoded.hasStructuredAppend() {
        (None, None)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_on_failed_symbols_is_limited() {
        let largest = 177 * 177;
        let budget = |modules| Budget {
            symbols: MAX_FOLLOWED_SYMBOLS,
            modules,
        };
        // A symbol of any size can be tried first, and then nothing else.
        let mut full = budget(MAX_FOLLOWED_MODULES);
        assert!(full.take(largest));
        assert!(!full.take(21 * 21));
        // One small failure leaves enough for it, but a nearly spent budget does not.
        let mut started = budget(MAX_FOLLOWED_MODULES);
        assert!(started.take(29 * 29) && started.take(largest));
        let mut nearly_spent = budget(MAX_FOLLOWED_MODULES / 4 - 1);
        assert!(!nearly_spent.take(largest));
        assert!(nearly_spent.take(21 * 21));
    }
}
