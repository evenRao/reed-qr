use image::{GrayImage, ImageFormat};
use qrcode::{
    Color, EcLevel, QrCode, Version, bits::Bits, canvas::Canvas, ec::construct_codewords,
};
use reed_qr_core::{
    Decoder, Detection, EncodeOptions, Error, FrameView, Limits, PayloadStatus, PixelFormat,
    encode_text,
};
use rxing::common::{PerspectiveTransform, Quadrilateral};

const ALIGNMENT_FIXTURES: [(&[u8], &str, PayloadStatus); 2] = [
    (
        include_bytes!("fixtures/zxing-qrcode-1/14.png"),
        "http://google.com/gwt/n?u=bluenile.com",
        PayloadStatus::ExactBytes,
    ),
    (
        include_bytes!("fixtures/zxing-qrcode-1/18.png"),
        "Sean Owen\r\nsrowen@google.com\r\n917-364-2918\r\nhttp://awesome-thoughts.com",
        PayloadStatus::TextOnly,
    ),
];

fn independent_qr(payload: &[u8], byte_mode: bool) -> GrayImage {
    let code = if byte_mode {
        let mut bits = Bits::new(Version::Normal(3));
        bits.push_byte_data(payload).unwrap();
        bits.push_terminator(EcLevel::M).unwrap();
        QrCode::with_bits(bits, EcLevel::M).unwrap()
    } else {
        QrCode::new(payload).unwrap()
    };
    render_qr(&code)
}

fn render_qr(code: &QrCode) -> GrayImage {
    render_modules(&code.to_colors(), code.width())
}

fn render_modules(colors: &[Color], modules: usize) -> GrayImage {
    let scale = 6;
    let side = (modules + 8) * scale;
    GrayImage::from_fn(side as u32, side as u32, |x, y| {
        let mx = x as usize / scale;
        let my = y as usize / scale;
        let dark = mx >= 4
            && my >= 4
            && mx < modules + 4
            && my < modules + 4
            && colors[(my - 4) * modules + mx - 4] == Color::Dark;
        image::Luma([if dark { 0 } else { 255 }])
    })
}

// Encodes (value, bit count) fields as they are, including modes that encoders reject.
fn raw_qr(fields: &[(u32, u32)]) -> GrayImage {
    let version = Version::Normal(3);
    let mut data = vec![0u8; 44];
    let bits = fields
        .iter()
        .flat_map(|&(value, count)| (0..count).rev().map(move |bit| value >> bit & 1));
    for (index, bit) in bits.enumerate() {
        data[index / 8] |= (bit as u8) << (7 - index % 8);
    }
    let (data, correction) = construct_codewords(&data, version, EcLevel::M).unwrap();
    let mut canvas = Canvas::new(version, EcLevel::M);
    canvas.draw_all_functional_patterns();
    canvas.draw_data(&data, &correction);
    render_modules(&canvas.apply_best_mask().into_colors(), 29)
}

// Fills an image of the same size from the given source positions.
fn remap(image: &GrayImage, source: impl Fn(f32, f32) -> (f32, f32)) -> GrayImage {
    GrayImage::from_fn(image.width(), image.height(), |x, y| {
        let (x, y) = source(x as f32, y as f32);
        let (x, y) = (x.round(), y.round());
        if x >= 0.0 && y >= 0.0 && x < image.width() as f32 && y < image.height() as f32 {
            *image.get_pixel(x as u32, y as u32)
        } else {
            image::Luma([255])
        }
    })
}

// Moves every pixel along two waves, like a print on creased paper.
fn wave(x: f32, y: f32, amplitude: f32, wavelength: f32) -> (f32, f32) {
    let shift = |position: f32| amplitude * (position * std::f32::consts::TAU / wavelength).sin();
    (x + shift(y), y + shift(x))
}

fn decode(image: &GrayImage) -> Vec<reed_qr_core::Detection> {
    Decoder::default()
        .decode_frame(FrameView {
            data: image.as_raw(),
            width: image.width(),
            height: image.height(),
            row_stride: image.width() as usize,
            format: PixelFormat::Gray8,
        })
        .unwrap()
}

fn inverted(image: &GrayImage) -> GrayImage {
    let mut image = image.clone();
    image::imageops::invert(&mut image);
    image
}

// Repeatable, approximately Gaussian sensor noise.
fn add_noise(image: &GrayImage, sigma: f32, seed: u64) -> GrayImage {
    let mut state = seed;
    let mut uniform = || {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    };
    let mut noisy = image.clone();
    for pixel in noisy.pixels_mut() {
        let normal = (0..12).map(|_| uniform()).sum::<f32>() - 6.0;
        pixel[0] = (f32::from(pixel[0]) + sigma * normal).clamp(0.0, 255.0) as u8;
    }
    noisy
}

fn assert_landmarks_match(actual: &Detection, expected: &Detection, tolerance: f32) {
    assert_eq!(actual.landmarks.len(), expected.landmarks.len());
    for (a, b) in actual.landmarks.iter().zip(&expected.landmarks) {
        assert_eq!(a.kind, b.kind);
        assert!(
            (a.x - b.x).abs() <= tolerance && (a.y - b.y).abs() <= tolerance,
            "{a:?} is not within {tolerance} pixels of {b:?}"
        );
    }
}

#[test]
fn independently_generated_text_and_rotations() {
    for text in ["1234567890", "REED QR 2026", "Hello, 世界 🦀"] {
        let mut image = independent_qr(text.as_bytes(), false);
        for _ in 0..4 {
            let results = decode(&image);
            assert_eq!(results.len(), 1, "payload {text}");
            assert_eq!(results[0].text.as_deref(), Some(text));
            assert!(results[0].corners.is_none());
            assert!(results[0].landmarks.iter().all(|p| p.x >= 0.0
                && p.x < image.width() as f32
                && p.y >= 0.0
                && p.y < image.height() as f32));
            image = image::imageops::rotate90(&image);
        }
    }
}

#[test]
fn arbitrary_binary_byte_mode_preserves_exact_bytes_without_fake_text() {
    let binary = b"\x00\xff\x80\xc0\xafREED\x00\xfe";
    let result = decode(&independent_qr(binary, true)).remove(0);
    assert_eq!(result.payload_bytes.as_deref(), Some(binary.as_slice()));
    assert_eq!(result.byte_segments, vec![binary.to_vec()]);
    assert_eq!(result.payload_status, PayloadStatus::ExactBytes);
    assert!(result.text.is_none());
}

#[test]
fn byte_mode_unicode_and_embedded_nul_are_faithful() {
    let text = "item\0世界";
    let result = decode(&independent_qr(text.as_bytes(), true)).remove(0);
    assert_eq!(result.payload_bytes.as_deref(), Some(text.as_bytes()));
    assert_eq!(result.text.as_deref(), Some(text));
}

#[test]
fn mixed_modes_do_not_mislabel_byte_segments_as_the_whole_payload() {
    let mut bits = Bits::new(Version::Normal(3));
    bits.push_numeric_data(b"12345").unwrap();
    bits.push_byte_data(b"hello").unwrap();
    bits.push_terminator(EcLevel::M).unwrap();
    let code = QrCode::with_bits(bits, EcLevel::M).unwrap();
    let result = decode(&render_qr(&code)).remove(0);
    assert_eq!(result.byte_segments, vec![b"hello".to_vec()]);
    assert!(result.payload_bytes.is_none());
    assert_eq!(result.text.as_deref(), Some("12345hello"));
    assert_eq!(result.payload_status, PayloadStatus::TextOnly);
}

#[test]
fn mixed_mode_byte_segments_require_reliable_text() {
    for (bytes, utf8_eci, expected) in [
        ("世界".as_bytes(), true, Some("12345世界")),
        ("世界".as_bytes(), false, None),
        (b"\xff".as_slice(), false, None),
    ] {
        let mut bits = Bits::new(Version::Normal(3));
        bits.push_numeric_data(b"12345").unwrap();
        if utf8_eci {
            bits.push_eci_designator(26).unwrap();
        }
        bits.push_byte_data(bytes).unwrap();
        bits.push_terminator(EcLevel::M).unwrap();
        let code = QrCode::with_bits(bits, EcLevel::M).unwrap();
        let result = decode(&render_qr(&code)).remove(0);
        assert_eq!(result.text.as_deref(), expected);
        assert_eq!(result.byte_segments, vec![bytes.to_vec()]);
        assert!(result.payload_bytes.is_none());
        assert_eq!(
            result.payload_status,
            if expected.is_some() {
                PayloadStatus::TextOnly
            } else {
                PayloadStatus::Unsupported
            }
        );
    }
}

#[test]
fn zxing_mixed_mode_fixtures_preserve_complete_text_and_partial_bytes() {
    let bookmark = r"MEBKM:URL:http\://en.wikipedia.org/wiki/Main_Page;;";
    let bookmark_segments: &[&[u8]] = &[br"http\://en.wikipedia.org/wiki/Main_Page;;"];
    let contact = "Sean Owen\r\nsrowen@google.com\r\n917-364-2918\r\nhttp://awesome-thoughts.com";
    let contact_segments: &[&[u8]] = &[
        b"ean",
        b"wen\r\nsrowen@google",
        b"com\r\n",
        b"\r\nhttp",
        b"awesome",
        b"thoughts",
        b"com",
    ];
    let fixtures = [
        (
            "2.png",
            include_bytes!("fixtures/zxing-qrcode-1/2.png").as_slice(),
            bookmark,
            bookmark_segments,
        ),
        (
            "10.png",
            include_bytes!("fixtures/zxing-qrcode-1/10.png").as_slice(),
            bookmark,
            bookmark_segments,
        ),
        (
            "12.png",
            include_bytes!("fixtures/zxing-qrcode-1/12.png").as_slice(),
            bookmark,
            bookmark_segments,
        ),
        (
            "16.png",
            include_bytes!("fixtures/zxing-qrcode-1/16.png").as_slice(),
            contact,
            contact_segments,
        ),
    ];

    for (name, png, expected, segments) in fixtures {
        let detections = Decoder::default().decode_image(png).unwrap();
        assert_eq!(detections.len(), 1, "{name}");
        let result = &detections[0];
        assert_eq!(result.text.as_deref(), Some(expected), "{name}");
        assert_eq!(result.payload_status, PayloadStatus::TextOnly, "{name}");
        assert!(result.payload_bytes.is_none(), "{name}");
        assert_eq!(result.byte_segments, segments, "{name}");
    }
}

#[test]
fn zxing_alignment_fixtures_decode_as_images_and_packed_frames() {
    let mut decoder = Decoder::default();
    for (png, expected, status) in ALIGNMENT_FIXTURES {
        let image = image::load_from_memory(png).unwrap();
        let rgb = image.to_rgb8();
        let gray = image.to_luma8();
        let rgba = image.into_rgba8();
        let mut bgra = rgba.as_raw().clone();
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }

        let check = |results: Vec<reed_qr_core::Detection>| {
            let [result] = results.as_slice() else {
                panic!("expected one detection, got {}", results.len());
            };
            assert_eq!(result.text.as_deref(), Some(expected));
            assert_eq!(result.payload_status, status);
            match status {
                PayloadStatus::ExactBytes => {
                    assert_eq!(result.payload_bytes.as_deref(), Some(expected.as_bytes()));
                    assert_eq!(result.byte_segments, [expected.as_bytes()]);
                }
                PayloadStatus::TextOnly => {
                    assert!(result.payload_bytes.is_none());
                    assert_eq!(result.byte_segments.len(), 7);
                }
                PayloadStatus::Unsupported => unreachable!(),
            }
        };
        check(decoder.decode_image(png).unwrap());
        for (format, data) in [
            (PixelFormat::Gray8, gray.as_raw().as_slice()),
            (PixelFormat::Rgb24, rgb.as_raw()),
            (PixelFormat::Rgba8, rgba.as_raw()),
            (PixelFormat::Bgra8, &bgra),
        ] {
            check(
                decoder
                    .decode_frame(FrameView {
                        data,
                        width: rgb.width(),
                        height: rgb.height(),
                        row_stride: rgb.width() as usize * format.bytes_per_pixel(),
                        format,
                    })
                    .unwrap(),
            );
        }
    }
}

#[test]
fn alignment_retry_recovers_a_symbol_alongside_a_first_pass_detection() {
    let (missed, expected, _) = ALIGNMENT_FIXTURES[0];
    let missed = image::load_from_memory(missed).unwrap().to_rgb8();
    let control = image::load_from_memory(include_bytes!("fixtures/zxing-qrcode-1/2.png"))
        .unwrap()
        .to_rgb8();
    let mut combined = image::RgbImage::new(missed.width() + control.width(), missed.height());
    image::imageops::replace(&mut combined, &missed, 0, 0);
    image::imageops::replace(&mut combined, &control, i64::from(missed.width()), 0);

    let results = Decoder::default()
        .decode_frame(FrameView {
            data: combined.as_raw(),
            width: combined.width(),
            height: combined.height(),
            row_stride: combined.width() as usize * 3,
            format: PixelFormat::Rgb24,
        })
        .unwrap();
    let mut texts: Vec<_> = results
        .iter()
        .map(|result| result.text.as_deref())
        .collect();
    texts.sort_unstable();
    assert_eq!(
        texts,
        [
            Some(r"MEBKM:URL:http\://en.wikipedia.org/wiki/Main_Page;;"),
            Some(expected)
        ]
    );
}

#[test]
fn finder_and_alignment_patterns_without_valid_codewords_are_an_ordinary_miss() {
    let code = QrCode::with_version(b"CORRUPTED DATA", Version::Normal(3), EcLevel::M).unwrap();
    let mut image = render_qr(&code);
    let function_modules = rxing::qrcode::common::Version::getVersionForNumber(3)
        .unwrap()
        .buildFunctionPattern()
        .unwrap();
    // Keep all QR function modules and erase all data and error-correction modules.
    for y in 0..code.width() as u32 {
        for x in 0..code.width() as u32 {
            if !function_modules.get(x, y) {
                for dy in 0..6 {
                    for dx in 0..6 {
                        image.put_pixel((x + 4) * 6 + dx, (y + 4) * 6 + dy, image::Luma([255]));
                    }
                }
            }
        }
    }
    assert!(decode(&image).is_empty());
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png).unwrap();
    assert!(
        Decoder::default()
            .decode_image(png.get_ref())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn multiple_distinct_symbols_in_one_frame() {
    let left = independent_qr(b"ITEM-ONE", false);
    let right = independent_qr(b"ITEM-TWO", false);
    let mut canvas = GrayImage::from_pixel(
        left.width() + right.width() + 60,
        left.height().max(right.height()) + 40,
        image::Luma([255]),
    );
    image::imageops::replace(&mut canvas, &left, 0, 20);
    image::imageops::replace(&mut canvas, &right, i64::from(left.width() + 60), 20);
    let mut texts: Vec<_> = decode(&canvas).into_iter().filter_map(|r| r.text).collect();
    texts.sort();
    assert_eq!(texts, ["ITEM-ONE", "ITEM-TWO"]);
}

#[test]
fn packed_pixel_formats_honor_row_padding() {
    let image = independent_qr(b"PADDED FRAME", false);
    for format in [
        PixelFormat::Gray8,
        PixelFormat::Rgb24,
        PixelFormat::Rgba8,
        PixelFormat::Bgra8,
    ] {
        let bpp = format.bytes_per_pixel();
        let stride = image.width() as usize * bpp + 7;
        let mut buffer = vec![17; stride * image.height() as usize];
        for y in 0..image.height() as usize {
            for x in 0..image.width() as usize {
                let value = image.get_pixel(x as u32, y as u32)[0];
                buffer[y * stride + x * bpp..y * stride + x * bpp + bpp].fill(value);
                if bpp == 4 {
                    buffer[y * stride + x * bpp + 3] = 255;
                }
            }
        }
        let result = Decoder::default()
            .decode_frame(FrameView {
                data: &buffer,
                width: image.width(),
                height: image.height(),
                row_stride: stride,
                format,
            })
            .unwrap();
        assert_eq!(result[0].text.as_deref(), Some("PADDED FRAME"));
    }
}

#[test]
fn light_on_dark_symbols_decode_in_every_rotation() {
    for text in ["1234567890", "REED QR 2026", "Hello, 世界 🦀"] {
        let mut image = independent_qr(text.as_bytes(), false);
        for _ in 0..4 {
            let expected = decode(&image);
            let results = decode(&inverted(&image));
            assert_eq!(results.len(), 1, "payload {text}");
            assert_eq!(results[0].text.as_deref(), Some(text));
            assert_eq!(results[0].payload_status, expected[0].payload_status);
            assert_landmarks_match(&results[0], &expected[0], 1.0);
            image = image::imageops::rotate90(&image);
        }
    }
}

#[test]
fn light_on_dark_payload_bytes_are_exact_through_images_and_frames() {
    let binary = b"\x00\xff\x80\xc0\xafREED\x00\xfe";
    let image = inverted(&independent_qr(binary, true));
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png).unwrap();
    for results in [
        decode(&image),
        Decoder::default().decode_image(png.get_ref()).unwrap(),
    ] {
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].payload_bytes.as_deref(), Some(binary.as_slice()));
        assert_eq!(results[0].payload_status, PayloadStatus::ExactBytes);
        assert!(results[0].text.is_none());
    }
}

#[test]
fn heavily_noisy_symbols_decode_with_full_size_landmarks() {
    let symbol = independent_qr(b"NOISY FRAME", false);
    // Odd dimensions and an off-center symbol also check the coordinate scaling.
    let mut clean = GrayImage::from_pixel(
        symbol.width() + 41,
        symbol.height() + 23,
        image::Luma([255]),
    );
    image::imageops::replace(&mut clean, &symbol, 33, 14);
    let expected = decode(&clean);
    for seed in 0..8 {
        let results = decode(&add_noise(&clean, 55.0, seed));
        assert_eq!(results.len(), 1, "seed {seed}");
        assert_eq!(results[0].text.as_deref(), Some("NOISY FRAME"));
        assert_landmarks_match(&results[0], &expected[0], 3.0);
    }
}

#[test]
fn noise_without_a_symbol_is_an_ordinary_miss_at_any_size() {
    let sizes = (1..=48)
        .map(|n| (n, n))
        .chain([(1, 200), (200, 1), (41, 83), (320, 240)]);
    for (seed, (width, height)) in sizes.enumerate() {
        let gray = GrayImage::from_pixel(width, height, image::Luma([128]));
        let noisy = add_noise(&gray, 90.0, seed as u64);
        assert!(decode(&noisy).is_empty(), "{width}x{height}");
    }
}

#[test]
fn blank_frame_is_an_ordinary_miss() {
    for value in [0, 128, 255] {
        assert!(decode(&GrayImage::from_pixel(128, 128, image::Luma([value]))).is_empty());
    }
}

#[test]
fn malformed_layouts_and_overflow_are_errors() {
    for (width, height, stride, length) in [
        (0, 4, 4, 16),
        (4, 0, 4, 16),
        (4, 4, 3, 16),
        (4, 4, 4, 15),
        (4, 4, usize::MAX, 16),
    ] {
        let data = vec![255; length];
        let result = Decoder::default().decode_frame(FrameView {
            data: &data,
            width,
            height,
            row_stride: stride,
            format: PixelFormat::Gray8,
        });
        assert!(matches!(result, Err(Error::InvalidFrame(_))));
    }
    assert!(matches!(
        Decoder::default().decode_frame(FrameView {
            data: &[],
            width: u32::MAX,
            height: u32::MAX,
            row_stride: usize::MAX,
            format: PixelFormat::Rgba8,
        }),
        Err(Error::ResourceLimit(_))
    ));
}

#[test]
fn png_and_jpeg_loading_and_dimension_limits() {
    let generated = encode_text("Hello, 世界 🦀", &EncodeOptions::default()).unwrap();
    let png = generated.to_png().unwrap();
    assert_eq!(
        Decoder::default().decode_image(&png).unwrap()[0]
            .text
            .as_deref(),
        Some("Hello, 世界 🦀")
    );
    let image = independent_qr(b"JPEG INPUT", false);
    let mut encoded = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(image)
        .write_to(&mut encoded, ImageFormat::Jpeg)
        .unwrap();
    assert_eq!(
        Decoder::default().decode_image(encoded.get_ref()).unwrap()[0]
            .text
            .as_deref(),
        Some("JPEG INPUT")
    );
    let limits = Limits {
        max_pixels: 4,
        ..Limits::default()
    };
    assert!(matches!(
        Decoder::new(limits).decode_image(&png),
        Err(Error::ResourceLimit(_))
    ));
    assert!(matches!(
        Decoder::default().decode_image(b"not an image"),
        Err(Error::ImageDecode(_))
    ));
    assert!(matches!(
        Decoder::default().decode_image(b"GIF89a"),
        Err(Error::UnsupportedFormat(_))
    ));
}

#[test]
fn generation_preserves_quiet_zone_and_rejects_bad_settings() {
    let options = EncodeOptions::default();
    let image = encode_text("REED QR", &options).unwrap();
    let quiet = options.quiet_zone * options.pixels_per_module;
    for y in 0..quiet {
        assert!(
            image.gray8()
                [y as usize * image.width() as usize..(y as usize + 1) * image.width() as usize]
                .iter()
                .all(|p| *p == 255)
        );
    }
    assert!(matches!(encode_text("", &options), Err(Error::Encode(_))));
    assert!(matches!(
        encode_text(
            "REED",
            &EncodeOptions {
                pixels_per_module: 0,
                ..options.clone()
            }
        ),
        Err(Error::Encode(_))
    ));
    assert!(matches!(
        encode_text(
            "REED",
            &EncodeOptions {
                quiet_zone: 3,
                ..options.clone()
            }
        ),
        Err(Error::Encode(_))
    ));
    assert!(matches!(
        encode_text(
            "REED",
            &EncodeOptions {
                pixels_per_module: u32::MAX,
                ..options
            }
        ),
        Err(Error::ResourceLimit(_))
    ));
}

#[test]
fn undeclared_shift_jis_with_a_run_of_kana_is_read_and_keeps_its_bytes() {
    for (bytes, expected) in [
        (
            b"\x82\xb1\x82\xf1\x82\xc9\x82\xbf\x82\xcd\x90\xa2\x8a\x45".as_slice(),
            "こんにちは世界",
        ),
        (
            b"Google \x83\x82\x83\x6f\x83\x43\x83\x8b",
            "Google モバイル",
        ),
    ] {
        let result = decode(&independent_qr(bytes, true)).remove(0);
        assert_eq!(result.text.as_deref(), Some(expected));
        assert_eq!(result.payload_bytes.as_deref(), Some(bytes));
        assert_eq!(result.payload_status, PayloadStatus::ExactBytes);
    }
}

#[test]
fn undeclared_text_in_other_legacy_encodings_is_not_guessed() {
    for (encoding, bytes) in [
        ("ISO 8859-1", b"Gr\xf6\xdfe caf\xe9".as_slice()),
        ("windows-1252", b"it\x92s \x93fine\x94"),
        ("windows-1251", b"\xcf\xf0\xe8\xe2\xe5\xf2"),
        ("ISO 8859-7", b"\xca\xe1\xeb\xe7\xec\xdd\xf1\xe1"),
        ("KOI8-R", b"\xf0\xd2\xc9\xd7\xc5\xd4 \xcd\xc9\xd2"),
        ("GBK", b"\xc4\xe3\xba\xc3\xa3\xac\xca\xc0\xbd\xe7"),
        ("Big5", b"\xa7A\xa6n\xa5@\xac\xc9"),
        ("EUC-KR", b"\xbe\xc8\xb3\xe7\xc7\xcf\xbc\xbc\xbf\xe4"),
        ("EUC-JP", b"\xa4\xb3\xa4\xf3\xa4\xcb\xa4\xc1\xa4\xcf"),
        // These are also valid Shift_JIS.
        ("GBK or Shift_JIS: 偁 or あ", b"\x82\xa0"),
        ("GBK: 平安", b"\xc6\xbd\xb0\xb2"),
        ("GBK: 茶叶", b"\xb2\xe8\xd2\xb6"),
        ("EUC-KR: 제품", b"\xc1\xa6\xc7\xb0"),
        ("EUC-JP: 名前", b"\xcc\xbe\xc1\xb0"),
        (
            "GBK or Shift_JIS: 棉晦草 or ﾃﾞｻﾞｲﾝ",
            b"\xc3\xde\xbb\xde\xb2\xdd",
        ),
    ] {
        let result = decode(&independent_qr(bytes, true)).remove(0);
        assert_eq!(result.text, None, "{encoding}");
        assert_eq!(result.payload_bytes.as_deref(), Some(bytes), "{encoding}");
        assert_eq!(result.payload_status, PayloadStatus::ExactBytes);
    }
}

#[test]
fn declared_character_sets_are_decoded_strictly() {
    for (eci, bytes, expected) in [
        (3, b"caf\xe9".as_slice(), Some("café")),
        (3, b"\xff\xfe\xe9", Some("ÿþé")),
        (20, b"\x93\x8c\x8b\x9e", Some("東京")),
        (26, "世界".as_bytes(), Some("世界")),
        (26, b"\xff\xfe", None),
        (25, b"\x00A\xd8\x3d\xde\x00", Some("A😀")),
        (25, b"\xfe\xff\x00A", Some("A")),
        (25, b"\xff\xfeA\x00", None),
        (25, b"\xef\xbb\xbfABC", Some("\u{efbb}\u{bf41}\u{4243}")),
        (25, b"\x00A\x00", None),
        (25, b"\x00A\xd8\x3d", None),
        (25, b"\xde\x00\x00A", None),
        (33, b"A\x00\x3d\xd8\x00\xde", Some("A😀")),
        (33, b"\xfe\xff\x00A", None),
        (33, b"A", None),
        (34, b"\x00\x00\x00A\x00\x01\xf6\x00", Some("A😀")),
        (34, b"\x00\x00\x00AX", None),
        (34, b"\x00", None),
        (34, b"\x00\x11\x00\x00", None),
        (34, b"\x00\x00\xd8\x00", None),
        (35, b"A\x00\x00\x00", Some("A")),
        (35, b"A\x00\x00\x00X", None),
    ] {
        let mut bits = Bits::new(Version::Normal(3));
        bits.push_eci_designator(eci).unwrap();
        bits.push_byte_data(bytes).unwrap();
        bits.push_terminator(EcLevel::M).unwrap();
        let code = QrCode::with_bits(bits, EcLevel::M).unwrap();
        let result = decode(&render_qr(&code)).remove(0);
        assert_eq!(result.text.as_deref(), expected, "ECI {eci}");
        assert_eq!(result.payload_bytes.as_deref(), Some(bytes), "ECI {eci}");
    }
}

#[test]
fn kanji_and_hanzi_modes_are_read_alongside_byte_segments() {
    let mut bits = Bits::new(Version::Normal(3));
    bits.push_kanji_data(b"\x93\x8c\x8b\x9e").unwrap();
    bits.push_byte_data(b"\x83\x65\x83\x58\x83\x67").unwrap();
    bits.push_terminator(EcLevel::M).unwrap();
    let kanji = render_qr(&QrCode::with_bits(bits, EcLevel::M).unwrap());
    // Byte mode "A:", then Hanzi mode, subset 1, with 中国 (GB 2312 D6D0 B9FA).
    let hanzi = raw_qr(&[
        (0b0100, 4),
        (2, 8),
        (0x413a, 16),
        (0b1101, 4),
        (1, 4),
        (2, 8),
        ((0xd6 - 0xa6) * 0x60 + (0xd0 - 0xa1), 13),
        ((0xb9 - 0xa6) * 0x60 + (0xfa - 0xa1), 13),
        (0, 4),
    ]);
    for (image, text, segment) in [
        (kanji, "東京テスト", b"\x83\x65\x83\x58\x83\x67".as_slice()),
        (hanzi, "A:中国", b"A:"),
    ] {
        let result = decode(&image).remove(0);
        assert_eq!(result.text.as_deref(), Some(text));
        assert_eq!(result.byte_segments, [segment]);
        assert!(result.payload_bytes.is_none());
        assert_eq!(result.payload_status, PayloadStatus::TextOnly);
    }
}

#[test]
fn kanji_mode_does_not_decide_how_undeclared_bytes_are_read() {
    // The bytes are "é" in UTF-8 and "ﾃｩ" in Shift_JIS.
    let bytes = b"\xc3\xa9";
    let mut bits = Bits::new(Version::Normal(3));
    bits.push_kanji_data(b"\x93\x8c\x8b\x9e").unwrap();
    bits.push_byte_data(bytes).unwrap();
    bits.push_terminator(EcLevel::M).unwrap();
    let code = QrCode::with_bits(bits, EcLevel::M).unwrap();
    let result = decode(&render_qr(&code)).remove(0);
    assert_eq!(result.text, None);
    assert_eq!(result.byte_segments, [bytes]);
    assert_eq!(result.payload_status, PayloadStatus::Unsupported);
}

#[test]
fn symbols_without_byte_segments_return_all_of_their_text_or_none() {
    let numeric = [(0b0001, 4), (4, 10), (123, 10), (4, 4)];
    let kanji = |code: u32| {
        let offset = code - 0x8140;
        let value = (offset >> 8) * 0xc0 + (offset & 0xff);
        [(0b1000, 4), (1, 8), (value, 13)]
    };
    let hanzi = |code: u32| {
        let offset = code - if code < 0xb000 { 0xa1a1 } else { 0xa6a1 };
        let value = (offset >> 8) * 0x60 + (offset & 0xff);
        [(0b1101, 4), (1, 4), (1, 8), (value, 13)]
    };
    // 0x817f in Shift_JIS and 0xd6ff in GB 2312 are not characters.
    for (fields, expected) in [
        (numeric.to_vec(), Some("1234")),
        ([&numeric[..], &kanji(0x938c)].concat(), Some("1234東")),
        ([&numeric[..], &kanji(0x817f)].concat(), None),
        (kanji(0x817f).to_vec(), None),
        ([&hanzi(0xd6d0)[..], &numeric].concat(), Some("中1234")),
        ([&numeric[..], &hanzi(0xd6ff)].concat(), None),
        (hanzi(0xd6ff).to_vec(), None),
    ] {
        let result = decode(&raw_qr(&fields)).remove(0);
        assert_eq!(result.text.as_deref(), expected, "{fields:?}");
        assert!(result.payload_bytes.is_none() && result.byte_segments.is_empty());
        assert_eq!(
            result.payload_status,
            if expected.is_some() {
                PayloadStatus::TextOnly
            } else {
                PayloadStatus::Unsupported
            }
        );
    }
}

#[test]
fn gs1_and_structured_append_symbols_are_not_presented_as_plain_payloads() {
    let digits = [(0b0001, 4), (2, 10), (10, 7)];
    // "AB%C" in alphanumeric mode.
    let characters = [(0b0010, 4), (4, 9), (10 * 45 + 11, 11), (38 * 45 + 12, 11)];
    let gs1 = [(0b0101, 4)];
    let part_of_two = [(0b0011, 4), (0x01, 8), (0, 8)];
    let bytes = [(0b0100, 4), (1, 8), (0x41, 8)];
    for (fields, expected) in [
        ([&digits[..], &characters].concat(), Some("10AB%C")),
        // The percent sign separates the fields of GS1 data.
        (
            [&gs1[..], &digits, &characters].concat(),
            Some("10AB\u{1d}C"),
        ),
        ([&gs1[..], &digits, &bytes].concat(), None),
        ([&part_of_two[..], &digits].concat(), None),
    ] {
        let result = decode(&raw_qr(&fields)).remove(0);
        assert_eq!(result.text.as_deref(), expected, "{fields:?}");
        assert!(result.payload_bytes.is_none());
    }
}

#[test]
fn the_smallest_symbols_are_not_corrected_beyond_the_limits_of_the_standard() {
    for (version, level, limit) in [
        (1, EcLevel::L, 2),
        (1, EcLevel::M, 4),
        (2, EcLevel::L, 4),
        // Every correction that is possible is also allowed.
        (1, EcLevel::Q, 6),
    ] {
        let code = QrCode::with_version(b"LIMIT", Version::Normal(version), level).unwrap();
        let (modules, last) = (code.width(), code.width() - 1);
        // One module in each of the codewords in the last three pairs of columns.
        let rows = (0..(modules - 9) / 4).map(|index| last - 4 * index);
        let damaged: Vec<_> = [last, last - 2, last - 4]
            .into_iter()
            .flat_map(|x| rows.clone().map(move |y| (x, y)))
            .collect();
        for (errors, expected) in [(limit, Some("LIMIT")), (limit + 1, None)] {
            let mut colors = code.to_colors();
            for &(x, y) in damaged.iter().take(errors) {
                colors[y * modules + x] = !colors[y * modules + x];
            }
            let image = render_modules(&colors, modules);
            let mirrored = image::imageops::flip_horizontal(&image);
            for image in [image, mirrored] {
                let texts: Vec<_> = decode(&image).into_iter().map(|r| r.text).collect();
                let expected: Vec<_> = expected.iter().map(|t| Some(t.to_string())).collect();
                assert_eq!(texts, expected, "{version} {level:?}, {errors} errors");
            }
        }
    }
}

#[test]
fn a_symbol_with_an_undefined_mode_does_not_hide_its_neighbor() {
    let undefined = raw_qr(&[(0b1100, 4), (0, 8)]);
    assert!(decode(&undefined).is_empty());

    let readable = independent_qr(b"NEIGHBOR", false);
    let mut frame = GrayImage::from_pixel(
        undefined.width() + readable.width(),
        undefined.height().max(readable.height()),
        image::Luma([255]),
    );
    image::imageops::replace(&mut frame, &undefined, 0, 0);
    image::imageops::replace(&mut frame, &readable, i64::from(undefined.width()), 0);
    let results = decode(&frame);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].text.as_deref(), Some("NEIGHBOR"));
}

fn dense_symbol() -> (GrayImage, &'static str) {
    let text = "https://example.com/a/print/on/creased/paper?item=2026&copy=0042";
    let code = QrCode::with_version(text, Version::Normal(6), EcLevel::L).unwrap();
    (render_qr(&code), text)
}

#[test]
fn bent_symbols_are_read_with_landmarks_on_the_bent_surface() {
    let (image, text) = dense_symbol();
    let flat = decode(&image).remove(0);
    for (amplitude, wavelength) in [
        (2.0, 150.0),
        (5.0, 150.0),
        (6.0, 200.0),
        (8.0, 250.0),
        (12.0, 400.0),
    ] {
        let bent = remap(&image, |x, y| wave(x, y, amplitude, wavelength));
        for image in [inverted(&bent), bent] {
            let results = decode(&image);
            assert_eq!(results.len(), 1, "{amplitude} px over {wavelength} px");
            assert_eq!(results[0].text.as_deref(), Some(text));
            assert_eq!(results[0].landmarks.len(), 4);
            for (actual, expected) in results[0].landmarks.iter().zip(&flat.landmarks) {
                let (x, y) = wave(actual.x, actual.y, amplitude, wavelength);
                assert_eq!(actual.kind, expected.kind);
                assert!(
                    (x - expected.x).hypot(y - expected.y) < 3.0,
                    "{actual:?} is off the surface at {amplitude} px over {wavelength} px"
                );
            }
        }
    }
}

#[test]
fn blurred_symbols_are_read() {
    let (image, text) = dense_symbol();
    // The standard deviation is over half the width of a module.
    let blurred = image::imageops::blur(&image, 3.4);
    for image in [inverted(&blurred), blurred] {
        let results = decode(&image);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].text.as_deref(), Some(text));
    }
}

// Opposite sides differ clearly in length.
fn tilted_symbol() -> (GrayImage, &'static str) {
    let (symbol, text) = dense_symbol();
    let side = symbol.width() as f32;
    let outline = [(20.0, 20.0), (251.0, 24.0), (205.0, 227.0), (18.0, 190.0)];
    let to_symbol = PerspectiveTransform::quadrilateralToQuadrilateral(
        Quadrilateral::from(outline.map(|(x, y)| rxing::point(x, y))),
        Quadrilateral::rectangle_from_xy(0.0, side, 0.0, side, None),
    )
    .unwrap();
    let tilted = remap(&symbol, |x, y| {
        let point = to_symbol.transform_point(rxing::point(x + 0.5, y + 0.5));
        (point.x - 0.5, point.y - 0.5)
    });
    (tilted, text)
}

#[test]
fn strongly_tilted_symbols_are_read() {
    let (tilted, text) = tilted_symbol();
    for image in [image::imageops::rotate90(&tilted), tilted] {
        let results = decode(&image);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].text.as_deref(), Some(text));
    }
}

#[test]
fn tilted_symbols_are_read_beside_other_symbols_and_false_finder_patterns() {
    let (tilted, text) = tilted_symbol();
    let neighbor = independent_qr(b"NEIGHBOR", false);
    // The top left finder pattern and its quiet zone.
    let finder = image::imageops::crop_imm(&neighbor, 0, 0, 12 * 6, 12 * 6).to_image();
    for (other, expected) in [(&neighbor, vec!["NEIGHBOR", text]), (&finder, vec![text])] {
        let mut frame = GrayImage::from_pixel(640, 480, image::Luma([255]));
        image::imageops::replace(&mut frame, &tilted, 0, 0);
        image::imageops::replace(&mut frame, other, 400, 200);
        let mut texts: Vec<_> = decode(&frame).into_iter().filter_map(|r| r.text).collect();
        texts.sort();
        assert_eq!(texts, expected);
    }
}

#[test]
fn several_bent_symbols_in_one_frame_are_read() {
    let label = |index: i64| format!("BENT LABEL {index} {}", "0123456789".repeat(4));
    let mut frame = GrayImage::from_pixel(920, 920, image::Luma([255]));
    for index in 0..4 {
        let code = QrCode::with_version(label(index), Version::Normal(12), EcLevel::M).unwrap();
        let symbol = remap(&render_qr(&code), |x, y| wave(x, y, 5.0, 250.0));
        image::imageops::replace(&mut frame, &symbol, index % 2 * 460, index / 2 * 460);
    }
    let mut texts: Vec<_> = decode(&frame).into_iter().filter_map(|r| r.text).collect();
    texts.sort();
    assert_eq!(texts, (0..4).map(label).collect::<Vec<_>>());
}

#[test]
fn another_size_is_tried_when_the_likeliest_one_cannot_be_decoded() {
    // Its size is estimated as 25 modules first. It has 29.
    let png = include_bytes!("fixtures/generated/creased-and-blurred.png");
    let image = image::load_from_memory(png).unwrap().to_luma8();
    let results = decode(&image);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].text.as_deref(), Some("ljrpzth719gy76jj"));
}

#[test]
fn every_symbol_on_a_sheet_is_read() {
    let (columns, rows) = (9, 6);
    let label = |index: u32| format!("LABEL {index:04}");
    let tile = independent_qr(label(0).as_bytes(), false).width();
    let mut sheet = GrayImage::new(columns * tile, rows * tile);
    for index in 0..columns * rows {
        image::imageops::replace(
            &mut sheet,
            &independent_qr(label(index).as_bytes(), false),
            i64::from(index % columns * tile),
            i64::from(index / columns * tile),
        );
    }
    for sheet in [inverted(&sheet), sheet] {
        let mut texts: Vec<_> = decode(&sheet).into_iter().filter_map(|r| r.text).collect();
        texts.sort();
        assert_eq!(texts, (0..columns * rows).map(label).collect::<Vec<_>>());
    }
}
