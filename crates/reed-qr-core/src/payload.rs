use rxing::{
    common::{BitSource, CharacterSet, Eci},
    qrcode::common::{Mode, Version},
};

const ALPHANUMERIC: &[u8; 45] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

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

/// Reads the error-corrected codewords of a symbol with byte segments.
///
/// Returns `None` if they do not match `segments` or use a mode, such as FNC1,
/// whose content is more than its characters.
pub(crate) fn read(raw: &[u8], version: u32, segments: &[Vec<u8>]) -> Option<Payload> {
    let parts = parse(raw, version)?;
    let bytes = parts.iter().filter_map(|part| match part {
        Part::Bytes(bytes, _) => Some(bytes),
        _ => None,
    });
    if segments.is_empty() || !bytes.eq(segments) {
        return None;
    }
    let is_bytes = parts.len() == segments.len();
    let has_kanji = parts.iter().any(|part| matches!(part, Part::Kanji(_)));
    let text = if is_bytes
        && parts
            .iter()
            .all(|part| matches!(part, Part::Bytes(_, None)))
    {
        // Segments can split a character, so read them together.
        undeclared_text(segments.concat())
    } else {
        parts
            .into_iter()
            .map(|part| part_text(part, has_kanji))
            .collect()
    };
    Some(Payload { is_bytes, text })
}

fn parse(raw: &[u8], version: u32) -> Option<Vec<Part>> {
    let version = Version::getVersionForNumber(version).ok()?;
    let mut bits = BitSource::new(raw);
    let mut eci = None;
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
            Mode::ALPHANUMERIC => Part::Characters(alphanumeric(&mut bits, count)?),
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

fn part_text(part: Part, has_kanji: bool) -> Option<String> {
    match part {
        Part::Characters(text) => Some(text),
        Part::Kanji(bytes) => decode_as(CharacterSet::Shift_JIS, &bytes),
        Part::Hanzi(bytes) => decode_as(CharacterSet::GB2312, &bytes),
        Part::Bytes(bytes, Some(eci)) => match CharacterSet::from(Eci::from(eci)) {
            CharacterSet::Unknown | CharacterSet::Binary => None,
            charset => decode_as(charset, &bytes),
        },
        Part::Bytes(bytes, None) if bytes.is_ascii() => String::from_utf8(bytes).ok(),
        // Kanji mode elsewhere in the symbol points to Shift_JIS.
        Part::Bytes(bytes, None) if has_kanji => shift_jis(&bytes).map(|(text, _)| text),
        Part::Bytes(_, None) => None,
    }
}

/// Decodes strictly. The library treats leading bytes that look like a Unicode
/// byte order mark as one, whatever the character set, so they are kept away from
/// the start.
fn decode_as(charset: CharacterSet, bytes: &[u8]) -> Option<String> {
    match charset {
        CharacterSet::UTF8 => String::from_utf8(bytes.to_vec()).ok(),
        CharacterSet::UTF16BE
        | CharacterSet::UTF16LE
        | CharacterSet::UTF32BE
        | CharacterSet::UTF32LE => charset.decode(bytes).ok(),
        _ => {
            let mut text = charset.decode(&[b" ", bytes].concat()).ok()?;
            text.remove(0);
            Some(text)
        }
    }
}

/// Reads bytes without a declared character set as UTF-8 or, if the content is
/// clearly Japanese, Shift_JIS. Other legacy encodings cannot be told apart.
fn undeclared_text(bytes: Vec<u8>) -> Option<String> {
    String::from_utf8(bytes).map_or_else(
        |error| {
            let (text, is_distinctive) = shift_jis(error.as_bytes())?;
            is_distinctive.then_some(text)
        },
        Some,
    )
}

/// Decodes well-formed Shift_JIS. The flag tells whether the content is
/// unlikely to be valid by accident in another encoding.
fn shift_jis(bytes: &[u8]) -> Option<(String, bool)> {
    let text = decode_as(CharacterSet::Shift_JIS, bytes)?;
    let mut distinctive = false;
    let mut previous = ' ';
    let mut half_width_run = 0;
    let mut marks = 0;
    for character in text.chars() {
        let fits = match character {
            // Unassigned and user-defined codes.
            '\u{80}' | '\u{e000}'..='\u{f8ff}' => false,
            // Half-width voicing marks follow only the kana that take them.
            'ﾞ' => matches!(previous, 'ｳ' | 'ｶ'..='ﾄ' | 'ﾊ'..='ﾎ'),
            'ﾟ' => matches!(previous, 'ﾊ'..='ﾎ'),
            // Small kana and the long vowel mark cannot start a word.
            'ｧ'..='ｰ' => matches!(previous, 'ｦ'..='ﾟ'),
            _ => true,
        };
        if !fits {
            return None;
        }
        if matches!(character, 'ｦ'..='ﾟ') {
            half_width_run += 1;
            marks += u32::from(matches!(character, 'ﾞ' | 'ﾟ' | 'ｰ'));
            distinctive |= half_width_run >= 3 && marks > 0;
        } else {
            half_width_run = 0;
            marks = 0;
        }
        distinctive |= matches!(character, 'ぁ'..='ゖ' | 'ァ'..='ヺ');
        previous = character;
    }
    Some((text, distinctive || has_double_byte_run(bytes)))
}

/// Looks for two adjacent characters with lead bytes that are control codes in
/// ISO 8859 and unused in the common Chinese and Korean encodings.
fn has_double_byte_run(bytes: &[u8]) -> bool {
    let mut run = 0;
    let mut rest = bytes.iter();
    while let Some(byte) = rest.next() {
        match byte {
            0x81..=0x9f => {
                run += 1;
                if run == 2 {
                    return true;
                }
                rest.next();
            }
            0xe0..=0xfc => {
                run = 0;
                rest.next();
            }
            _ => run = 0,
        }
    }
    false
}
