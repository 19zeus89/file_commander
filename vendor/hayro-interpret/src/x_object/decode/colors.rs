//! Colours repeat a lot in most pictures, and a conversion between colour
//! spaces takes much longer than finding a colour that was converted before.

/// Colours that are remembered, a power of two.
const SLOTS: usize = 1 << 14;
/// Pixels that are looked at together.
const BLOCK: usize = 4096;

/// Converts pixels of two to four components to RGB by means of `convert`,
/// which does the same for any number of pixels.
pub(super) fn convert_repeating(
    input: &[u8],
    output: &mut [u8],
    components: usize,
    convert: impl Fn(&[u8], &mut [u8]) -> Option<()>,
) -> Option<()> {
    let pixels = input.len() / components.max(1);
    if pixels < 2 * BLOCK || output.len() < pixels * 3 {
        return convert(input, output);
    }
    match components {
        2 => work::<2>(input, output, convert),
        3 => work::<3>(input, output, convert),
        4 => work::<4>(input, output, convert),
        _ => convert(input, output),
    }
}

fn work<const N: usize>(
    input: &[u8],
    output: &mut [u8],
    convert: impl Fn(&[u8], &mut [u8]) -> Option<()>,
) -> Option<()> {
    let number = |pixel: &[u8; N]| {
        let mut bytes = [0; 4];
        bytes[..N].copy_from_slice(pixel);
        u32::from_le_bytes(bytes)
    };
    // At first every slot knows the colour 0.
    let mut zero = [0; 3];
    convert(&[0; N], &mut zero)?;
    let mut known = vec![(0_u32, zero); SLOTS];
    let mut missing: Vec<(usize, usize)> = Vec::with_capacity(BLOCK);
    let mut from = Vec::with_capacity(BLOCK * N);
    let mut to = vec![0; BLOCK * 3];
    let mut skip = 0;
    let mut poor = false;

    let blocks = input.as_chunks::<N>().0.chunks(BLOCK);
    for (pixels, out) in blocks.zip(output.as_chunks_mut::<3>().0.chunks_mut(BLOCK)) {
        // Where nearly every colour is new, looking for them is a waste of time.
        if skip > 0 {
            skip -= 1;
            convert(pixels.as_flattened(), out.as_flattened_mut())?;
            continue;
        }
        missing.clear();
        from.clear();
        for (index, (pixel, out)) in pixels.iter().zip(out.iter_mut()).enumerate() {
            let number = number(pixel);
            let slot = (number.wrapping_mul(0x9E37_79B1) >> 18) as usize % SLOTS;
            let (key, color) = known[slot];
            if key == number {
                *out = color;
            } else {
                missing.push((index, slot));
                from.extend_from_slice(pixel);
            }
        }
        // All colours are new at the beginning, so one such block says nothing.
        let again = std::mem::replace(&mut poor, missing.len() * 2 > pixels.len());
        if again && poor {
            skip = 15;
        }
        if missing.is_empty() {
            continue;
        }
        let to = &mut to[..missing.len() * 3];
        convert(&from, to)?;
        for ((index, slot), color) in missing.iter().zip(to.as_chunks::<3>().0) {
            out[*index] = *color;
            known[*slot] = (number(&pixels[*index]), *color);
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::{BLOCK, convert_repeating};
    use std::cell::Cell;

    fn check(colour: impl Fn(u32) -> u32) -> usize {
        let count = BLOCK as u32 * 40 + 17;
        let input: Vec<u8> = (0..count).flat_map(|i| colour(i).to_le_bytes()).collect();
        let converted = Cell::new(0);
        let convert = |input: &[u8], output: &mut [u8]| {
            converted.set(converted.get() + input.len() / 4);
            for (i, o) in input.chunks(4).zip(output.chunks_mut(3)) {
                o.copy_from_slice(&[i[0] ^ i[3], 255 - i[1], i[2] / 2]);
            }
            Some(())
        };
        let mut output = vec![0; count as usize * 3];
        convert_repeating(&input, &mut output, 4, convert).unwrap();
        let work = converted.get();
        let mut right = vec![0; output.len()];
        convert(&input, &mut right).unwrap();
        assert!(output == right);
        work
    }

    #[test]
    fn colours_stay_the_same() {
        // A few colours are converted once or, where they share a slot, a few times.
        assert!(check(|i| (i.wrapping_mul(i) % 1000).wrapping_mul(0x0103_0507)) < BLOCK * 10);
        // All of them are different.
        assert!(check(|i| i.wrapping_mul(0x0101_4567)) >= BLOCK * 40);
    }
}
