//! The maths `core` leaves out on targets without `std`: square roots,
//! rounding and trigonometry. Accurate to f32 precision; the trigonometry
//! works in f64 inside, as it's only needed now and then (transforms, arcs).

use core::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};

pub fn sqrt(x: f32) -> f32 {
    if !(x > 0.0) || x == f32::INFINITY {
        return if x == f32::INFINITY { x } else { 0.0 };
    }
    // Programs have SSE: one instruction, exactly rounded.
    #[cfg(target_feature = "sse")]
    {
        use core::arch::x86_64::{_mm_cvtss_f32, _mm_set_ss, _mm_sqrt_ss};
        // SAFETY: the target has SSE.
        unsafe { _mm_cvtss_f32(_mm_sqrt_ss(_mm_set_ss(x))) }
    }
    // The kernel doesn't: an estimate from halving the exponent, then
    // Newton's method.
    #[cfg(not(target_feature = "sse"))]
    sqrt_soft(x)
}

#[cfg(not(target_feature = "sse"))]
fn sqrt_soft(x: f32) -> f32 {
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1FC0_0000);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    0.5 * (y + x / y)
}

pub fn floor(x: f32) -> f32 {
    if !(x.abs() < 8_388_608.0) {
        return x;
    }
    let truncated = x as i32 as f32;
    if truncated > x { truncated - 1.0 } else { truncated }
}

pub fn ceil(x: f32) -> f32 {
    -floor(-x)
}

pub fn round(x: f32) -> f32 {
    floor(x + 0.5)
}

pub fn hypot(x: f32, y: f32) -> f32 {
    sqrt(x * x + y * y)
}

/// sin and cos of an angle in radians.
pub fn sin_cos(x: f32) -> (f32, f32) {
    let x = x as f64;
    if !x.is_finite() {
        return (0.0, 1.0);
    }
    // To within ±π/4 of a multiple of π/2.
    let quarter = (x / FRAC_PI_2 + if x < 0.0 { -0.5 } else { 0.5 }) as i64;
    let r = x - quarter as f64 * FRAC_PI_2;
    let r2 = r * r;
    let s = r * (1.0 - r2 / 6.0 * (1.0 - r2 / 20.0 * (1.0 - r2 / 42.0 * (1.0 - r2 / 72.0 * (1.0 - r2 / 110.0 * (1.0 - r2 / 156.0))))));
    let c = 1.0 - r2 / 2.0 * (1.0 - r2 / 12.0 * (1.0 - r2 / 30.0 * (1.0 - r2 / 56.0 * (1.0 - r2 / 90.0 * (1.0 - r2 / 132.0)))));
    let (s, c) = match quarter.rem_euclid(4) {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    };
    (s as f32, c as f32)
}

pub fn tan(x: f32) -> f32 {
    let (s, c) = sin_cos(x);
    s / c
}

fn atan64(z: f64) -> f64 {
    let (negative, z) = (z < 0.0, z.abs());
    // atan(z) = π/2 - atan(1/z), and atan(z) = π/4 + atan((z-1)/(z+1)).
    let (base, z) = if z > 1.0 { (FRAC_PI_2, -1.0 / z) } else { (0.0, z) };
    let (base, z) = if z.abs() > 0.4142 { (base + FRAC_PI_4 * z.signum(), (z.abs() - 1.0) / (z.abs() + 1.0) * z.signum()) } else { (base, z) };
    let z2 = z * z;
    let mut term = z;
    let mut sum = 0.0;
    for k in 0..14 {
        sum += term / (2 * k + 1) as f64;
        term *= -z2;
    }
    let result = base + sum;
    if negative { -result } else { result }
}

pub fn atan2(y: f32, x: f32) -> f32 {
    let (y, x) = (y as f64, x as f64);
    let angle = if x > 0.0 {
        atan64(y / x)
    } else if x < 0.0 {
        if y >= 0.0 { atan64(y / x) + PI } else { atan64(y / x) - PI }
    } else if y > 0.0 {
        FRAC_PI_2
    } else if y < 0.0 {
        -FRAC_PI_2
    } else {
        0.0
    };
    angle as f32
}

/// e to the power `x`.
pub fn exp(x: f64) -> f64 {
    if x < -700.0 {
        return 0.0;
    }
    if x > 700.0 {
        return f64::INFINITY;
    }
    // e^x = 2^k e^r, with r within ±ln(2)/2.
    let ln2 = core::f64::consts::LN_2;
    let k = (x / ln2 + if x < 0.0 { -0.5 } else { 0.5 }) as i64;
    let r = x - k as f64 * ln2;
    let (mut term, mut sum) = (1.0, 1.0);
    for n in 1..18 {
        term *= r / n as f64;
        sum += term;
    }
    sum * f64::from_bits(((k + 1023) as u64) << 52)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_std() {
        for i in -2000..2000 {
            let x = i as f32 * 0.0137;
            let (s, c) = sin_cos(x);
            assert!((s - x.sin()).abs() < 2e-7 && (c - x.cos()).abs() < 2e-7, "{x}");
            assert!((atan2(x, 0.7) - x.atan2(0.7)).abs() < 3e-7, "{x}");
            assert!((atan2(-0.3, x) - (-0.3f32).atan2(x)).abs() < 3e-7, "{x}");
            assert_eq!(floor(x), x.floor());
            assert_eq!(ceil(x), x.ceil());
            let y = (i as f32 * 0.731).abs() + 1e-3;
            assert!((sqrt(y) - y.sqrt()).abs() <= y.sqrt() * 2e-7, "{y}");
        }
        assert_eq!(sqrt(0.0), 0.0);
        assert_eq!(sqrt(-1.0), 0.0);
        assert!((sqrt(1e30) - 1e15).abs() < 1e8);
        assert!((tan(0.5) - 0.5f32.tan()).abs() < 1e-6);
        for x in [-30.0, -2.5, -0.1, 0.0, 0.7, 3.0, 50.0] {
            assert!((exp(x) - f64::exp(x)).abs() <= f64::exp(x) * 1e-13, "{x}");
        }
    }
}
