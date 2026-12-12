//! Tabla seviye hesabı: ölçümlerden düzlem, düzlemden düğme düzeltmeleri.

use crate::config::Config;

pub const KNOBS: [&str; 4] = ["SOL ARKA", "SAĞ ARKA", "SOL ÖN", "SAĞ ÖN"];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Ok,
    Tighten,
    Loosen,
}

#[derive(Clone, Debug)]
pub struct Knob {
    pub name: &'static str,
    pub x: f64,
    pub y: f64,
    #[allow(dead_code)]
    pub z: f64,
    /// + : tabla o köşede yükselmeli
    pub delta: f64,
    pub turns: f64,
    pub action: Action,
}

#[derive(Clone, Debug)]
pub struct LevelResult {
    pub knobs: Vec<Knob>,
    pub resid: f64,
    pub spread: f64,
    pub points: Vec<(f64, f64, f64)>,
}

/// z = a + b*x + c*y (en küçük kareler)
pub fn fit_plane(pts: &[(f64, f64, f64)]) -> Option<(f64, f64, f64)> {
    let n = pts.len() as f64;
    if pts.len() < 3 {
        return None;
    }
    let (mut sx, mut sy, mut sz, mut sxx, mut syy, mut sxy, mut sxz, mut syz) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for &(x, y, z) in pts {
        sx += x;
        sy += y;
        sz += z;
        sxx += x * x;
        syy += y * y;
        sxy += x * y;
        sxz += x * z;
        syz += y * z;
    }
    let m = [[n, sx, sy], [sx, sxx, sxy], [sy, sxy, syy]];
    let v = [sz, sxz, syz];
    let det = |m: &[[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det(&m);
    if d.abs() < 1e-9 {
        return None;
    }
    let mut out = [0.0; 3];
    for (i, o) in out.iter_mut().enumerate() {
        let mut mi = m;
        for r in 0..3 {
            mi[r][i] = v[r];
        }
        *o = det(&mi) / d;
    }
    Some((out[0], out[1], out[2]))
}

pub fn compute(points: &[(f64, f64, f64)], cfg: &Config) -> Option<LevelResult> {
    let (a, b, c) = fit_plane(points)?;
    let plane = |x: f64, y: f64| a + b * x + c * y;
    let pos = [
        ("SOL ARKA", cfg.knob_xl, cfg.knob_yb),
        ("SAĞ ARKA", cfg.knob_xr, cfg.knob_yb),
        ("SOL ÖN", cfg.knob_xl, cfg.knob_yf),
        ("SAĞ ÖN", cfg.knob_xr, cfg.knob_yf),
    ];
    let zs: Vec<f64> = pos.iter().map(|&(_, x, y)| plane(x, y)).collect();
    let reference = match pos.iter().position(|p| p.0 == cfg.reference) {
        Some(i) => zs[i],
        None => zs.iter().sum::<f64>() / 4.0,
    };
    let knobs = pos
        .iter()
        .zip(zs.iter())
        .map(|(&(name, x, y), &z)| {
            let delta = reference - z;
            let action = if delta.abs() <= cfg.tol {
                Action::Ok
            } else if delta > 0.0 {
                Action::Loosen
            } else {
                Action::Tighten
            };
            Knob { name, x, y, z, delta, turns: delta / cfg.pitch, action }
        })
        .collect::<Vec<_>>();
    let resid = points.iter().map(|&(x, y, z)| (z - plane(x, y)).abs()).fold(0.0, f64::max);
    let mx = zs.iter().cloned().fold(f64::MIN, f64::max);
    let mn = zs.iter().cloned().fold(f64::MAX, f64::min);
    Some(LevelResult { knobs, resid, spread: mx - mn, points: points.to_vec() })
}

/// 0.43 tur -> "3/8 tur (~155°)"
pub fn turn_text(turns: f64) -> String {
    let eighths = (turns.abs() * 8.0).round() as i64;
    if eighths == 0 {
        return "dokunma".into();
    }
    let (whole, rem) = (eighths / 8, eighths % 8);
    let frac = ["", "1/8", "1/4", "3/8", "1/2", "5/8", "3/4", "7/8"][rem as usize];
    let s = match (whole, frac.is_empty()) {
        (0, _) => frac.to_string(),
        (w, true) => format!("{}", w),
        (w, false) => format!("{} {}", w, frac),
    };
    format!("{} tur (~{}°)", s, (turns.abs() * 360.0).round())
}

/// CR Touch'ın ulaşabileceği dikdörtgen (prob koordinatları)
pub fn probe_rect(cfg: &Config) -> Result<(f64, f64, f64, f64), String> {
    let m = cfg.margin;
    let b = cfg.bed_size;
    let x_lo = m.max(cfg.probe_ox + m);
    let x_hi = (b - m).min(b + cfg.probe_ox - 5.0);
    let y_lo = m.max(cfg.probe_oy + m);
    let y_hi = (b - m).min(b + cfg.probe_oy - 5.0);
    if x_hi - x_lo < 50.0 || y_hi - y_lo < 50.0 {
        return Err("Ölçüm alanı çok küçük; kenar payını düşür.".into());
    }
    Ok((x_lo, x_hi, y_lo, y_hi))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_side_high_means_tighten_right() {
        let cfg = Config::default();
        let pl = |x: f64, y: f64| 0.002 * x - 0.001 * y + 0.1;
        let pts: Vec<_> = [(25.0, 25.0), (183.0, 25.0), (183.0, 154.0), (25.0, 154.0)]
            .iter()
            .map(|&(x, y)| (x, y, pl(x, y)))
            .collect();
        let r = compute(&pts, &cfg).unwrap();
        let k = |n: &str| r.knobs.iter().find(|k| k.name == n).unwrap().clone();
        assert_eq!(k("SAĞ ÖN").action, Action::Tighten);
        assert_eq!(k("SOL ARKA").action, Action::Loosen);
        assert!(r.resid < 1e-9);
        assert!((k("SAĞ ÖN").delta + 0.255).abs() < 1e-6);
        assert_eq!(turn_text(-0.255 / 0.7), "3/8 tur (~131°)");
    }
}
