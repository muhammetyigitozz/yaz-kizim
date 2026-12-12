//! Marlin yanıtlarını ayrıştırma ve G-code yardımcıları.

/// Satır numarası + checksum ekler: "N12 G1 X10*85"
pub fn with_checksum(n: u32, line: &str) -> String {
    let body = format!("N{} {}", n, line);
    let cs = body.bytes().fold(0u8, |a, b| a ^ b);
    format!("{}*{}", body, cs)
}

/// Yorumları atar, boşlukları kırpar. Boş satırda None.
pub fn clean_line(raw: &str) -> Option<String> {
    let s = match raw.find(';') {
        Some(i) => &raw[..i],
        None => raw,
    };
    let s = s.trim();
    if s.is_empty() { None } else { Some(s.to_string()) }
}

/// Bir satırdaki harf+sayı değerini bul ("X-31.80" -> -31.8). Harfin önünde
/// boşluk ya da satır başı olmalı.
pub fn word(line: &str, letter: char) -> Option<f64> {
    let b = line.as_bytes();
    let up = letter.to_ascii_uppercase() as u8;
    let mut i = 0;
    while i < b.len() {
        if b[i].to_ascii_uppercase() == up && (i == 0 || !b[i - 1].is_ascii_alphanumeric()) {
            let mut j = i + 1;
            while j < b.len() && (b[j] == b':' || b[j] == b' ') { j += 1; }
            let start = j;
            while j < b.len() && (b[j].is_ascii_digit() || b[j] == b'.' || b[j] == b'-' || b[j] == b'+') { j += 1; }
            if j > start {
                if let Ok(v) = line[start..j].parse::<f64>() { return Some(v); }
            }
        }
        i += 1;
    }
    None
}

/// "T:205.3 /210.0 B:59.8 /60.0" -> (nozul, nozul hedef, tabla, tabla hedef)
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Temps {
    pub hot: f64,
    pub hot_t: Option<f64>,
    pub bed: f64,
    pub bed_t: Option<f64>,
}

pub fn parse_temps(line: &str) -> Option<Temps> {
    let t_pos = find_key(line, "T:")?;
    let (hot, hot_t) = val_target(&line[t_pos + 2..]);
    let hot = hot?;
    let (bed, bed_t) = match find_key(line, "B:") {
        Some(p) => val_target(&line[p + 2..]),
        None => (None, None),
    };
    Some(Temps { hot, hot_t, bed: bed.unwrap_or(f64::NAN), bed_t })
}

fn find_key(line: &str, key: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(p) = line[from..].find(key) {
        let abs = from + p;
        if abs == 0 || line.as_bytes()[abs - 1] == b' ' { return Some(abs); }
        from = abs + key.len();
    }
    None
}

fn val_target(s: &str) -> (Option<f64>, Option<f64>) {
    let s = s.trim_start();
    let end = s.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).unwrap_or(s.len());
    let v = s[..end].parse::<f64>().ok();
    let rest = s[end..].trim_start();
    let t = if let Some(r) = rest.strip_prefix('/') {
        let r = r.trim_start();
        let e = r.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).unwrap_or(r.len());
        r[..e].parse::<f64>().ok()
    } else { None };
    (v, t)
}

/// "Bed X: 25.00 Y: 25.00 Z: 0.123" -> (x, y, z)
pub fn parse_g30(line: &str) -> Option<(f64, f64, f64)> {
    let p = line.find("Bed X")?;
    let s = &line[p + 3..];
    Some((word(s, 'X')?, word(s, 'Y')?, word(s, 'Z')?))
}

/// M420 V / G29 çıktısındaki ızgarayı oku. Satır 0 = ön (Y küçük).
/// Desteklenen biçimler: Marlin'in "0 +0.050 -0.010 ..." satırları (başta indeks),
/// indekssiz boşluklu satırlar ve virgüllü (CSV) satırlar. İlk ardışık, eşit
/// uzunluklu satır bloğu ızgara sayılır: Marlin ölçülen ızgaranın arkasından
/// "Subdivided with CATMULL ROM" diye inceltilmiş (hesaplanmış) bir kopyasını da
/// basar; o ölçüm değildir, alınmaz.
pub fn parse_mesh(lines: &[String]) -> Option<Vec<Vec<f64>>> {
    let mut best: Vec<Vec<f64>> = Vec::new();
    let mut cur: Vec<Vec<f64>> = Vec::new();
    let flush = |cur: &mut Vec<Vec<f64>>, best: &mut Vec<Vec<f64>>| {
        if best.is_empty() && cur.len() >= 2 {
            *best = cur.clone();
        }
        cur.clear();
    };
    for l in lines {
        let l = l.trim();
        let l = l.strip_prefix("echo:").unwrap_or(l).trim();
        let l = l.strip_prefix("ok").unwrap_or(l).trim();
        let toks: Vec<&str> = l
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';' || c == '|')
            .filter(|t| !t.is_empty())
            .collect();
        let row = parse_row(&toks);
        match row {
            Some(r) => {
                if !cur.is_empty() && cur[0].len() != r.len() {
                    flush(&mut cur, &mut best);
                }
                cur.push(r);
            }
            None => flush(&mut cur, &mut best),
        }
    }
    flush(&mut cur, &mut best);
    if best.len() < 2 || best[0].len() < 2 {
        return None;
    }
    Some(best)
}

/// Bir satırı ızgara satırı olarak çöz: hepsi sayı olmalı, ondalıklı değer içermeli.
fn parse_row(toks: &[&str]) -> Option<Vec<f64>> {
    if toks.len() < 2 {
        return None;
    }
    let is_int = |t: &str| t.parse::<u32>().is_ok() && !t.contains('.');
    // baştaki satır indeksini at ("0 +0.050 ...")
    let vals: &[&str] = if toks.len() >= 3 && is_int(toks[0]) && toks[1..].iter().all(|t| t.contains('.') || t.eq_ignore_ascii_case("nan")) {
        &toks[1..]
    } else {
        toks
    };
    if !vals.iter().any(|t| t.contains('.')) {
        return None; // başlık satırı (0 1 2 3) ya da metin
    }
    let mut out = Vec::with_capacity(vals.len());
    for t in vals {
        let v = if t.eq_ignore_ascii_case("nan") || *t == "=======" { f64::NAN } else { t.parse::<f64>().ok()? };
        out.push(v);
    }
    if out.len() < 2 {
        return None;
    }
    Some(out)
}

/// M503 / M92 çıktısından E adım değeri.
pub fn parse_esteps(lines: &[String]) -> Option<f64> {
    lines.iter().rev()
        .find(|l| l.contains("M92"))
        .and_then(|l| word(&l[l.find("M92").unwrap() + 3..], 'E'))
}

/// M851 çıktısı: (x, y, z) ofset
pub fn parse_probe_offset(lines: &[String]) -> Option<(f64, f64, f64)> {
    for l in lines.iter().rev() {
        if l.contains("Unknown") { continue; }
        let s = if let Some(p) = l.find("M851") { &l[p + 4..] }
                else if let Some(p) = l.find("Offset") { &l[p + 6..] }
                else { continue };
        if let (Some(x), Some(y), Some(z)) = (word(s, 'X'), word(s, 'Y'), word(s, 'Z')) {
            return Some((x, y, z));
        }
    }
    None
}

/// "SD printing byte 1234/5678"
pub fn parse_sd_progress(line: &str) -> Option<(u64, u64)> {
    let p = line.find("SD printing byte")?;
    let s = line[p + 16..].trim();
    let (a, b) = s.split_once('/')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

/// SD kart için 8.3 dosya adı
pub fn sd_name(path: &str) -> String {
    let stem = std::path::Path::new(path)
        .file_stem().and_then(|s| s.to_str()).unwrap_or("BASKI");
    let mut n: String = stem.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .take(8).collect();
    if n.is_empty() { n = "BASKI".into(); }
    format!("{}.GCO", n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum() {
        // Marlin örneği: "N1 G28" checksum
        let s = with_checksum(1, "G28");
        let cs = "N1 G28".bytes().fold(0u8, |a, b| a ^ b);
        assert_eq!(s, format!("N1 G28*{}", cs));
    }

    #[test]
    fn temps() {
        let t = parse_temps("ok T:205.3 /210.0 B:59.8 /60.0 @:127 B@:0").unwrap();
        assert_eq!(t.hot, 205.3);
        assert_eq!(t.hot_t, Some(210.0));
        assert_eq!(t.bed, 59.8);
        assert_eq!(t.bed_t, Some(60.0));
        let t = parse_temps("T:25.1 E:0 B:45.2").unwrap();
        assert_eq!(t.hot, 25.1);
        assert_eq!(t.bed, 45.2);
        assert!(parse_temps("echo:busy: processing").is_none());
    }

    #[test]
    fn g30() {
        assert_eq!(parse_g30("Bed X: 25.00 Y: 30.00 Z: -0.123"), Some((25.0, 30.0, -0.123)));
    }

    #[test]
    fn mesh() {
        let l: Vec<String> = [
            "Bilinear Leveling Grid:",
            "      0      1      2      3",
            " 0 +0.050 +0.010 -0.020 -0.040",
            " 1 +0.030 +0.000 -0.010 -0.050",
            " 2 +0.020 +0.010 +0.000 -0.030",
            " 3 +0.060 +0.040 +0.010 -0.010",
            "ok",
        ].iter().map(|s| s.to_string()).collect();
        let m = parse_mesh(&l).unwrap();
        assert_eq!(m.len(), 4);
        assert_eq!(m[0][0], 0.05);
        assert_eq!(m[3][3], -0.01);
    }

    /// Gerçek bir Ender 3 S1'in (stok firmware) M420 V çıktısı.
    #[test]
    fn mesh_with_subdivided_grid() {
        let txt = "Bilinear Leveling Grid:
      0      1      2      3
 0 -0.030 +0.050 +0.185 +0.235
 1 -0.098 +0.010 +0.062 +0.064
 2 +0.015 +0.051 +0.025 -0.055
 3 +0.185 +0.112 +0.020 -0.160
Subdivided with CATMULL ROM Leveling Grid:
        0        1        2        3
 0 -0.03000 -0.01488 -0.00064 +0.01404
 1 -0.04638 -0.02947 -0.01305 +0.00361
 2 -0.06564 -0.04659 -0.02764 -0.00863
echo:Bed Leveling ON
echo:Fade Height 10.00
ok";
        let l: Vec<String> = txt.lines().map(|s| s.to_string()).collect();
        let m = parse_mesh(&l).unwrap();
        assert_eq!((m.len(), m[0].len()), (4, 4));
        assert_eq!(m[0][0], -0.03);
        assert_eq!(m[0][3], 0.235);
        assert_eq!(m[3][3], -0.16);
    }

    #[test]
    fn mesh_variants() {
        let csv: Vec<String> = ["echo:Bed Leveling ON", "0.050,0.010,-0.020", "0.030,0.000,-0.010", "0.020,0.010,0.000", "ok"]
            .iter().map(|s| s.to_string()).collect();
        let m = parse_mesh(&csv).unwrap();
        assert_eq!((m.len(), m[0].len()), (3, 3));
        let plain: Vec<String> = ["Mesh:", "  +0.10  -0.20  +0.30", "  +0.40  -0.50  +0.60", "X:0 Y:0 Z:5.00"]
            .iter().map(|s| s.to_string()).collect();
        let m = parse_mesh(&plain).unwrap();
        assert_eq!(m[1][1], -0.5);
        let echo: Vec<String> = ["echo:  0 +0.050 +0.010", "echo:  1 +0.030 +0.000", "ok"].iter().map(|s| s.to_string()).collect();
        assert_eq!(parse_mesh(&echo).unwrap()[1][0], 0.03);
        let none: Vec<String> = ["echo:Bed Leveling OFF", "ok"].iter().map(|s| s.to_string()).collect();
        assert!(parse_mesh(&none).is_none());
        let temps: Vec<String> = ["T:200.0 /200.0 B:60.0 /60.0", "ok"].iter().map(|s| s.to_string()).collect();
        assert!(parse_mesh(&temps).is_none());
    }

    #[test]
    fn offsets_and_steps() {
        let l = vec!["echo:  M851 X-31.80 Y-40.50 Z-2.10 ; (mm)".to_string()];
        assert_eq!(parse_probe_offset(&l), Some((-31.8, -40.5, -2.1)));
        let l = vec!["echo:  M92 X80.00 Y80.00 Z400.00 E424.90".to_string()];
        assert_eq!(parse_esteps(&l), Some(424.9));
        let l = vec!["Probe Offset X-31.80 Y-40.50, Z-2.10".to_string()];
        assert_eq!(parse_probe_offset(&l), Some((-31.8, -40.5, -2.1)));
    }

    #[test]
    fn sd() {
        assert_eq!(parse_sd_progress("SD printing byte 120/4500"), Some((120, 4500)));
        assert_eq!(sd_name("C:/x/Benchy_PLA 0.2mm.gcode"), "BENCHYPL.GCO");
    }

    #[test]
    fn clean() {
        assert_eq!(clean_line("G1 X10 ; yorum").as_deref(), Some("G1 X10"));
        assert_eq!(clean_line(";LAYER:1"), None);
    }
}
