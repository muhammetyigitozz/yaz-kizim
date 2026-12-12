//! Tabla mesh'i: kayıt, geçmiş dosyası, karşılaştırma ve çizim (ısı haritası + 3D).

use crate::config::app_dir;
use eframe::egui::{self, Color32, Pos2, Sense, Shape, Stroke, Vec2};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MeshRecord {
    pub time: String,
    pub note: String,
    /// values[satır][sütun], satır 0 = ön
    pub values: Vec<Vec<f64>>,
}

impl MeshRecord {
    pub fn new(values: Vec<Vec<f64>>, note: &str) -> Self {
        MeshRecord {
            time: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
            note: note.to_string(),
            values,
        }
    }
    pub fn nx(&self) -> usize {
        self.values.first().map(|r| r.len()).unwrap_or(0)
    }
    pub fn ny(&self) -> usize {
        self.values.len()
    }
    pub fn range(&self) -> (f64, f64) {
        grid_range(&self.values)
    }
    pub fn label(&self) -> String {
        let (lo, hi) = self.range();
        if self.note.is_empty() {
            format!("{}  (fark {:.3} mm)", self.time, hi - lo)
        } else {
            format!("{}  {}  (fark {:.3} mm)", self.time, self.note, hi - lo)
        }
    }
}

pub fn grid_range(g: &[Vec<f64>]) -> (f64, f64) {
    let mut lo = f64::MAX;
    let mut hi = f64::MIN;
    for r in g {
        for &v in r {
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    (lo, hi)
}

/// b - a, aynı boyuttaysa
pub fn diff(a: &MeshRecord, b: &MeshRecord) -> Option<Vec<Vec<f64>>> {
    if a.nx() != b.nx() || a.ny() != b.ny() {
        return None;
    }
    Some(
        a.values
            .iter()
            .zip(&b.values)
            .map(|(ra, rb)| ra.iter().zip(rb).map(|(x, y)| y - x).collect())
            .collect(),
    )
}

fn history_path() -> std::path::PathBuf {
    app_dir().join("mesh_gecmisi.json")
}

pub fn load_history() -> Vec<MeshRecord> {
    std::fs::read_to_string(history_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_history(h: &[MeshRecord]) {
    if let Ok(s) = serde_json::to_string_pretty(h) {
        let _ = std::fs::write(history_path(), s);
    }
}

/// Izgarayı (u, v) ∈ [0,1] noktasında çift doğrusal örnekle.
fn sample(g: &[Vec<f64>], u: f64, v: f64) -> f64 {
    let ny = g.len();
    let nx = g[0].len();
    let fx = u * (nx - 1) as f64;
    let fy = v * (ny - 1) as f64;
    let x0 = (fx.floor() as usize).min(nx - 2);
    let y0 = (fy.floor() as usize).min(ny - 2);
    let tx = fx - x0 as f64;
    let ty = fy - y0 as f64;
    let a = g[y0][x0] * (1.0 - tx) + g[y0][x0 + 1] * tx;
    let b = g[y0 + 1][x0] * (1.0 - tx) + g[y0 + 1][x0 + 1] * tx;
    a * (1.0 - ty) + b * ty
}

/// Ortası beyaz, alçak mavi, yüksek kırmızı renk skalası.
pub fn color(v: f64, center: f64, half: f64) -> Color32 {
    let t = if half <= 1e-9 { 0.0 } else { ((v - center) / half).clamp(-1.0, 1.0) };
    let lerp = |a: f64, b: f64, t: f64| (a + (b - a) * t).round() as u8;
    if t >= 0.0 {
        Color32::from_rgb(lerp(245.0, 207.0, t), lerp(245.0, 34.0, t), lerp(245.0, 46.0, t))
    } else {
        let t = -t;
        Color32::from_rgb(lerp(245.0, 9.0, t), lerp(245.0, 105.0, t), lerp(245.0, 218.0, t))
    }
}

fn scale_of(g: &[Vec<f64>], centered_zero: bool) -> (f64, f64) {
    let (lo, hi) = grid_range(g);
    if centered_zero {
        (0.0, lo.abs().max(hi.abs()).max(0.01))
    } else {
        ((lo + hi) / 2.0, ((hi - lo) / 2.0).max(0.01))
    }
}

/// 2D ısı haritası; üst = arka, alt = ön.
pub fn heatmap(ui: &mut egui::Ui, g: &[Vec<f64>], centered_zero: bool, size: f32) {
    let (resp, painter) = ui.allocate_painter(Vec2::splat(size), Sense::hover());
    let r = resp.rect;
    if g.len() < 2 || g[0].len() < 2 {
        return;
    }
    let ny = g.len();
    let nx = g[0].len();
    let (c, h) = scale_of(g, centered_zero);
    let cw = r.width() / nx as f32;
    let ch = r.height() / ny as f32;
    for (j, row) in g.iter().enumerate() {
        for (i, &v) in row.iter().enumerate() {
            let x0 = r.left() + i as f32 * cw;
            let y0 = r.bottom() - (j + 1) as f32 * ch;
            let cell = egui::Rect::from_min_size(Pos2::new(x0, y0), Vec2::new(cw, ch));
            painter.rect_filled(cell.shrink(1.0), 3.0, color(v, c, h));
            painter.text(
                cell.center(),
                egui::Align2::CENTER_CENTER,
                format!("{:+.3}", v),
                egui::FontId::monospace(11.0),
                Color32::from_gray(20),
            );
        }
    }
    painter.text(r.center_top() + Vec2::new(0.0, -2.0), egui::Align2::CENTER_BOTTOM, "ARKA", egui::FontId::proportional(11.0), Color32::GRAY);
    painter.text(r.center_bottom() + Vec2::new(0.0, 2.0), egui::Align2::CENTER_TOP, "ÖN", egui::FontId::proportional(11.0), Color32::GRAY);
}

pub struct View3D {
    pub yaw: f32,
    pub pitch: f32,
    pub exag: f32,
}

impl Default for View3D {
    fn default() -> Self {
        View3D { yaw: -0.6, pitch: 0.75, exag: 120.0 }
    }
}

/// Fareyle döndürülebilen 3D yüzey.
pub fn surface3d(ui: &mut egui::Ui, g: &[Vec<f64>], view: &mut View3D, centered_zero: bool, size: Vec2) {
    let (resp, painter) = ui.allocate_painter(size, Sense::drag());
    if resp.dragged() {
        let d = resp.drag_delta();
        view.yaw += d.x * 0.01;
        view.pitch = (view.pitch + d.y * 0.01).clamp(0.1, 1.5);
    }
    let r = resp.rect;
    painter.rect_filled(r, 6.0, Color32::from_gray(250));
    if g.len() < 2 || g[0].len() < 2 {
        return;
    }
    let (c, h) = scale_of(g, centered_zero);
    let (lo, hi) = grid_range(g);
    let mid = (lo + hi) / 2.0;
    const N: usize = 24;
    // dünya koordinatı: x,y ∈ [-1,1], z = (değer-orta)*abartı/100 (tabla 220 mm ≈ 2 birim)
    let zf = view.exag as f64 / 110.0;
    let (sy, cy) = (view.yaw.sin(), view.yaw.cos());
    let (sp, cp) = (view.pitch.sin(), view.pitch.cos());
    let scale = r.width().min(r.height()) * 0.33;
    let center = r.center() + Vec2::new(0.0, r.height() * 0.05);
    // Dikey eksen etrafında yaw kadar döndür, sonra kamerayı pitch kadar yukarıdan
    // eğ. İzleyici önde (-y tarafında); döndürülmüş y büyüdükçe nokta uzaklaşır.
    let project = |x: f32, y: f32, z: f32| -> (Pos2, f32) {
        let xr = x * cy - y * sy;
        let yr = x * sy + y * cy;
        let up = z * cp + yr * sp; // ekranda yukarı
        let far = yr * cp - z * sp; // büyükse uzak
        (center + Vec2::new(xr * scale, -up * scale), far)
    };
    let mut quads: Vec<(f32, [Pos2; 4], Color32)> = Vec::with_capacity(N * N);
    let pt = |i: usize, j: usize| -> (f32, f32, f32, f64) {
        let u = i as f64 / N as f64;
        let v = j as f64 / N as f64;
        let val = sample(g, u, v);
        let x = (u * 2.0 - 1.0) as f32;
        let y = (v * 2.0 - 1.0) as f32;
        let z = ((val - mid) * zf) as f32;
        (x, y, z, val)
    };
    for j in 0..N {
        for i in 0..N {
            let ps = [pt(i, j), pt(i + 1, j), pt(i + 1, j + 1), pt(i, j + 1)];
            let mut depth = 0.0;
            let mut pts = [Pos2::ZERO; 4];
            let mut val = 0.0;
            for (k, p) in ps.iter().enumerate() {
                let (s, d) = project(p.0, p.1, p.2);
                pts[k] = s;
                depth += d;
                val += p.3;
            }
            quads.push((depth / 4.0, pts, color(val / 4.0, c, h)));
        }
    }
    // uzaktan yakına çiz (ressam algoritması)
    quads.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    for (_, pts, col) in quads {
        painter.add(Shape::convex_polygon(pts.to_vec(), col, Stroke::new(0.5, Color32::from_black_alpha(40))));
    }
    // ön kenar etiketi
    let (front, _) = project(0.0, -1.15, 0.0);
    painter.text(front, egui::Align2::CENTER_CENTER, "ÖN", egui::FontId::proportional(12.0), Color32::DARK_GRAY);
    let (back, _) = project(0.0, 1.15, 0.0);
    painter.text(back, egui::Align2::CENTER_CENTER, "ARKA", egui::FontId::proportional(12.0), Color32::DARK_GRAY);
    painter.text(
        r.left_bottom() + Vec2::new(8.0, -6.0),
        egui::Align2::LEFT_BOTTOM,
        format!("Sürükle: döndür   |   yükseklik farkı {:.3} mm, {}x abartılı", hi - lo, view.exag as i32),
        egui::FontId::proportional(11.0),
        Color32::GRAY,
    );
}
