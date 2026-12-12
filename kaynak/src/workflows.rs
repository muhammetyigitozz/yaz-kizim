//! Çok adımlı işler: seviye ölçümü, mesh, PID, kararlılık testi, E-steps,
//! Z offset, SD'ye yükleme. Hepsi ayrı iş parçacığında çalışır ve durumu
//! `Wf` içine yazar; arayüz buradan okur.

use crate::config::Config;
use crate::gcode;
use crate::level::{self, LevelResult};
use crate::printer::{Job, JobKind, JobState, Printer};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Stability {
    pub label: String,
    pub heater: &'static str,
    pub target: f64,
    pub mean: f64,
    pub std: f64,
    pub min: f64,
    pub max: f64,
    pub series: Vec<[f64; 2]>,
}

#[derive(Default)]
pub struct Wf {
    pub running: bool,
    pub name: String,
    pub status: String,
    pub error: Option<String>,
    pub level: Option<LevelResult>,
    pub new_mesh: Option<Vec<Vec<f64>>>,
    pub pid_result: Option<String>,
    pub stability: Vec<Stability>,
    pub esteps_current: Option<f64>,
    pub esteps_extruded: bool,
    pub zoff_old: Option<f64>,
    pub zoff_ready: bool,
    pub sd_supported: Option<bool>,
    pub probe_offset: Option<(f64, f64, f64)>,
}

pub type WfRef = Arc<Mutex<Wf>>;

pub struct Ctx {
    pub p: Printer,
    pub wf: WfRef,
    pub cfg: Config,
}

impl Ctx {
    pub fn status(&self, s: impl Into<String>) {
        self.wf.lock().unwrap().status = s.into();
    }
    fn q(&self, lines: &[&str], secs: u64) -> Result<Vec<String>, String> {
        let r = self.p.query(lines, Duration::from_secs(secs))?;
        if r.iter().any(|l| l.contains("Unknown command")) {
            return Err(format!("Firmware bu komutu tanımıyor: {}", lines.join(", ")));
        }
        Ok(r)
    }
}

/// Bir işi arka planda başlatır. Zaten iş varsa false döner.
pub fn start(p: &Printer, wf: &WfRef, cfg: &Config, name: &str, f: impl FnOnce(&Ctx) -> Result<(), String> + Send + 'static) -> bool {
    {
        let mut w = wf.lock().unwrap();
        if w.running {
            return false;
        }
        w.running = true;
        w.name = name.to_string();
        w.status = "Başlıyor...".into();
        w.error = None;
    }
    let ctx = Ctx { p: p.clone(), wf: wf.clone(), cfg: cfg.clone() };
    std::thread::spawn(move || {
        let r = f(&ctx);
        let mut w = ctx.wf.lock().unwrap();
        w.running = false;
        match r {
            Ok(()) => {
                if w.status == "Başlıyor..." {
                    w.status = "Bitti.".into();
                }
            }
            Err(e) => {
                w.status = format!("Hata: {}", e);
                w.error = Some(e);
            }
        }
    });
    true
}

fn heat_bed(c: &Ctx, t: u32) -> Result<(), String> {
    if t > 0 {
        c.status(format!("Tabla {} °C'ye ısınıyor...", t));
        c.q(&[&format!("M140 S{}", t), &format!("M190 S{}", t)], 1200)?;
    }
    Ok(())
}

fn read_offsets(c: &Ctx) -> (f64, f64) {
    match c.p.q1("M851", 15).ok().and_then(|r| gcode::parse_probe_offset(&r)) {
        Some((x, y, z)) => {
            c.wf.lock().unwrap().probe_offset = Some((x, y, z));
            (x, y)
        }
        None => (c.cfg.probe_ox, c.cfg.probe_oy),
    }
}

// ------------------------------------------------------------- seviye

pub fn level_measure(c: &Ctx) -> Result<(), String> {
    let mut cfg = c.cfg.clone();
    let (ox, oy) = read_offsets(c);
    cfg.probe_ox = ox;
    cfg.probe_oy = oy;
    let (x_lo, x_hi, y_lo, y_hi) = level::probe_rect(&cfg)?;
    heat_bed(c, cfg.level_bed_temp)?;
    c.status("Home alınıyor (G28)...");
    c.q(&["G28"], 600)?;
    let _ = c.p.q1("M420 S0", 10);

    let pts = [(x_lo, y_lo), (x_hi, y_lo), (x_hi, y_hi), (x_lo, y_hi)];
    let mut measured = Vec::new();
    let mut warn = Vec::new();
    let mut g30_ok = true;
    'outer: for (i, &(x, y)) in pts.iter().enumerate() {
        let mut zs = Vec::new();
        for k in 0..cfg.samples.max(1) {
            c.status(format!("Ölçülüyor: köşe {}/4, deneme {}", i + 1, k + 1));
            let r = c.p.q1(&format!("G30 X{:.1} Y{:.1}", x, y), 180)?;
            if r.iter().any(|l| l.contains("Unknown command")) {
                g30_ok = false;
                break 'outer;
            }
            let z = r
                .iter()
                .find_map(|l| gcode::parse_g30(l))
                .map(|v| v.2)
                .ok_or_else(|| format!("G30 yanıtında ölçüm yok: {}", r.last().cloned().unwrap_or_default()))?;
            zs.push(z);
        }
        let spread = zs.iter().cloned().fold(f64::MIN, f64::max) - zs.iter().cloned().fold(f64::MAX, f64::min);
        if spread > 0.03 {
            warn.push(format!("köşe {}: tekrar ölçümler {:.3} mm farklı", i + 1, spread));
        }
        measured.push((x, y, zs.iter().sum::<f64>() / zs.len() as f64));
    }

    if !g30_ok {
        c.status("G30 desteklenmiyor; G29 mesh ile ölçülüyor (birkaç dakika)...");
        c.q(&["G29"], 1800)?;
        let r = c.p.q1("M420 V", 30)?;
        let g = gcode::parse_mesh(&r).ok_or("Mesh verisi okunamadı.")?;
        let (ny, nx) = (g.len(), g[0].len());
        measured.clear();
        for (j, row) in g.iter().enumerate() {
            for (i, &z) in row.iter().enumerate() {
                let x = x_lo + (x_hi - x_lo) * i as f64 / (nx - 1) as f64;
                let y = y_lo + (y_hi - y_lo) * j as f64 / (ny - 1) as f64;
                measured.push((x, y, z));
            }
        }
        c.wf.lock().unwrap().new_mesh = Some(g);
    }

    let _ = c.q(&["G1 Z30 F600", &format!("G1 X{:.0} F3000", cfg.bed_size / 2.0), "M420 S1"], 60);
    let res = level::compute(&measured, &cfg).ok_or("Düzlem hesaplanamadı.")?;
    let mut w = c.wf.lock().unwrap();
    w.level = Some(res);
    w.status = if warn.is_empty() {
        "Ölçüm bitti. Düğmeleri gösterildiği gibi çevir, sonra yeniden ölç.".into()
    } else {
        format!("Ölçüm bitti, ama dikkat: {}. Tabla ya da prob oynuyor olabilir.", warn.join("; "))
    };
    Ok(())
}

// ------------------------------------------------------------- mesh

pub fn mesh(c: &Ctx, fresh: bool) -> Result<(), String> {
    let mut from_g29 = None;
    if fresh {
        heat_bed(c, c.cfg.level_bed_temp)?;
        c.status("Home alınıyor (G28)...");
        c.q(&["G28"], 600)?;
        c.status("Mesh ölçülüyor (G29), birkaç dakika sürer...");
        let r = c.q(&["G29"], 1800)?;
        from_g29 = gcode::parse_mesh(&r);
        let _ = c.p.q1("M500", 20);
        let _ = c.q(&["M420 S1", "G1 Z30 F600"], 60);
    }
    let g = match from_g29 {
        Some(g) => g,
        None => {
            c.status("Mesh okunuyor (M420 V)...");
            let mut r = c.p.q1("M420 V", 30)?;
            let mut g = gcode::parse_mesh(&r);
            if g.is_none() {
                // bazı firmware'ler ızgarayı ancak açıkça istenen biçimde yazar
                if let Ok(r2) = c.p.q1("M420 V1 T1", 30) {
                    g = gcode::parse_mesh(&r2);
                    r.extend(r2);
                }
            }
            g.ok_or_else(|| {
                let raw: Vec<&str> = r.iter().map(|s| s.as_str()).filter(|l| !l.starts_with("T:") && !l.contains("busy")).take(15).collect();
                format!(
                    "Mesh okunamadı. Yazıcının cevabı:\n{}\n\nBu metni geliştiriciye gönderirsen okuyucu bu biçime göre düzeltilebilir.",
                    if raw.is_empty() { "(boş)".to_string() } else { raw.join("\n") }
                )
            })?
        }
    };
    let mut w = c.wf.lock().unwrap();
    w.status = format!("Mesh alındı ({}x{}).", g[0].len(), g.len());
    w.new_mesh = Some(g);
    Ok(())
}

// ------------------------------------------------------------- PID

pub fn pid(c: &Ctx, bed: bool) -> Result<(), String> {
    let (e, t) = if bed { (-1, c.cfg.pid_bed_temp) } else { (0, c.cfg.pid_hot_temp) };
    if !bed {
        // parça fanı baskıdaki gibi açık olsun
        let _ = c.p.q1("M106 S255", 10);
    }
    c.status(format!(
        "PID otomatik ayarı: {} {} °C, {} döngü. Birkaç dakika sürer, yazıcıdan uzaklaşma.",
        if bed { "tabla" } else { "nozul" },
        t,
        c.cfg.pid_cycles
    ));
    let r = c.q(&[&format!("M303 E{} S{} C{} U1", e, t, c.cfg.pid_cycles)], 2400);
    let _ = c.p.q1("M106 S0", 10);
    let _ = c.p.q1(if bed { "M140 S0" } else { "M104 S0" }, 10);
    let r = r?;
    if r.iter().any(|l| l.to_lowercase().contains("pid autotune failed")) {
        return Err("PID ayarı başarısız oldu (sıcaklık hedefe ulaşmadı ya da zaman aşımı).".into());
    }
    let vals: Vec<String> = r
        .iter()
        .filter(|l| l.contains("Kp") || l.contains("#define") || l.contains("Ki") || l.contains("Kd"))
        .cloned()
        .collect();
    let _ = c.p.q1("M500", 20);
    let mut w = c.wf.lock().unwrap();
    w.pid_result = Some(if vals.is_empty() { "Değerler uygulandı (çıktıda katsayı satırı görünmedi).".into() } else { vals.join("\n") });
    w.status = "PID ayarı bitti, değerler uygulandı ve kaydedildi (M500).".into();
    Ok(())
}

/// Isıtıcıyı hedefte tutup salınımı ölçer: PID öncesi/sonrası karşılaştırma için.
pub fn stability(c: &Ctx, bed: bool, label: &str, secs: u64) -> Result<(), String> {
    let t = if bed { c.cfg.pid_bed_temp } else { c.cfg.pid_hot_temp } as f64;
    c.status(format!("{} {} °C'ye ısınıyor...", if bed { "Tabla" } else { "Nozul" }, t));
    if bed {
        c.q(&[&format!("M140 S{}", t), &format!("M190 S{}", t)], 1500)?;
    } else {
        let _ = c.p.q1("M106 S255", 10);
        c.q(&[&format!("M104 S{}", t), &format!("M109 S{}", t)], 900)?;
    }
    // hedefe ilk ulaşmadan sonra 20 sn otursun
    std::thread::sleep(Duration::from_secs(20));
    let start = Instant::now();
    let mut series = Vec::new();
    while start.elapsed() < Duration::from_secs(secs) {
        c.status(format!("Kararlılık ölçülüyor: {} / {} sn", start.elapsed().as_secs(), secs));
        // sıcaklık güncellemesi için M105 (otomatik rapor yoksa)
        let _ = c.p.q1("M105", 10);
        if let Some(s) = c.p.shared.lock().unwrap().last {
            series.push([start.elapsed().as_secs_f64(), if bed { s.bed } else { s.hot }]);
        }
        std::thread::sleep(Duration::from_millis(1000));
    }
    let _ = c.p.q1(if bed { "M140 S0" } else { "M104 S0" }, 10);
    let _ = c.p.q1("M106 S0", 10);
    if series.len() < 5 {
        return Err("Yeterli sıcaklık verisi alınamadı.".into());
    }
    let n = series.len() as f64;
    let mean = series.iter().map(|p| p[1]).sum::<f64>() / n;
    let std = (series.iter().map(|p| (p[1] - mean).powi(2)).sum::<f64>() / n).sqrt();
    let min = series.iter().map(|p| p[1]).fold(f64::MAX, f64::min);
    let max = series.iter().map(|p| p[1]).fold(f64::MIN, f64::max);
    let mut w = c.wf.lock().unwrap();
    w.stability.retain(|s| !(s.label == label && s.heater == if bed { "Tabla" } else { "Nozul" }));
    w.stability.push(Stability {
        label: label.to_string(),
        heater: if bed { "Tabla" } else { "Nozul" },
        target: t,
        mean,
        std,
        min,
        max,
        series,
    });
    w.status = format!("{} testi bitti: ±{:.2} °C salınım (std).", label, std);
    Ok(())
}

// ------------------------------------------------------------- E-steps

pub fn esteps_prepare(c: &Ctx) -> Result<(), String> {
    c.status("Mevcut E adım değeri okunuyor (M503)...");
    let r = c.p.q1("M503", 20)?;
    let e = gcode::parse_esteps(&r).ok_or("M92 E değeri bulunamadı.")?;
    {
        let mut w = c.wf.lock().unwrap();
        w.esteps_current = Some(e);
        w.esteps_extruded = false;
    }
    c.status("Nozul 200 °C'ye ısınıyor...");
    c.q(&["M104 S200", "M109 S200"], 900)?;
    c.status(format!(
        "Hazır. Mevcut E = {:.2}. Filamente ekstrüderin girişinden 120 mm yukarıya işaret koy, sonra '100 mm it'e bas.",
        e
    ));
    Ok(())
}

pub fn esteps_extrude(c: &Ctx) -> Result<(), String> {
    c.status("100 mm filament itiliyor (yaklaşık 100 sn)...");
    c.q(&["M83", "G1 E100 F60", "M400"], 400)?;
    let mut w = c.wf.lock().unwrap();
    w.esteps_extruded = true;
    w.status = "Bitti. İşaretle ekstrüder girişi arasında kalan mesafeyi kumpasla ölç ve gir.".into();
    Ok(())
}

// ------------------------------------------------------------- Z offset

pub fn zoffset_prepare(c: &Ctx) -> Result<(), String> {
    let (_, _) = read_offsets(c);
    let z = c.wf.lock().unwrap().probe_offset.map(|o| o.2).ok_or("M851 ile mevcut Z offset okunamadı.")?;
    c.wf.lock().unwrap().zoff_old = Some(z);
    c.status("Tabla 60 °C, nozul 150 °C'ye ısınıyor...");
    c.q(&["M140 S60", "M104 S150", "M190 S60", "M109 S150"], 1500)?;
    c.status("Home alınıyor (G28)...");
    c.q(&["G28"], 600)?;
    let mid = c.cfg.bed_size / 2.0;
    c.q(&["G90", "G1 Z5 F600", &format!("G1 X{:.0} Y{:.0} F3000", mid, mid), "M211 S0", "G1 Z0 F300", "M400"], 120)?;
    let mut w = c.wf.lock().unwrap();
    w.zoff_ready = true;
    w.status = "Nozul Z=0'da. Altına A4 kâğıdı koy, aşağıdaki düğmelerle kâğıt hafif sürtünene kadar indir.".into();
    Ok(())
}

// ------------------------------------------------------------- SD kart

pub fn sd_test(c: &Ctx) -> Result<(), String> {
    c.status("SD kart yazma desteği deneniyor...");
    let _ = c.p.q1("M21", 15);
    let r = c.p.q1("M28 TESTEK.GCO", 20)?;
    let txt = r.join(" ").to_lowercase();
    if txt.contains("unknown") || txt.contains("open failed") || txt.contains("failed") {
        c.wf.lock().unwrap().sd_supported = Some(false);
        let _ = c.p.q1("M29", 10);
        return Err(format!("SD karta yazılamıyor: {}", r.join(" | ")));
    }
    let _ = c.p.q1("M117 test", 10);
    let r2 = c.p.q1("M29", 20)?;
    let _ = c.p.q1("M30 TESTEK.GCO", 15);
    let ok = r.iter().any(|l| l.contains("Writing to file")) || r2.iter().any(|l| l.contains("Done saving"));
    let mut w = c.wf.lock().unwrap();
    w.sd_supported = Some(ok);
    w.status = if ok {
        "SD karta USB'den yazma çalışıyor.".into()
    } else {
        format!("Yanıt beklenenden farklı: {} / {}", r.join(" "), r2.join(" "))
    };
    Ok(())
}

pub fn sd_upload(c: &Ctx, path: String, then_print: bool) -> Result<(), String> {
    let text = std::fs::read_to_string(&path).map_err(|e| format!("Dosya okunamadı: {}", e))?;
    let name = gcode::sd_name(&path);
    let job = Job::from_text(&name, &text, JobKind::Upload);
    let total = job.lines.len();
    let _ = c.p.q1("M21", 15);
    let r = c.p.q1(&format!("M28 {}", name), 20)?;
    let txt = r.join(" ").to_lowercase();
    if txt.contains("unknown") || txt.contains("failed") {
        let _ = c.p.q1("M29", 10);
        return Err(format!("SD karta yazma başlatılamadı: {}", r.join(" | ")));
    }
    c.p.cmd(crate::printer::Cmd::StartJob(job));
    let t0 = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let st = c.p.shared.lock().unwrap().job.clone();
        let Some(st) = st else { continue };
        if st.kind != JobKind::Upload {
            continue;
        }
        match &st.state {
            JobState::Running => {
                let el = t0.elapsed().as_secs_f64().max(0.1);
                let rate = st.acked as f64 / el;
                let rem = if rate > 0.0 { (total - st.acked) as f64 / rate } else { 0.0 };
                c.status(format!(
                    "SD'ye yazılıyor: {} — %{:.1}  ({}/{} satır, kalan ~{:.0} dk)",
                    name,
                    st.acked as f64 * 100.0 / total.max(1) as f64,
                    st.acked,
                    total,
                    rem / 60.0
                ));
            }
            JobState::Done => break,
            JobState::Cancelled => return Err("Yükleme iptal edildi.".into()),
            JobState::Failed(e) => return Err(format!("Yükleme başarısız: {}", e)),
        }
    }
    c.q(&["M29"], 30)?;
    if then_print {
        c.status(format!("{} karttan basılıyor...", name));
        c.q(&[&format!("M23 {}", name), "M24"], 30)?;
        let mut s = c.p.shared.lock().unwrap();
        s.sd.file = name.clone();
        s.sd.printing = true;
        s.sd.started = Some(Instant::now());
        s.sd.done = 0;
        s.sd.total = 0;
    }
    c.status(format!(
        "{} karta yazıldı ({:.0} sn).{}",
        name,
        t0.elapsed().as_secs_f64(),
        if then_print { " Baskı karttan başladı; kabloyu çekebilirsin." } else { "" }
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printer::{Shared, SharedRef};
    use std::sync::mpsc;

    /// FAKE_PORT=/dev/pts/N cargo test wf_sim -- --ignored
    #[test]
    #[ignore]
    fn wf_sim() {
        let port = std::env::var("FAKE_PORT").unwrap();
        let shared: SharedRef = Arc::new(Mutex::new(Shared::default()));
        let (ntx, _nrx) = mpsc::channel();
        let p = Printer::connect(&port, 115200, false, shared.clone(), ntx).unwrap();
        while !p.is_connected() {
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut cfg = Config::default();
        cfg.level_bed_temp = 0;
        let wf: WfRef = Arc::new(Mutex::new(Wf::default()));
        let ctx = Ctx { p: p.clone(), wf: wf.clone(), cfg: cfg.clone() };
        level_measure(&ctx).unwrap();
        let r = wf.lock().unwrap().level.clone().unwrap();
        let k = |n: &str| r.knobs.iter().find(|k| k.name == n).unwrap().action;
        assert_eq!(k("SAĞ ÖN"), level::Action::Tighten);
        assert_eq!(k("SOL ARKA"), level::Action::Loosen);
        assert_eq!(wf.lock().unwrap().probe_offset, Some((-31.8, -40.5, -2.1)));

        mesh(&ctx, false).unwrap();
        assert!(wf.lock().unwrap().new_mesh.is_some());

        let path = std::env::temp_dir().join("deneme_baski.gcode");
        let mut t = String::new();
        for i in 0..300 { t.push_str(&format!("G1 X{} Y1\n", i)); }
        std::fs::write(&path, t).unwrap();
        sd_upload(&ctx, path.display().to_string(), true).unwrap();
        assert!(shared.lock().unwrap().sd.printing);
        println!("durum: {}", wf.lock().unwrap().status);
    }
}
