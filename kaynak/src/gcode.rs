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
pub fn parse_mesh(lines: &[String]) -> Option<Vec<Vec<f64>>> {
    let mut rows: Vec<Vec<f64>> = Vec::new();
    for l in lines {
        let l = l.trim_start_matches("echo:").trim();
        let parts: Vec<&str> = l.split_whitespace().collect();
        if parts.len() < 3 || parts[0].parse::<u32>().is_err() { continue; }
        // başlık satırı (0 1 2 3) ondalık içermez; veri satırı içerir
        if !parts[1..].iter().any(|p| p.contains('.')) { continue; }
        let vals: Result<Vec<f64>, _> = parts[1..].iter().map(|p| p.parse::<f64>()).collect();
        if let Ok(v) = vals { rows.push(v); }
    }
    if rows.len() < 2 { return None; }
    let nx = rows[0].len();
    if nx < 2 || rows.iter().any(|r| r.len() != nx) { return None; }
    Some(rows)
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
