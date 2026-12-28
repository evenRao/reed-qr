use rxing::{
    common::{BitSource, CharacterSet, Eci},
    qrcode::common::{Mode, Version},
};

const ALPHANUMERIC: &[u8; 45] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";
// Kana in a row that identify Shift_JIS.
const MIN_KANA_RUN: usize = 3;

pub(crate) struct Payload {
    /// The byte segments are the whole payload.
    pub(crate) is_bytes: bool,
    pub(crate) text: Option<String>,
}

enum Part {
    /// Numeric or alphanumeric characters.
    Characters(String),
    /// Kanji mode is defined as Shift_JIS.
    Kanji(Vec<u8>),
    /// Hanzi mode, from the Chinese edition of the standard, is GB 2312.
    Hanzi(Vec<u8>),
    Bytes(Vec<u8>, Option<u32>),
}

/// Reads the error-corrected codewords of a symbol.
///
/// Returns `None` if they are malformed, do not match `segments`, or combine FNC1
/// with bytes. The text is missing if any part of it cannot be read reliably.
pub(crate) fn read(raw: &[u8], version: u32, segments: &[Vec<u8>]) -> Option<Payload> {
    let parts = parse(raw, version)?;
    let bytes = parts.iter().filter_map(|part| match part {
        Part::Bytes(bytes, _) => Some(bytes),
        _ => None,
    });
    if !bytes.eq(segments) {
        return None;
    }
    let is_bytes = !segments.is_empty() && parts.len() == segments.len();
    let text = if is_bytes
        && parts
            .iter()
            .all(|part| matches!(part, Part::Bytes(_, None)))
    {
        // Segments can split a character, so read them together.
        undeclared_text(segments.concat())
    } else {
        parts.into_iter().map(part_text).collect()
    };
    Some(Payload { is_bytes, text })
}

fn parse(raw: &[u8], version: u32) -> Option<Vec<Part>> {
    let version = Version::getVersionForNumber(version).ok()?;
    let mut bits = BitSource::new(raw);
    let mut eci = None;
    let mut has_separators = false;
    let mut parts = Vec::new();
    while bits.available() >= 4 {
        let mode = Mode::forBits(bits.readBits(4).ok()? as u8).ok()?;
        match mode {
            Mode::TERMINATOR => break,
            Mode::ECI => {
                let first = bits.readBits(8).ok()?;
                eci = Some(match first {
                    0..=127 => first,
                    128..=191 => ((first & 0x3f) << 8) | bits.readBits(8).ok()?,
                    192..=223 => ((first & 0x1f) << 16) | bits.readBits(16).ok()?,
                    _ => return None,
                });
                continue;
            }
            // GS1 data. The mark belongs at the start.
            Mode::FNC1_FIRST_POSITION if parts.is_empty() => {
                has_separators = true;
                continue;
            }
            // Bytes in GS1 data are rare, and their meaning is not certain.
            Mode::BYTE if has_separators => return None,
            Mode::NUMERIC | Mode::ALPHANUMERIC | Mode::BYTE | Mode::KANJI => {}
            // The only defined subset is GB 2312.
            Mode::HANZI if bits.readBits(4).ok()? == 1 => {}
            _ => return None,
        }
        let count = bits
            .readBits(mode.getCharacterCountBits(version).into())
            .ok()? as usize;
        parts.push(match mode {
            Mode::NUMERIC => Part::Characters(numeric(&mut bits, count)?),
            Mode::ALPHANUMERIC => {
                let text = alphanumeric(&mut bits, count)?;
                Part::Characters(if has_separators {
                    // A single percent sign stands for the separator, a double one for itself.
                    text.replace("%%", "\0")
                        .replace('%', "\x1d")
                        .replace('\0', "%")
                } else {
                    text
                })
            }
            Mode::KANJI => Part::Kanji(double_bytes(&mut bits, count, 0xc0, [0x8140, 0xc140])?),
            Mode::HANZI => Part::Hanzi(double_bytes(&mut bits, count, 0x60, [0xa1a1, 0xa6a1])?),
            _ => {
                let bytes = (0..count).map(|_| Some(bits.readBits(8).ok()? as u8));
                Part::Bytes(bytes.collect::<Option<_>>()?, eci)
            }
        });
    }
    Some(parts)
}

fn numeric(bits: &mut BitSource, mut count: usize) -> Option<String> {
    let mut text = String::with_capacity(count);
    while count > 0 {
        let digits = count.min(3);
        let value = bits.readBits([4, 7, 10][digits - 1]).ok()?;
        let group = format!("{value:0digits$}");
        if group.len() != digits {
            return None;
        }
        text.push_str(&group);
        count -= digits;
    }
    Some(text)
}

fn alphanumeric(bits: &mut BitSource, count: usize) -> Option<String> {
    let character = |value: u32| ALPHANUMERIC.get(value as usize).map(|&c| char::from(c));
    let mut text = String::with_capacity(count);
    for _ in 0..count / 2 {
        let pair = bits.readBits(11).ok()?;
        text.push(character(pair / 45)?);
        text.push(character(pair % 45)?);
    }
    if count % 2 == 1 {
        text.push(character(bits.readBits(6).ok()?)?);
    }
    Some(text)
}

/// Unpacks two-byte characters stored in 13 bits each. The code space has a gap,
/// so characters after it use the second offset.
fn double_bytes(
    bits: &mut BitSource,
    count: usize,
    trail_bytes: u32,
    [before_gap, after_gap]: [u32; 2],
) -> Option<Vec<u8>> {
    let gap = if trail_bytes == 0xc0 { 0x1f00 } else { 0x0a00 };
    let mut bytes = Vec::with_capacity(count * 2);
    for _ in 0..count {
        let value = bits.readBits(13).ok()?;
        let code = ((value / trail_bytes) << 8) | (value % trail_bytes);
        let code = code + if code < gap { before_gap } else { after_gap };
        bytes.extend((code as u16).to_be_bytes());
    }
    Some(bytes)
}

fn part_text(part: Part) -> Option<String> {
    match part {
        Part::Characters(text) => Some(text),
        Part::Kanji(bytes) => decode_as(CharacterSet::Shift_JIS, &bytes),
        Part::Hanzi(bytes) => decode_as(CharacterSet::GB2312, &bytes),
        Part::Bytes(bytes, Some(eci)) => match CharacterSet::from(Eci::from(eci)) {
            CharacterSet::Unknown | CharacterSet::Binary => None,
            charset => decode_as(charset, &bytes),
        },
        Part::Bytes(bytes, None) if bytes.is_ascii() => String::from_utf8(bytes).ok(),
        // Too little evidence for UTF-8, which is only one of the common choices here.
        Part::Bytes(bytes, None) => kana_text(&bytes),
    }
}

/// Decodes strictly in the given character set.
fn decode_as(charset: CharacterSet, bytes: &[u8]) -> Option<String> {
    match charset {
        CharacterSet::UTF8 => String::from_utf8(bytes.to_vec()).ok(),
        CharacterSet::UTF16BE => utf16(bytes, u16::from_be_bytes),
        CharacterSet::UTF16LE => utf16(bytes, u16::from_le_bytes),
        CharacterSet::UTF32BE => utf32(bytes, u32::from_be_bytes),
        CharacterSet::UTF32LE => utf32(bytes, u32::from_le_bytes),
        _ => {
            // The library obeys a leading Unicode byte order mark whatever the character
            // set, so bytes that look like one are kept away from the start.
            let mut text = charset.decode(&[b" ", bytes].concat()).ok()?;
            text.remove(0);
            Some(text)
        }
    }
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> Option<String> {
    let (pairs, rest) = bytes.as_chunks();
    let units = pairs.iter().map(|&pair| unit(pair));
    let text: String = char::decode_utf16(units).collect::<Result<_, _>>().ok()?;
    // A byte order mark is dropped, unless it contradicts the declared order.
    if !rest.is_empty() || text.starts_with('\u{fffe}') {
        return None;
    }
    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

fn utf32(bytes: &[u8], unit: fn([u8; 4]) -> u32) -> Option<String> {
    let (groups, rest) = bytes.as_chunks();
    let text = groups.iter().map(|&group| char::from_u32(unit(group)));
    let text = text.collect::<Option<_>>()?;
    rest.is_empty().then_some(text)
}

/// Reads bytes without a declared character set as UTF-8 or, if they contain a run
/// of kana, as Shift_JIS.
///
/// Other content is not guessed, because the same bytes are ordinary words in more
/// than one legacy encoding.
fn undeclared_text(bytes: Vec<u8>) -> Option<String> {
    String::from_utf8(bytes).map_or_else(|error| kana_text(error.as_bytes()), Some)
}

/// Decodes Shift_JIS with several full-width kana in a row. Their first bytes are
/// unused in Big5 and EUC, and stand for rare characters in GBK.
fn kana_text(bytes: &[u8]) -> Option<String> {
    let text = decode_as(CharacterSet::Shift_JIS, bytes)?;
    // Unassigned and user-defined codes.
    if text.contains(|c| matches!(c, '\u{80}' | '\u{e000}'..='\u{f8ff}')) {
        return None;
    }
    let is_kana = |c: &char| matches!(c, 'ぁ'..='ゖ' | 'ァ'..='ヶ' | 'ー');
    let characters: Vec<_> = text.chars().collect();
    characters
        .windows(MIN_KANA_RUN)
        .any(|run| run.iter().all(is_kana))
        .then_some(text)
}
