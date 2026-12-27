//! Large pictures are made smaller before their colours are converted: a page
//! is usually looked at much smaller than it would be printed.

/// Smaller pictures are left as they are.
const FROM: u64 = 1 << 19;
/// More pixels in a row are not joined into one.
const MOST: u32 = 16;

/// How many pixels in a row become one, always a power of two, so that similar
/// sizes on the screen lead to the same picture.
pub(crate) fn reduction(width: u32, height: u32, target: Option<(u32, u32)>) -> u32 {
    let Some((target_width, target_height)) = target else {
        return 1;
    };
    if u64::from(width) * u64::from(height) < FROM || target_width == 0 || target_height == 0 {
        return 1;
    }
    let factor = (width / target_width).min(height / target_height);
    if factor < 2 { 1 } else { (1 << factor.ilog2()).min(MOST) }
}

/// Joins `factor` pixels in both directions into one with the average value.
/// With `alpha` a pixel counts as much as it can be seen, as the colour of
/// transparent pixels may be anything.
pub(crate) fn reduce(
    data: &[u8],
    alpha: Option<&[u8]>,
    (width, height): (u32, u32),
    components: usize,
    factor: u32,
) -> Option<(Vec<u8>, u32, u32)> {
    if factor < 2 {
        return None;
    }
    let work = match components {
        1 => join::<1>,
        2 => join::<2>,
        3 => join::<3>,
        4 => join::<4>,
        5 => join::<5>,
        6 => join::<6>,
        _ => return None,
    };
    let pixels = width as usize * height as usize;
    if data.len() != pixels * components || alpha.is_some_and(|a| a.len() != pixels) {
        return None;
    }
    let out = work(data, alpha, width as usize, factor as usize);
    Some((out, width.div_ceil(factor), height.div_ceil(factor)))
}

fn join<const N: usize>(
    data: &[u8],
    alpha: Option<&[u8]>,
    width: usize,
    factor: usize,
) -> Vec<u8> {
    let columns = width.div_ceil(factor);
    let last = width - (columns - 1) * factor;
    let mut out = Vec::with_capacity(columns * N * data.len().div_ceil(width * N * factor));
    let mut sums = vec![[0_u32; N]; columns];
    let mut weights = vec![0_u32; columns];

    for (index, rows) in data.chunks(width * N * factor).enumerate() {
        sums.fill([0; N]);
        let count = rows.len() / (width * N);
        if let Some(alpha) = alpha {
            weights.fill(0);
            let alpha = &alpha[index * width * factor..];
            for (row, alpha) in rows.chunks_exact(width * N).zip(alpha.chunks_exact(width)) {
                let blocks = row.chunks(factor * N).zip(alpha.chunks(factor));
                for ((sum, weight), (block, alpha)) in sums.iter_mut().zip(&mut weights).zip(blocks)
                {
                    for (pixel, alpha) in block.as_chunks::<N>().0.iter().zip(alpha) {
                        *weight += u32::from(*alpha);
                        for (sum, value) in sum.iter_mut().zip(pixel) {
                            *sum += u32::from(*value) * u32::from(*alpha);
                        }
                    }
                }
            }
        } else {
            for row in rows.chunks_exact(width * N) {
                for (sum, block) in sums.iter_mut().zip(row.chunks(factor * N)) {
                    for pixel in block.as_chunks::<N>().0 {
                        for (sum, value) in sum.iter_mut().zip(pixel) {
                            *sum += u32::from(*value);
                        }
                    }
                }
            }
            weights.fill((count * factor) as u32);
            weights[columns - 1] = (count * last) as u32;
        }
        for (sum, weight) in sums.iter().zip(&weights) {
            out.extend(sum.map(|sum| ((sum + weight / 2) / (*weight).max(1)) as u8));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{reduce, reduction};

    #[test]
    fn sizes() {
        assert_eq!(reduction(4000, 2000, None), 1);
        assert_eq!(reduction(4000, 2000, Some((2001, 1000))), 1);
        assert_eq!(reduction(4000, 2000, Some((2000, 1000))), 2);
        assert_eq!(reduction(4000, 2000, Some((600, 300))), 4);
        assert_eq!(reduction(4000, 2000, Some((600, 1900))), 1);
        assert_eq!(reduction(4000, 2000, Some((3, 3))), 16);
        assert_eq!(reduction(400, 200, Some((40, 20))), 1);
    }

    #[test]
    fn averages() {
        // Five columns and three rows of two components.
        let data: Vec<u8> = (0..15).flat_map(|i| [i, 200]).collect();
        let (out, width, height) = reduce(&data, None, (5, 3), 2, 2).unwrap();
        assert_eq!((width, height), (3, 2));
        let first: Vec<u8> = out.iter().step_by(2).copied().collect();
        assert_eq!(first, [3, 5, 7, 11, 13, 14]);
        assert!(out.iter().skip(1).step_by(2).all(|v| *v == 200));
        assert!(reduce(&data, None, (5, 3), 2, 1).is_none());
        assert!(reduce(&data, None, (5, 4), 2, 2).is_none());
    }

    #[test]
    fn transparent_pixels_do_not_count() {
        let (color, alpha) = ([90, 0, 0, 0, 7, 7], [255, 0, 0, 0, 0, 0]);
        let (out, ..) = reduce(&color, Some(&alpha), (3, 2), 1, 2).unwrap();
        assert_eq!(out, [90, 0]);
    }
}
