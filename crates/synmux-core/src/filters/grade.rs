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

fn value(g: &Grade, i: usize) -> f64 {
    g.values[i] as f64 / 100.
}

pub fn numbers(g: &Grade) -> Numbers {
    let v = |i| value(g, i);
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
