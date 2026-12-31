// The maths of the colour adjustment: what filter.py is told, and the eyedropper.
use crate::media::model::Grade;

/// Red against blue and magenta against green, both keeping the brightness.
const T: [f64; 3] = [1., -0.1963, -1.];
const M: [f64; 3] = [1., -0.3982, 1.];

/// What the engine applies; the channels are R, G, B.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Numbers {
    pub lift: [f64; 3],
    pub gain: [f64; 3],
    pub gamma: f64,
    pub contrast: f64,
    pub saturation: f64,
}

pub fn numbers(g: &Grade) -> Numbers {
    of(&g.values.map(|v| v as f64 / 100.))
}

fn of(values: &[f64; 9]) -> Numbers {
    let v = |i: usize| values[i];
    let lift: [f64; 3] = std::array::from_fn(|c| 0.25 * v(Grade::BLACKS) + 0.25 * (v(Grade::SHADOW_TEMPERATURE) * T[c] + v(Grade::SHADOW_TINT) * M[c]));
    let gain = std::array::from_fn(|c| {
        (1. + 0.5 * v(Grade::WHITES) + 0.25 * (v(Grade::TEMPERATURE) * T[c] + v(Grade::TINT) * M[c])).max(lift[c] + 0.05)
    });
    Numbers { lift, gain, gamma: v(Grade::GAMMA).exp2(), contrast: 0.8 * v(Grade::CONTRAST), saturation: 1. + v(Grade::SATURATION) }
}

/// Kr, Kg, Kb of the video's matrix.
fn weights(matrix: u8) -> [f64; 3] {
    match matrix {
        5 | 6 => [0.299, 0.587, 0.114],
        9 | 10 => [0.2627, 0.678, 0.0593],
        _ => [0.2126, 0.7152, 0.0722],
    }
}

fn luma(x: [f64; 3], matrix: u8) -> f64 {
    let k = weights(matrix);
    k[0] * x[0] + k[1] * x[1] + k[2] * x[2]
}

fn contrasted(a: f64, contrast: f64) -> f64 {
    if a > 0. && a < 1. {
        a + contrast * a * (1. - a) * (2. * a - 1.)
    } else {
        a
    }
}

pub fn forward(n: &Numbers, x: [f64; 3], matrix: u8) -> [f64; 3] {
    let done: [f64; 3] = std::array::from_fn(|c| {
        let mut a = n.lift[c] + (n.gain[c] - n.lift[c]) * x[c];
        if a > 0. {
            a = a.powf(1. / n.gamma);
        }
        contrasted(a, n.contrast)
    });
    let y = luma(done, matrix);
    done.map(|c| c * n.saturation + y * (1. - n.saturation))
}

/// The adjustment that leaves `shown` (a spot of the adjusted picture) without colour: the shadows'
/// pair for a dark spot, else temperature and tint.
pub fn neutral(g: &Grade, shown: [f64; 3], matrix: u8) -> Option<Grade> {
    let n = numbers(g);
    if n.saturation == 0. {
        return None;
    }
    let y = luma(shown, matrix);
    // every step of `forward` undone, to the source's colour
    let x: [f64; 3] = std::array::from_fn(|c| {
        let mut a = (shown[c] - y * (1. - n.saturation)) / n.saturation;
        if a > 0. && a < 1. {
            let (mut low, mut high) = (0., 1.);
            for _ in 0..50 {
                let mid = (low + high) / 2.;
                if contrasted(mid, n.contrast) < a {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            a = low;
        }
        if a > 0. {
            a = a.powf(n.gamma);
        }
        (a - n.lift[c]) / (n.gain[c] - n.lift[c])
    });
    let dark = luma(x, matrix) < 0.25;
    let (first, second) = if dark { (Grade::SHADOW_TEMPERATURE, Grade::SHADOW_TINT) } else { (Grade::TEMPERATURE, Grade::TINT) };
    let mut out = *g;
    out.on = true;
    (out.values[first], out.values[second]) = (0, 0);
    // the linear step without the pair, and how much of its cast each channel takes
    let rest = numbers(&out);
    let base: [f64; 3] = std::array::from_fn(|c| rest.lift[c] + (rest.gain[c] - rest.lift[c]) * x[c]);
    let w: [f64; 3] = std::array::from_fn(|c| 0.25 * if dark { 1. - x[c] } else { x[c] });
    // red = green and blue = green
    let (a, b) = (w[0] * T[0] - w[1] * T[1], w[0] * M[0] - w[1] * M[1]);
    let (c, d) = (w[2] * T[2] - w[1] * T[1], w[2] * M[2] - w[1] * M[1]);
    let (p, q) = (base[1] - base[0], base[1] - base[2]);
    let det = a * d - b * c;
    if det.abs() < 1e-9 {
        return None;
    }
    let set = |v: f64| (v * 100.).round().clamp(-100., 100.) as i32;
    out.values[first] = set((p * d - b * q) / det);
    out.values[second] = set((a * q - p * c) / det);
    Some(out)
}

/// Colours (RGB, 0..1) from all over a BGRA picture without its dark borders; `kept` (left, top, right, bottom) is
/// cut off first.
pub fn colors(bgra: &[u8], (w, h): (u32, u32), kept: [u32; 4]) -> Vec<[f64; 3]> {
    let (w, h) = (w as usize, h as usize);
    let [left, top, right, bottom] = kept.map(|k| k as usize);
    if bgra.len() < w * h * 4 || left + right >= w || top + bottom >= h {
        return Vec::new();
    }
    let at = |x: usize, y: usize| -> [u8; 3] { std::array::from_fn(|c| bgra[(y * w + x) * 4 + 2 - c]) };
    let (mut xs, mut ys) = (left..w - right, top..h - bottom);
    // noise of a border passes; a line of the picture has something lighter
    let dark = |n: usize, light: usize| light * 50 <= n;
    let light = |p: [u8; 3]| p.iter().any(|&c| c > 24);
    let row = |y: usize| dark(w - left - right, (left..w - right).filter(|&x| light(at(x, y))).count());
    let col = |x: usize| dark(h - top - bottom, (top..h - bottom).filter(|&y| light(at(x, y))).count());
    while !ys.is_empty() && row(ys.start) {
        ys.start += 1;
    }
    while !ys.is_empty() && row(ys.end - 1) {
        ys.end -= 1;
    }
    while !xs.is_empty() && col(xs.start) {
        xs.start += 1;
    }
    while !xs.is_empty() && col(xs.end - 1) {
        xs.end -= 1;
    }
    let step = ((xs.len() * ys.len()) as f64 / 4000.).sqrt().max(1.);
    let along = |r: std::ops::Range<usize>| (0..).map(move |i| r.start + (i as f64 * step) as usize).take_while(move |&i| i < r.end);
    along(ys).flat_map(|y| along(xs.clone()).map(move |x| (x, y))).map(|(x, y)| at(x, y).map(|c| c as f64 / 255.)).collect()
}

const LEVELS: usize = 40;

/// How the colours are spread: red, green, blue, and red and blue against the brightness, each at LEVELS shares.
fn spread(colors: impl Iterator<Item = [f64; 3]>, matrix: u8) -> Vec<f64> {
    let mut all: [Vec<f64>; 5] = Default::default();
    for x in colors {
        let x = x.map(|c| c.clamp(0., 1.));
        let y = luma(x, matrix);
        for (v, n) in all.iter_mut().zip([x[0], x[1], x[2], x[0] - y, x[2] - y]) {
            v.push(n);
        }
    }
    all.iter_mut()
        .flat_map(|v| {
            v.sort_unstable_by(f64::total_cmp);
            (0..LEVELS).map(|i| v[((0.02 + 0.96 * i as f64 / (LEVELS - 1) as f64) * (v.len() - 1) as f64).round() as usize]).collect::<Vec<_>>()
        })
        .collect()
}

/// The adjustment that gives the colours of `source` the spread of those of `reference`, and how far off they are
/// after it (0..1). None: a picture without content.
pub fn fit(source: &[[f64; 3]], reference: &[[f64; 3]], matrix: u8) -> Option<(Grade, f64)> {
    if source.len() < 100 || reference.len() < 100 {
        return None;
    }
    let goal = spread(reference.iter().copied(), matrix);
    let off = |v: &[f64; 9]| -> Vec<f64> {
        let n = of(v);
        let now = spread(source.iter().map(|&x| forward(&n, x, matrix)), matrix);
        // of settings that do the same, the smallest
        now.iter().zip(&goal).map(|(a, b)| a - b).chain(v.iter().map(|v| 0.02 * v)).collect()
    };
    let sum = |r: &[f64]| r.iter().map(|r| r * r).sum::<f64>();
    // Levenberg-Marquardt
    let mut best = [0f64; 9];
    let mut rest = off(&best);
    let mut damp = 1e-3;
    for _ in 0..40 {
        let slopes: [Vec<f64>; 9] = std::array::from_fn(|i| {
            let step = if best[i] > 0. { -0.01 } else { 0.01 };
            let mut v = best;
            v[i] += step;
            off(&v).iter().zip(&rest).map(|(a, b)| (a - b) / step).collect()
        });
        let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
        let before = sum(&rest);
        let down: [f64; 9] = std::array::from_fn(|i| -dot(&slopes[i], &rest));
        // a value at its end that would go further stays there, and the others are solved without it
        let held: [bool; 9] = std::array::from_fn(|i| best[i].abs() >= 1. && down[i] * best[i] > 0.);
        while damp < 1e6 {
            let rows: [[f64; 10]; 9] = std::array::from_fn(|i| {
                std::array::from_fn(|j| match j {
                    _ if held[i] || held.get(j) == Some(&true) => f64::from(i == j),
                    9 => down[i],
                    _ => dot(&slopes[i], &slopes[j]) * if i == j { 1. + damp } else { 1. },
                })
            });
            let by = solve(rows);
            let v: [f64; 9] = std::array::from_fn(|i| (best[i] + by[i]).clamp(-1., 1.));
            let r = off(&v);
            if sum(&r) < before {
                (best, rest) = (v, r);
                damp /= 5.;
                break;
            }
            damp *= 5.;
        }
        if before - sum(&rest) < before * 1e-4 {
            break;
        }
    }
    let g = Grade { on: true, values: best.map(|v| (v * 100.).round() as i32) };
    let left = off(&g.values.map(|v| v as f64 / 100.));
    Some((g, (sum(&left[..goal.len()]) / goal.len() as f64).sqrt()))
}

/// Gauss-Jordan; the matrix is positive definite.
fn solve(mut m: [[f64; 10]; 9]) -> [f64; 9] {
    for i in 0..9 {
        let row = m[i].map(|x| x / m[i][i]);
        for (j, other) in m.iter_mut().enumerate() {
            let k = other[i];
            if j != i {
                other.iter_mut().zip(row).for_each(|(a, b)| *a -= k * b);
            }
        }
        m[i] = row;
    }
    m.map(|r| r[9])
}

/// `strength` percent of an adjustment.
pub fn part(g: &Grade, strength: i32) -> Grade {
    Grade { on: true, values: g.values.map(|v| (v as f64 * strength as f64 / 100.).round() as i32) }
}

/// Whether the adjustment loses detail of this BGRA picture (in the blacks, in the whites): it takes a
/// channel that was inside the range to an end in more than 0.5% of the pixels.
pub fn lost(g: &Grade, before: &[u8], matrix: u8) -> (bool, bool) {
    let n = numbers(g);
    // about 50000 pixels; odd, so that they are not all in a few columns
    let step = (before.len() / 4 / 50000) | 1;
    let (mut all, mut black, mut white) = (0u32, 0u32, 0u32);
    for p in before.chunks_exact(4).step_by(step) {
        let x = [p[2], p[1], p[0]];
        let out = forward(&n, x.map(|c| c as f64 / 255.), matrix);
        let to = |end: fn(f64) -> bool| (0..3).any(|c| (1..255).contains(&x[c]) && end(out[c]));
        all += 1;
        black += u32::from(to(|o| o <= 0.));
        white += u32::from(to(|o| o >= 1.));
    }
    (black * 200 > all, white * 200 > all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grade(set: &[(usize, i32)]) -> Grade {
        let mut g = Grade { on: true, ..Grade::default() };
        for &(i, v) in set {
            g.values[i] = v;
        }
        g
    }

    #[test]
    fn nothing_set_changes_nothing() {
        for matrix in [1, 6, 9] {
            for x in [[0., 0., 0.], [1., 1., 1.], [0.1, 0.5, 0.9]] {
                assert_eq!(forward(&numbers(&Grade::default()), x, matrix), x);
            }
        }
    }

    #[test]
    fn every_extreme_stays_monotone() {
        for i in 0..Grade::NAMES.len() {
            for v in [-100, 100] {
                let n = numbers(&grade(&[(i, v)]));
                let ramp: Vec<[f64; 3]> = (0..=200).map(|k| forward(&n, [k as f64 / 200.; 3], 1)).collect();
                assert!(ramp.windows(2).all(|p| (0..3).all(|c| p[1][c] >= p[0][c] - 1e-12)), "{} {v}", Grade::NAMES[i].0);
            }
        }
    }

    #[test]
    fn a_picked_spot_comes_out_neutral() {
        let others = [
            (Grade::BLACKS, 10),
            (Grade::WHITES, -15),
            (Grade::GAMMA, 30),
            (Grade::CONTRAST, 40),
            (Grade::SATURATION, 25),
        ];
        for x in [[0.56, 0.5, 0.44], [0.6, 0.66, 0.62], [0.13, 0.1, 0.08], [0.09, 0.11, 0.1]] {
            for set in [&[][..], &others[..]] {
                for matrix in [1, 6, 9] {
                    let g = grade(set);
                    let new = neutral(&g, forward(&numbers(&g), x, matrix), matrix).unwrap();
                    let out = forward(&numbers(&new), x, matrix);
                    assert!((out[0] - out[1]).abs() < 0.01 && (out[2] - out[1]).abs() < 0.01, "{x:?} {new:?} {out:?}");
                }
            }
        }
        assert_eq!(neutral(&grade(&[(Grade::SATURATION, -100)]), [0.5; 3], 1), None);
    }

    /// A BGRA picture with light, dark and coloured parts, `border` dark lines above and below.
    fn scene(w: usize, h: usize, border: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let (u, v) = (x as f64 / w as f64, (y as f64 - border as f64) / (h - 2 * border) as f64);
                let c = if !(0. ..1.).contains(&v) {
                    [0.01; 3]
                } else if (u - 0.3).powi(2) + (v - 0.5).powi(2) < 0.03 {
                    [0.75, 0.5 + 0.1 * v, 0.38]
                } else if v > 0.7 {
                    [0.1 + 0.2 * u, 0.25 + 0.3 * u, 0.1 + 0.1 * u]
                } else {
                    [0.1 + 0.6 * u, 0.12 + 0.68 * u, 0.15 + 0.75 * u * (1. - 0.3 * v)]
                };
                out.extend([c[2], c[1], c[0], 1.].map(|c| (c * 255.).round() as u8));
            }
        }
        out
    }

    #[test]
    fn a_reference_gives_back_the_adjustment_it_was_made_with() {
        let source = colors(&scene(320, 180, 0), (320, 180), [0; 4]);
        for set in [
            &[(Grade::TEMPERATURE, 30), (Grade::TINT, -15)][..],
            &[(Grade::SHADOW_TEMPERATURE, -25), (Grade::BLACKS, 15), (Grade::GAMMA, 20)],
            &[(Grade::SATURATION, -40), (Grade::CONTRAST, 35), (Grade::WHITES, -20)],
            &[(Grade::TEMPERATURE, -20), (Grade::BLACKS, 10), (Grade::GAMMA, -30), (Grade::CONTRAST, 20), (Grade::SATURATION, 30)],
        ] {
            let n = numbers(&grade(set));
            // another size, and borders
            let mut other = scene(400, 300, 30);
            for p in other.chunks_exact_mut(4).skip(400 * 30).take(400 * 240) {
                let x = forward(&n, [p[2], p[1], p[0]].map(|c| c as f64 / 255.), 1);
                (0..3).for_each(|c| p[2 - c] = (x[c].clamp(0., 1.) * 255.).round() as u8);
            }
            let (g, off) = fit(&source, &colors(&other, (400, 300), [0; 4]), 1).unwrap();
            let m = numbers(&g);
            let far = source.iter().flat_map(|&x| {
                let (a, b) = (forward(&n, x, 1), forward(&m, x, 1));
                (0..3).map(move |c| (a[c].clamp(0., 1.) - b[c].clamp(0., 1.)).abs())
            });
            let mean = far.sum::<f64>() / (source.len() * 3) as f64;
            assert!(off < 0.01 && mean < 0.01, "{set:?} {g:?} {off} {mean}");
        }
    }

    #[test]
    fn a_match_goes_on_with_the_others_when_one_is_at_its_end() {
        let source = colors(&scene(320, 180, 0), (320, 180), [0; 4]);
        for (scale, add) in [(0.3, 0.), (0.5, 0.5)] {
            let goal: Vec<[f64; 3]> = source.iter().map(|x| x.map(|c| add + scale * c)).collect();
            let (g, off) = fit(&source, &goal, 1).unwrap();
            assert!(off < 0.01, "{scale} {add} {g:?} {off}");
        }
    }

    #[test]
    fn the_same_picture_needs_no_adjustment_and_a_black_one_gives_none() {
        let source = colors(&scene(320, 180, 0), (320, 180), [0; 4]);
        assert_eq!(fit(&source, &source, 1).unwrap().0.values, [0; 9]);
        assert!(colors(&[0; 320 * 180 * 4], (320, 180), [0; 4]).is_empty());
        assert_eq!(fit(&source, &[], 1), None);
        assert!(colors(&scene(320, 180, 0), (320, 180), [200, 0, 200, 0]).is_empty());
    }

    #[test]
    fn half_the_strength_is_half_the_values() {
        assert_eq!(part(&grade(&[(0, 41), (5, -30)]), 50).values, [21, 0, 0, 0, 0, -15, 0, 0, 0]);
        assert_eq!(part(&grade(&[(0, 41)]), 0).values, [0; 9]);
    }

    #[test]
    fn lost_detail_is_what_the_adjustment_takes_to_an_end() {
        // `dark` and `light` pixels of 1000 near the ends, `border` at 0
        let picture = |dark: usize, light: usize, border: usize| {
            let mut p = vec![[128u8, 128, 128, 255]; 1000];
            p[..dark].fill([10, 10, 10, 255]);
            p[dark..dark + light].fill([245, 245, 245, 255]);
            p[1000 - border..].fill([0, 0, 0, 255]);
            p.concat()
        };
        let (darker, lighter) = (grade(&[(Grade::BLACKS, -30)]), grade(&[(Grade::WHITES, 30)]));
        assert_eq!(lost(&grade(&[]), &picture(100, 100, 100), 1), (false, false));
        assert_eq!(lost(&darker, &picture(100, 100, 0), 1), (true, false));
        assert_eq!(lost(&lighter, &picture(100, 100, 0), 1), (false, true));
        assert_eq!(lost(&darker, &picture(4, 0, 500), 1), (false, false));
        assert_eq!(lost(&darker, &picture(20, 0, 500), 1), (true, false));
        assert_eq!(lost(&darker, &[], 1), (false, false));
    }
}
