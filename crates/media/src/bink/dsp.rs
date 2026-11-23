//! FFT, real DFT and DCT-III used by the Bink audio decoder.
//!
//! Port of `src/common/{fft,rdft,dct}.cpp`, which are in turn based on FFmpeg's `fft.c`,
//! `rdft.c` and `dct.c`. The butterflies are transcribed one to one from the C++ macros so
//! that the float operations happen in the same order.

use super::tables::{cos_table, sin_table, COS_16};

/// A complex sample, as the C++ `Complex` (interleaved re/im floats).
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(super) struct Complex {
    pub re: f32,
    pub im: f32,
}

/// `BF(x, y, a, b)` from the C++ sources: returns `(a - b, a + b)`.
#[inline]
fn bf(a: f32, b: f32) -> (f32, f32) {
    (a - b, a + b)
}

/// `TRANSFORM` / `TRANSFORM_ZERO` (with `zero`) followed by `BUTTERFLIES`, on `z[i0..i3]`.
#[inline]
#[allow(clippy::too_many_arguments)]
fn transform(z: &mut [Complex], idx: [usize; 4], wre: f32, wim: f32, zero: bool) {
    let [i0, i1, i2, i3] = idx;
    let (t1, t2, t5, t6) = if zero {
        (z[i2].re, z[i2].im, z[i3].re, z[i3].im)
    } else {
        let a2 = z[i2];
        let a3 = z[i3];
        (
            a2.re * wre + a2.im * wim,
            a2.im * wre - a2.re * wim,
            a3.re * wre - a3.im * wim,
            a3.im * wre + a3.re * wim,
        )
    };

    let (t3, t5) = bf(t5, t1);
    let (a2re, a0re) = bf(z[i0].re, t5);
    z[i2].re = a2re;
    z[i0].re = a0re;
    let (a3im, a1im) = bf(z[i1].im, t3);
    z[i3].im = a3im;
    z[i1].im = a1im;
    let (t4, t6) = bf(t2, t6);
    let (a3re, a1re) = bf(z[i1].re, t4);
    z[i3].re = a3re;
    z[i1].re = a1re;
    let (a2im, a0im) = bf(z[i0].im, t6);
    z[i2].im = a2im;
    z[i0].im = a0im;
}

const SQRTHALF: f32 = std::f32::consts::FRAC_1_SQRT_2;

fn fft4(z: &mut [Complex]) {
    let (t3, t1) = bf(z[0].re, z[1].re);
    let (t8, t6) = bf(z[3].re, z[2].re);
    let (v2re, v0re) = bf(t1, t6);
    z[2].re = v2re;
    z[0].re = v0re;
    let (t4, t2) = bf(z[0].im, z[1].im);
    let (t7, t5) = bf(z[2].im, z[3].im);
    let (v3im, v1im) = bf(t4, t8);
    z[3].im = v3im;
    z[1].im = v1im;
    let (v3re, v1re) = bf(t3, t7);
    z[3].re = v3re;
    z[1].re = v1re;
    let (v2im, v0im) = bf(t2, t5);
    z[2].im = v2im;
    z[0].im = v0im;
}

fn fft8(z: &mut [Complex]) {
    fft4(&mut z[..4]);
    let (t1, z5re) = bf(z[4].re, -z[5].re);
    z[5].re = z5re;
    let (t2, z5im) = bf(z[4].im, -z[5].im);
    z[5].im = z5im;
    let (t3, z7re) = bf(z[6].re, -z[7].re);
    z[7].re = z7re;
    let (t4, z7im) = bf(z[6].im, -z[7].im);
    z[7].im = z7im;
    let (t8, t1) = bf(t3, t1);
    let (t7, t2) = bf(t2, t4);
    let (z4re, z0re) = bf(z[0].re, t1);
    z[4].re = z4re;
    z[0].re = z0re;
    let (z4im, z0im) = bf(z[0].im, t2);
    z[4].im = z4im;
    z[0].im = z0im;
    let (z6re, z2re) = bf(z[2].re, t7);
    z[6].re = z6re;
    z[2].re = z2re;
    let (z6im, z2im) = bf(z[2].im, t8);
    z[6].im = z6im;
    z[2].im = z2im;
    transform(z, [1, 3, 5, 7], SQRTHALF, SQRTHALF, false);
}

fn fft16(z: &mut [Complex]) {
    fft8(&mut z[..8]);
    fft4(&mut z[8..12]);
    fft4(&mut z[12..16]);
    let cos = &COS_16;
    transform(z, [0, 4, 8, 12], 0.0, 0.0, true);
    transform(z, [2, 6, 10, 14], SQRTHALF, SQRTHALF, false);
    transform(z, [1, 5, 9, 13], cos[1], cos[3], false);
    transform(z, [3, 7, 11, 15], cos[3], cos[1], false);
}

/// The `pass` / `pass_big` loop: `z` holds `8 * n` entries, `wre` the cosine table of the
/// transform size. Port of the C++ `PASS` macro.
fn pass(z: &mut [Complex], wre: &[f32], n: usize) {
    let o1 = 2 * n;
    let o2 = 4 * n;
    let o3 = 6 * n;

    transform(z, [0, o1, o2, o3], 0.0, 0.0, true);
    transform(z, [1, o1 + 1, o2 + 1, o3 + 1], wre[1], wre[o1 - 1], false);
    // The C++ loop runs `n - 1` times (`n--` then do/while(--n)), advancing `wre` by +2 and
    // `wim` (which starts at `wre + o1`) by -2 each time.
    for b in 1..n {
        let zb = 2 * b;
        let wr = 2 * b;
        let wi = o1 - 2 * b;
        transform(z, [zb, zb + o1, zb + o2, zb + o3], wre[wr], wre[wi], false);
        transform(
            z,
            [zb + 1, zb + o1 + 1, zb + o2 + 1, zb + o3 + 1],
            wre[wr + 1],
            wre[wi - 1],
            false,
        );
    }
}

/// Split-radix FFT on `1 << bits` complex values, `bits >= 2`.
fn fft_dispatch(z: &mut [Complex], bits: u32) {
    match bits {
        2 => fft4(z),
        3 => fft8(z),
        4 => fft16(z),
        _ => {
            let n = 1usize << bits;
            let n4 = n / 4;
            fft_dispatch(&mut z[..n / 2], bits - 1);
            fft_dispatch(&mut z[2 * n4..3 * n4], bits - 2);
            fft_dispatch(&mut z[3 * n4..4 * n4], bits - 2);
            pass(z, cos_table(bits), n4 / 2);
        }
    }
}

/// Complex FFT with the FFmpeg-style bit-reversal permutation.
pub(super) struct Fft {
    bits: u32,
    rev_tab: Vec<u16>,
}

impl Fft {
    pub fn new(bits: u32, inverse: bool) -> Self {
        let n = 1usize << bits;
        let mut rev_tab = vec![0u16; n];
        for i in 0..n {
            let idx = (-split_radix_permutation(i, n, inverse)) & (n as i64 - 1);
            rev_tab[idx as usize] = i as u16;
        }
        Fft { bits, rev_tab }
    }

    pub fn permute(&self, z: &mut [Complex]) {
        let np = 1usize << self.bits;
        let mut tmp = vec![Complex::default(); np];
        for j in 0..np {
            tmp[self.rev_tab[j] as usize] = z[j];
        }
        z[..np].copy_from_slice(&tmp);
    }

    pub fn calc(&self, z: &mut [Complex]) {
        fft_dispatch(z, self.bits);
    }
}

fn split_radix_permutation(i: usize, n: usize, inverse: bool) -> i64 {
    if n <= 2 {
        return (i & 1) as i64;
    }
    let mut m = n >> 1;
    if i & m == 0 {
        return split_radix_permutation(i, m, inverse) * 2;
    }
    m >>= 1;
    if inverse == (i & m == 0) {
        split_radix_permutation(i, m, inverse) * 4 + 1
    } else {
        split_radix_permutation(i, m, inverse) * 4 - 1
    }
}

/// Which of the two real transforms the Bink code needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RdftKind {
    /// `IDFT_C2R`, used by the DCT.
    IdftC2R,
    /// `DFT_C2R`, used by the RDFT audio codec.
    DftC2R,
}

/// Inverse real DFT of `1 << bits` floats, in place. Port of `Common::RDFT`.
pub(super) struct Rdft {
    bits: u32,
    sign: f32,
    fft: Fft,
    /// Offset into the sine table (non-zero for `DftC2R`).
    sin_off: usize,
}

impl Rdft {
    pub fn new(bits: u32, kind: RdftKind) -> Self {
        assert!((4..=16).contains(&bits), "RDFT size out of range");
        let sign = match kind {
            RdftKind::IdftC2R => -1.0,
            RdftKind::DftC2R => 1.0,
        };
        let n = 1usize << bits;
        Rdft {
            bits,
            sign,
            // Both kinds are inverse transforms; the FFT is inverse only for `IdftC2R`.
            fft: Fft::new(bits - 1, kind == RdftKind::IdftC2R),
            sin_off: if kind == RdftKind::DftC2R { n >> 2 } else { 0 },
        }
    }

    pub fn calc(&self, data: &mut [f32]) {
        let n = 1usize << self.bits;
        let tcos = cos_table(self.bits);
        let tsin = &sin_table(self.bits)[self.sin_off..];
        let k1 = 0.5f32;
        let k2 = 0.5f32 - 1.0;

        // i = 0 is special because the DC and Nyquist terms are real.
        let dc = data[0];
        data[0] = dc + data[1];
        data[1] = dc - data[1];

        let mut i = 1;
        while i < (n >> 2) {
            let i1 = 2 * i;
            let i2 = n - i1;
            let ev_re = k1 * (data[i1] + data[i2]);
            let od_im = -k2 * (data[i1] - data[i2]);
            let ev_im = k1 * (data[i1 + 1] - data[i2 + 1]);
            let od_re = k2 * (data[i1 + 1] + data[i2 + 1]);

            data[i1] = ev_re + od_re * tcos[i] - od_im * tsin[i];
            data[i1 + 1] = ev_im + od_im * tcos[i] + od_re * tsin[i];
            data[i2] = ev_re - od_re * tcos[i] + od_im * tsin[i];
            data[i2 + 1] = -ev_im + od_im * tcos[i] + od_re * tsin[i];
            i += 1;
        }

        data[2 * i + 1] *= self.sign;

        // Inverse: scale DC and run the complex FFT over the packed data.
        data[0] *= k1;
        data[1] *= k1;
        let mut z: Vec<Complex> = data[..n]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| Complex { re: c[0], im: c[1] })
            .collect();
        self.fft.permute(&mut z);
        self.fft.calc(&mut z);
        for (k, c) in z.iter().enumerate() {
            data[2 * k] = c.re;
            data[2 * k + 1] = c.im;
        }
    }
}

/// DCT-III of `1 << bits` floats, in place. Port of `Common::DCT` with `DCT_III`.
pub(super) struct Dct {
    bits: u32,
    csc2: Vec<f32>,
    rdft: Rdft,
}

impl Dct {
    pub fn new(bits: u32) -> Self {
        let n = 1usize << bits;
        let csc2 = (0..n / 2)
            .map(|i| {
                let angle = std::f64::consts::PI / (2 * n) as f64 * (2 * i + 1) as f64;
                (0.5 / angle.sin()) as f32
            })
            .collect();
        Dct {
            bits,
            csc2,
            rdft: Rdft::new(bits, RdftKind::IdftC2R),
        }
    }

    pub fn calc(&self, data: &mut [f32]) {
        let n = 1usize << self.bits;
        let tcos = cos_table(self.bits + 2);
        // SIN(n, x) = tcos[n - x], COS(n, x) = tcos[x] in the C++ macros.
        let inv_n = 1.0f32 / n as f32;

        let next = data[n - 1];
        let mut i = n - 2;
        while i >= 2 {
            let val1 = data[i];
            let val2 = data[i - 1] - data[i + 1];
            let c = tcos[i];
            let s = tcos[n - i];
            data[i] = c * val1 + s * val2;
            data[i + 1] = s * val1 - c * val2;
            i -= 2;
        }

        data[1] = 2.0 * next;
        self.rdft.calc(data);

        for i in 0..(n / 2) {
            let mut tmp1 = data[i] * inv_n;
            let tmp2 = data[n - i - 1] * inv_n;
            let csc = self.csc2[i] * (tmp1 - tmp2);
            tmp1 += tmp2;
            data[i] = tmp1 + csc;
            data[n - i - 1] = tmp1 - csc;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Naive O(n^2) inverse DFT used as the reference: x[k] = sum_j X[j] e^{+2 pi i jk / n}.
    fn naive_idft(input: &[Complex]) -> Vec<Complex> {
        let n = input.len();
        (0..n)
            .map(|k| {
                let mut acc = (0.0f64, 0.0f64);
                for (j, c) in input.iter().enumerate() {
                    let ang = 2.0 * std::f64::consts::PI * (j * k) as f64 / n as f64;
                    let (s, co) = ang.sin_cos();
                    let (re, im) = (c.re as f64, c.im as f64);
                    acc.0 += re * co - im * s;
                    acc.1 += re * s + im * co;
                }
                Complex {
                    re: acc.0 as f32,
                    im: acc.1 as f32,
                }
            })
            .collect()
    }

    #[test]
    fn fft_matches_naive_dft_up_to_permutation() {
        // The FFT output is in bit-reversed order before `permute`; permute then calc should
        // give the natural-order DFT of the (reversed) input. Check the inverse transform
        // on sizes 4..=64 against the naive reference.
        for bits in 2..=6u32 {
            let n = 1usize << bits;
            let input: Vec<Complex> = (0..n)
                .map(|i| Complex {
                    re: ((i * 7 + 3) % 11) as f32 - 5.0,
                    im: ((i * 5 + 1) % 13) as f32 - 6.0,
                })
                .collect();
            let fft = Fft::new(bits, true);
            let mut z = input.clone();
            fft.permute(&mut z);
            fft.calc(&mut z);
            let expect = naive_idft(&input);
            for (got, want) in z.iter().zip(expect.iter()) {
                assert!(
                    (got.re - want.re).abs() < 1e-3,
                    "bits {bits}: {got:?} vs {want:?}"
                );
                assert!(
                    (got.im - want.im).abs() < 1e-3,
                    "bits {bits}: {got:?} vs {want:?}"
                );
            }
        }
    }

    #[test]
    fn dct3_of_dc_is_flat() {
        // A DC-only DCT-III input must produce a constant output.
        let bits = 4;
        let n = 1usize << bits;
        let dct = Dct::new(bits);
        let mut data = vec![0.0f32; n];
        data[0] = 1.0;
        dct.calc(&mut data);
        let first = data[0];
        for v in &data {
            assert!((v - first).abs() < 1e-4, "not flat: {data:?}");
        }
    }
}
