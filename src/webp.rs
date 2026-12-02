//! A walk through a lossless WebP bitstream up to its pixels, to count the memory the decoder
//! takes for its Huffman codes before the decoder runs.
//!
//! The `image-webp` decoder builds every Huffman code a lossless stream lists, and the number of
//! codes comes from the stream, outside the allocation limit. This reads the stream as the
//! decoder does: its transforms, colour cache and entropy image, and each code, and adds up the
//! bytes of the tables the decoder would build for them. It stops before the pixels.

// Symbols become bytes and indexes as the decoder makes them, with the same truncation.
#![allow(clippy::cast_possible_truncation)]

use crate::Error;

const CODE_LENGTH_CODE_ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// The sizes of the five alphabets of a group of codes: green and lengths, red, blue, alpha, and
/// distances. A colour cache adds to the first.
const ALPHABET_SIZES: [u32; 5] = [256 + 24, 256, 256, 256, 40];

/// The decoder's table bits: longer codes go in a second table.
const PRIMARY_TABLE_BITS: u32 = 10;

/// The bytes the decoder keeps for each code besides its tables: the code itself, counted twice
/// for the growth of the list that holds it.
const CODE_BYTES: u64 = 2 * 56;

#[rustfmt::skip]
const DISTANCE_MAP: [(i8, i8); 120] = [
    (0, 1),  (1, 0),  (1, 1),  (-1, 1), (0, 2),  (2, 0),  (1, 2),  (-1, 2),
    (2, 1),  (-2, 1), (2, 2),  (-2, 2), (0, 3),  (3, 0),  (1, 3),  (-1, 3),
    (3, 1),  (-3, 1), (2, 3),  (-2, 3), (3, 2),  (-3, 2), (0, 4),  (4, 0),
    (1, 4),  (-1, 4), (4, 1),  (-4, 1), (3, 3),  (-3, 3), (2, 4),  (-2, 4),
    (4, 2),  (-4, 2), (0, 5),  (3, 4),  (-3, 4), (4, 3),  (-4, 3), (5, 0),
    (1, 5),  (-1, 5), (5, 1),  (-5, 1), (2, 5),  (-2, 5), (5, 2),  (-5, 2),
    (4, 4),  (-4, 4), (3, 5),  (-3, 5), (5, 3),  (-5, 3), (0, 6),  (6, 0),
    (1, 6),  (-1, 6), (6, 1),  (-6, 1), (2, 6),  (-2, 6), (6, 2),  (-6, 2),
    (4, 5),  (-4, 5), (5, 4),  (-5, 4), (3, 6),  (-3, 6), (6, 3),  (-6, 3),
    (0, 7),  (7, 0),  (1, 7),  (-1, 7), (5, 5),  (-5, 5), (7, 1),  (-7, 1),
    (4, 6),  (-4, 6), (6, 4),  (-6, 4), (2, 7),  (-2, 7), (7, 2),  (-7, 2),
    (3, 7),  (-3, 7), (7, 3),  (-7, 3), (5, 6),  (-5, 6), (6, 5),  (-6, 5),
    (8, 0),  (4, 7),  (-4, 7), (7, 4),  (-7, 4), (8, 1),  (8, 2),  (6, 6),
    (-6, 6), (8, 3),  (5, 7),  (-5, 7), (7, 5),  (-7, 5), (8, 4),  (6, 7),
    (-6, 7), (7, 6),  (-7, 6), (8, 5),  (7, 7),  (-7, 7), (8, 6),  (8, 7)
];

/// The bytes the decoder would take for the Huffman codes of a lossless stream of `size`. `header`
/// is whether the stream starts with its own header, as a `VP8L` chunk does and an `ALPH` chunk
/// doesn't.
pub(crate) fn huffman_bytes(stream: &[u8], size: (u32, u32), header: bool) -> Result<u64, Error> {
    walk(
        &mut Bits {
            bytes: stream,
            position: 0,
        },
        size,
        header,
    )
    .ok_or_else(|| Error::Decode("the lossless WebP stream is malformed".to_owned()))
}

fn walk(bits: &mut Bits<'_>, (width, height): (u32, u32), header: bool) -> Option<u64> {
    if header {
        let signature = bits.read(8)?;
        let stream_size = (bits.read(14)? + 1, bits.read(14)? + 1);
        bits.read(1)?;
        if signature != 0x2f || stream_size != (width, height) || bits.read(3)? != 0 {
            return None;
        }
    }

    // The transforms, each at most once, and the images some of them hold.
    let mut bytes = 0;
    let mut transformed_width = width;
    let mut seen = [false; 4];
    while bits.read(1)? == 1 {
        let transform = usize::try_from(bits.read(2)?).ok()?;
        if std::mem::replace(&mut seen[transform], true) {
            return None;
        }
        match transform {
            0 | 1 => {
                let block_bits = bits.read(3)? + 2;
                let size = (subsample(transformed_width, block_bits), subsample(height, block_bits));
                bytes += read_image(bits, size)?.1;
            }
            3 => {
                let colours = bits.read(8)? + 1;
                bytes += read_image(bits, (colours, 1))?.1;
                let packing = match colours {
                    1..=2 => 3,
                    3..=4 => 2,
                    5..=16 => 1,
                    _ => 0,
                };
                transformed_width = subsample(transformed_width, packing);
            }
            _ => {}
        }
    }

    // The image itself: its colour cache, and its entropy image, whose largest value names the
    // last of its groups of codes.
    let cache_bits = read_cache_bits(bits)?;
    let mut groups = 1;
    if bits.read(1)? == 1 {
        let block_bits = bits.read(3)? + 2;
        let size = (subsample(transformed_width, block_bits), subsample(height, block_bits));
        let (entropy, entropy_bytes) = read_image(bits, size)?;
        bytes += entropy_bytes;
        groups = entropy
            .iter()
            .map(|&[red, green, ..]| (u32::from(red) << 8 | u32::from(green)) + 1)
            .max()
            .unwrap_or(1);
    }
    for _ in 0..groups {
        bytes += read_group(bits, cache_bits)?.1;
    }

    Some(bytes)
}

/// Reads an image inside the stream, such as the entropy image, and returns its pixels as red,
/// green, blue and alpha, and the bytes of its codes. These images have one group of codes.
fn read_image(bits: &mut Bits<'_>, (width, height): (u32, u32)) -> Option<(Vec<[u8; 4]>, u64)> {
    let cache_bits = read_cache_bits(bits)?;
    let mut cache = (cache_bits > 0).then(|| vec![[0; 4]; 1 << cache_bits]);
    let (codes, bytes) = read_group(bits, cache_bits)?;
    let [green, red, blue, alpha, distance] = &codes;

    let count = usize::try_from(u64::from(width) * u64::from(height)).ok()?;
    let mut pixels = vec![[0; 4]; count];

    // When the colour codes have one symbol each, the decoder fills the image without reading.
    if let (Code::Single(g), Code::Single(r), Code::Single(b), Code::Single(a)) = (green, red, blue, alpha)
        && *g < 256
    {
        let pixel = [*r as u8, *g as u8, *b as u8, *a as u8];
        pixels.fill(pixel);
        return Some((pixels, bytes));
    }

    let mut index = 0;
    while index < count {
        let symbol = green.decode(bits)?;
        if symbol < 256 {
            let (red, blue, alpha) = (red.decode(bits)?, blue.decode(bits)?, alpha.decode(bits)?);
            let pixel = [red as u8, symbol as u8, blue as u8, alpha as u8];
            pixels[index] = pixel;
            insert(cache.as_mut(), pixel);
            index += 1;
        } else if symbol < 256 + 24 {
            let length = copy_distance(bits, symbol - 256)?;
            let prefix = distance.decode(bits)?;
            let code = copy_distance(bits, prefix)?;
            let back = plane_distance(width, code);
            if index < back || count - index < length {
                return None;
            }
            for i in index..index + length {
                pixels[i] = pixels[i - back];
                // The decoder leaves the cache alone when it repeats the pixel before.
                if back != 1 {
                    insert(cache.as_mut(), pixels[i]);
                }
            }
            index += length;
        } else {
            let cache = cache.as_ref()?;
            pixels[index] = *cache.get(usize::from(symbol - 280))?;
            index += 1;
        }
    }

    Some((pixels, bytes))
}

/// The bits of the colour cache's size, or 0 for none.
fn read_cache_bits(bits: &mut Bits<'_>) -> Option<u32> {
    if bits.read(1)? == 0 {
        return Some(0);
    }
    let cache_bits = bits.read(4)?;

    (1..=11).contains(&cache_bits).then_some(cache_bits)
}

/// Reads the five codes of a group, and the bytes the decoder keeps for them.
fn read_group(bits: &mut Bits<'_>, cache_bits: u32) -> Option<([Code; 5], u64)> {
    let mut bytes = 0;
    let mut codes = Vec::with_capacity(5);
    for (index, &size) in ALPHABET_SIZES.iter().enumerate() {
        let size = if index == 0 {
            size + if cache_bits > 0 { 1 << cache_bits } else { 0 }
        } else {
            size
        };
        let (code, code_bytes) = read_code(bits, size)?;
        codes.push(code);
        bytes += code_bytes + CODE_BYTES;
    }

    Some((codes.try_into().ok()?, bytes))
}

/// Reads a code over an alphabet of `size` symbols, and the bytes of the decoder's tables for it.
fn read_code(bits: &mut Bits<'_>, size: u32) -> Option<(Code, u64)> {
    if bits.read(1)? == 1 {
        let symbols = bits.read(1)? + 1;
        let first_bits = 1 + 7 * bits.read(1)?;
        let zero = bits.read(first_bits)?;
        if zero >= size {
            return None;
        }
        if symbols == 1 {
            return Some((Code::Single(u16::try_from(zero).ok()?), 0));
        }
        let one = bits.read(8)?;
        if one >= size {
            return None;
        }
        let mut counts = [0; 16];
        counts[1] = 2;
        let symbols = vec![u16::try_from(zero).ok()?, u16::try_from(one).ok()?];

        return Some((Code::Tree { counts, symbols }, 4));
    }

    let mut length_lengths = [0; 19];
    for &symbol in &CODE_LENGTH_CODE_ORDER[..4 + usize::try_from(bits.read(4)?).ok()?] {
        length_lengths[symbol] = u16::try_from(bits.read(3)?).ok()?;
    }
    let (length_code, _) = Code::from_lengths(&length_lengths)?;

    let mut left = if bits.read(1)? == 1 {
        let count_bits = 2 + 2 * bits.read(3)?;
        let left = bits.read(count_bits)?;
        if left > size - 2 {
            return None;
        }
        left + 2
    } else {
        size
    };

    let size = usize::try_from(size).ok()?;
    let mut lengths = vec![0; size];
    let mut previous = 8;
    let mut symbol = 0;
    while symbol < size && left > 0 {
        left -= 1;
        let length = length_code.decode(bits)?;
        if length < 16 {
            lengths[symbol] = length;
            symbol += 1;
            if length != 0 {
                previous = length;
            }
        } else {
            let (extra, offset) = match length {
                16 => (2, 3),
                17 => (3, 3),
                _ => (7, 11),
            };
            let repeat = usize::try_from(bits.read(extra)? + offset).ok()?;
            if symbol + repeat > size {
                return None;
            }
            let value = if length == 16 { previous } else { 0 };
            lengths[symbol..symbol + repeat].fill(value);
            symbol += repeat;
        }
    }

    Code::from_lengths(&lengths)
}

/// A Huffman code: one symbol, read from no bits, or a canonical code.
enum Code {
    Single(u16),
    Tree { counts: [u16; 16], symbols: Vec<u16> },
}

impl Code {
    /// The code with these code lengths, and the bytes of the decoder's tables for it. Like the
    /// decoder, it refuses lengths that don't make a complete code.
    fn from_lengths(lengths: &[u16]) -> Option<(Self, u64)> {
        let mut counts = [0u16; 16];
        for &length in lengths {
            counts[usize::from(length)] += 1;
        }
        let used = lengths.len() - usize::from(counts[0]);
        if used == 0 {
            return None;
        }
        if used == 1 {
            let symbol = lengths.iter().position(|&length| length != 0)?;
            return Some((Self::Single(u16::try_from(symbol).ok()?), 0));
        }

        let longest = (1..16).rev().find(|&length| counts[length] > 0)?;
        let space: u64 = (1..=longest)
            .map(|length| u64::from(counts[length]) << (longest - length))
            .sum();
        if space != 1 << longest {
            return None;
        }

        let mut symbols = Vec::with_capacity(used);
        for length in 1..=longest {
            symbols.extend(
                (0..lengths.len())
                    .filter(|&symbol| usize::from(lengths[symbol]) == length)
                    .map(|symbol| symbol as u16),
            );
        }

        // The first table has an entry for each value of the first 10 bits, or fewer when no code
        // is that long. Longer codes fill a second table, at most an entry for each of their
        // values at the longest length.
        let longest = u32::try_from(longest).ok()?;
        let primary = 1u64 << longest.min(PRIMARY_TABLE_BITS);
        let secondary: u64 = (PRIMARY_TABLE_BITS + 1..=longest)
            .map(|length| u64::from(counts[length as usize]) << (longest - length))
            .sum();

        Some((Self::Tree { counts, symbols }, 2 * (primary + secondary)))
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Option<u16> {
        let (counts, symbols) = match self {
            Self::Single(symbol) => return Some(*symbol),
            Self::Tree { counts, symbols } => (counts, symbols),
        };

        // Canonical decoding, a bit at a time, the first bit read being the code's highest.
        let (mut code, mut first, mut index) = (0u32, 0u32, 0u32);
        for &count in &counts[1..] {
            code |= bits.read(1)?;
            let count = u32::from(count);
            if code < first + count {
                return symbols.get(usize::try_from(index + code - first).ok()?).copied();
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }

        None
    }
}

fn insert(cache: Option<&mut Vec<[u8; 4]>>, [red, green, blue, alpha]: [u8; 4]) {
    let Some(cache) = cache else {
        return;
    };
    let colour = u32::from(red) << 16 | u32::from(green) << 8 | u32::from(blue) | u32::from(alpha) << 24;
    let index = 0x1e35_a7bd_u32.wrapping_mul(colour) >> (32 - cache.len().trailing_zeros());
    cache[index as usize] = [red, green, blue, alpha];
}

fn copy_distance(bits: &mut Bits<'_>, prefix: u16) -> Option<usize> {
    if prefix < 4 {
        return Some(usize::from(prefix) + 1);
    }
    let extra = u32::from((prefix - 2) >> 1);
    let offset = (2 + (usize::from(prefix) & 1)) << extra;

    Some(offset + usize::try_from(bits.read(extra)?).ok()? + 1)
}

fn plane_distance(width: u32, code: usize) -> usize {
    if code > 120 {
        return code - 120;
    }
    let (x, y) = DISTANCE_MAP[code - 1];
    let distance = i64::from(x) + i64::from(y) * i64::from(width);

    usize::try_from(distance).unwrap_or(0).max(1)
}

fn subsample(size: u32, bits: u32) -> u32 {
    (size + (1 << bits) - 1) >> bits
}

/// Reads bits from the lowest of each byte up, as the stream stores them.
struct Bits<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl Bits<'_> {
    fn read(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for shift in 0..count {
            let byte = self.bytes.get(self.position / 8)?;
            value |= u32::from(byte >> (self.position % 8) & 1) << shift;
            self.position += 1;
        }

        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use image::{ImageEncoder, Rgba, RgbaImage};

    use super::*;

    /// A noisy image with flat runs and repeats, so encoders use their transforms, colour cache
    /// and back references.
    fn pixels(width: u32, height: u32) -> RgbaImage {
        RgbaImage::from_fn(width, height, |x, y| {
            let noise = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) >> 7;
            let value = if (x / 16 + y / 8) % 3 == 0 { 200 } else { noise as u8 };
            Rgba([
                value,
                value.wrapping_add(x as u8),
                (y % 7) as u8 * 30,
                255 - (x % 5) as u8,
            ])
        })
    }

    fn walks(stream: &[u8], size: (u32, u32)) {
        let bytes = huffman_bytes(stream, size, true).unwrap();
        assert!(bytes > 0 && bytes < 4 * 1024 * 1024, "{bytes}");
    }

    #[test]
    fn the_walk_reads_what_the_pure_rust_encoder_writes() {
        let image = pixels(123, 77);
        let mut bytes = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
            .write_image(image.as_raw(), 123, 77, image::ExtendedColorType::Rgba8)
            .unwrap();
        assert_eq!(&bytes[12..16], b"VP8L");

        walks(&bytes[20..], (123, 77));
    }

    #[cfg(feature = "webp-lossy")]
    #[test]
    fn the_walk_reads_what_libwebp_writes() {
        for (width, height) in [(1, 1), (5, 300), (123, 77), (640, 480)] {
            let image = pixels(width, height);
            let bytes = webp::Encoder::from_rgba(image.as_raw(), width, height).encode_lossless();
            assert_eq!(&bytes[12..16], b"VP8L");

            walks(&bytes[20..], (width, height));
        }
    }
}
