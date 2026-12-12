//! Telegram: bildirim gönderme ve komut dinleyen bot (/foto, /durum, /yardim).

use crate::config::Config;
use crate::printer::{fmt_dur, JobKind, JobState, SharedRef};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

/// Telegram API adresi (testlerde sahte sunucuya yönlendirmek için değiştirilebilir).
fn api() -> String {
    std::env::var("YAZ_KIZIM_TG_API").unwrap_or_else(|_| "https://api.telegram.org/bot".into())
}

fn init_tls() {
    // aws-lc yerine ring kullan (Windows'ta C/CMake derlemesi gerektirmez)
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn read_json(r: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<serde_json::Value, String> {
    let mut resp = r.map_err(|e| format!("Telegram hatası: {}", e))?;
    let text = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    if v["ok"].as_bool() != Some(true) {
        return Err(format!("Telegram hatası: {}", v["description"].as_str().unwrap_or("bilinmeyen")));
    }
    Ok(v)
}

pub fn send_telegram(token: &str, chat: &str, text: &str) -> Result<(), String> {
    if token.trim().is_empty() || chat.trim().is_empty() {
        return Err("Bot token ve chat id gerekli.".into());
    }
    init_tls();
    let url = format!("{}{}/sendMessage", api(), token.trim());
    read_json(ureq::post(&url).send_form([("chat_id", chat.trim()), ("text", text)])).map(|_| ())
}

/// JPEG dosyasını fotoğraf olarak gönderir (multipart/form-data).
pub fn send_photo(token: &str, chat: &str, path: &std::path::Path, caption: &str) -> Result<(), String> {
    init_tls();
    let img = std::fs::read(path).map_err(|e| format!("Kare okunamadı: {}", e))?;
    let boundary = format!("----yazkizim{}", chrono::Local::now().timestamp_millis());
    let mut body: Vec<u8> = Vec::with_capacity(img.len() + 512);
    let field = |body: &mut Vec<u8>, name: &str, value: &str| {
        body.extend_from_slice(format!("--{}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{}\r\n", boundary, name, value).as_bytes());
    };
    field(&mut body, "chat_id", chat.trim());
    field(&mut body, "caption", caption);
    body.extend_from_slice(
        format!("--{}\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"kare.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n", boundary).as_bytes(),
    );
    body.extend_from_slice(&img);
    body.extend_from_slice(format!("\r\n--{}--\r\n", boundary).as_bytes());
    let url = format!("{}{}/sendPhoto", api(), token.trim());
    read_json(
        ureq::post(&url)
            .header("Content-Type", format!("multipart/form-data; boundary={}", boundary))
            .send(body),
    )
    .map(|_| ())
}

/// Bota en son mesaj atan sohbetin id'sini bulur (kurulumda chat id'yi elle aramamak için).
pub fn find_chat_id(token: &str) -> Result<String, String> {
    if token.trim().is_empty() {
        return Err("Önce bot token'ı gir.".into());
    }
    init_tls();
    let url = format!("{}{}/getUpdates", api(), token.trim());
    let v = read_json(ureq::get(&url).call())?;
    let id = v["result"]
        .as_array()
        .and_then(|a| a.iter().rev().find_map(|u| u["message"]["chat"]["id"].as_i64()))
        .ok_or("Bota henüz mesaj gelmemiş. Telegram'da botuna herhangi bir mesaj at, sonra tekrar dene.")?;
    Ok(id.to_string())
}

/// Bildirimleri arka planda gönderen iş parçacığı.
pub fn spawn(cfg: Arc<Mutex<Config>>, log: Arc<Mutex<Vec<String>>>) -> mpsc::Sender<String> {
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for msg in rx {
            let (en, token, chat) = {
                let c = cfg.lock().unwrap();
                (c.tg_enabled, c.tg_token.clone(), c.tg_chat.clone())
            };
            if !en {
                continue;
            }
            let r = send_telegram(&token, &chat, &msg);
            let mut l = log.lock().unwrap();
            match r {
                Ok(()) => l.push(format!("Bildirim gönderildi: {}", msg)),
                Err(e) => l.push(e),
            }
        }
    });
    tx
}

/// SD baskıda kalan süre: algılandığından beri işlenen bayta göre doğrusal tahmin.
pub fn sd_eta(sd: &crate::printer::SdStatus) -> Option<Duration> {
    let st = sd.started?;
    let el = st.elapsed().as_secs_f64();
    let done = sd.done.saturating_sub(sd.started_at) as f64;
    if el < 60.0 || done <= 0.0 || sd.total == 0 {
        return None;
    }
    let rate = done / el;
    Some(Duration::from_secs_f64((sd.total.saturating_sub(sd.done)) as f64 / rate))
}

fn status_text(shared: &SharedRef) -> String {
    let s = shared.lock().unwrap();
    if !s.connected {
        return "Yazıcı bağlı değil.".into();
    }
    let mut out = String::new();
    if let Some(t) = s.last {
        out += &format!("Nozul {:.0}/{:.0} °C, tabla {:.0}/{:.0} °C\n", t.hot, t.hot_t, t.bed, t.bed_t);
    }
    match &s.job {
        Some(j) if j.state == JobState::Running && j.kind == JobKind::Print => {
            let pct = j.acked as f64 * 100.0 / j.total.max(1) as f64;
            out += &format!("USB baskı: {} — %{:.1}, geçen {}", j.name, pct, fmt_dur(j.started.elapsed()));
            if j.layers_total > 0 {
                out += &format!(", katman {}/{}", j.layer, j.layers_total);
            }
            if j.acked > 50 {
                let el = j.started.elapsed().as_secs_f64();
                let rem = el * (j.total - j.acked) as f64 / j.acked as f64;
                out += &format!(", kalan ~{}", fmt_dur(Duration::from_secs_f64(rem)));
            }
            if j.paused {
                out += " (duraklatıldı)";
            }
        }
        _ if s.sd.printing => {
            let pct = if s.sd.total > 0 { s.sd.done as f64 * 100.0 / s.sd.total as f64 } else { 0.0 };
            let name = if s.sd.file.is_empty() { "SD kart".to_string() } else { s.sd.file.clone() };
            out += &format!("SD karttan baskı: {} — %{:.1}", name, pct);
            if let Some(eta) = sd_eta(&s.sd) {
                out += &format!(", kalan ~{}", fmt_dur(eta));
            }
        }
        _ => out += "Şu an baskı yok.",
    }
    out
}

/// Telegram'dan gelen komutları dinler. Sadece ayarlardaki chat id'den gelen
/// mesajlara yanıt verir; başkası botu bulsa bile yazıcıyı göremez.
pub fn spawn_bot(shared: SharedRef, cfg: Arc<Mutex<Config>>, log: Arc<Mutex<Vec<String>>>) {
    std::thread::spawn(move || {
        let mut offset: i64 = 0;
        let mut menu_for = String::new();
        loop {
            let (en, token, chat, ffmpeg, camera, dir) = {
                let c = cfg.lock().unwrap();
                (c.tg_enabled, c.tg_token.trim().to_string(), c.tg_chat.trim().to_string(), c.ffmpeg.clone(), c.tl_camera.clone(), c.timelapse_dir())
            };
            if !en || token.is_empty() || chat.is_empty() {
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
            init_tls();
            // komut menüsünü bir kez tanıt (Telegram'da "/" yazınca görünür)
            if menu_for != token {
                let url = format!("{}{}/setMyCommands", api(), token);
                let cmds = r#"[{"command":"foto","description":"Webcam'den anlık kare"},{"command":"durum","description":"Sıcaklık ve baskı durumu"},{"command":"yardim","description":"Komutlar"}]"#;
                let _ = ureq::post(&url).send_form([("commands", cmds)]);
                menu_for = token.clone();
            }
            let url = format!("{}{}/getUpdates", api(), token);
            let t0 = std::time::Instant::now();
            let r = ureq::get(&url)
                .query("timeout", "25")
                .query("offset", offset.to_string())
                .config()
                .timeout_global(Some(Duration::from_secs(40)))
                .build()
                .call();
            let v = match read_json(r) {
                Ok(v) => v,
                Err(e) => {
                    log.lock().unwrap().push(format!("Bot: {}", e));
                    std::thread::sleep(Duration::from_secs(10));
                    continue;
                }
            };
            let start_offset = offset;
            let updates: Vec<serde_json::Value> = v["result"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|u| u["update_id"].as_i64().unwrap_or(0) >= start_offset)
                .collect();
            // sunucu beklemeden boş döndüyse döngüyü yavaşlat
            if updates.is_empty() && t0.elapsed() < Duration::from_secs(1) {
                std::thread::sleep(Duration::from_secs(2));
            }
            for u in updates {
                offset = offset.max(u["update_id"].as_i64().unwrap_or(0) + 1);
                let from = u["message"]["chat"]["id"].as_i64().map(|i| i.to_string()).unwrap_or_default();
                let text = u["message"]["text"].as_str().unwrap_or("").trim().to_lowercase();
                if from != chat || !text.starts_with('/') {
                    continue;
                }
                let cmd = text.split(|c: char| c == ' ' || c == '@').next().unwrap_or("");
                let reply = |m: &str| {
                    let _ = send_telegram(&token, &chat, m);
                };
                match cmd {
                    "/foto" | "/photo" => {
                        if camera.is_empty() {
                            reply("Kamera seçilmemiş. Programda Ayarlar > Timelapse bölümünden kamera seç.");
                            continue;
                        }
                        let _ = std::fs::create_dir_all(&dir);
                        let path = dir.join("telegram_kare.jpg");
                        match crate::timelapse::capture(&ffmpeg, &camera, &path) {
                            Ok(()) => {
                                let cap = status_text(&shared);
                                if let Err(e) = send_photo(&token, &chat, &path, &cap) {
                                    reply(&format!("Fotoğraf gönderilemedi: {}", e));
                                }
                                log.lock().unwrap().push("Bot: /foto gönderildi".into());
                            }
                            Err(e) => reply(&format!("Kare alınamadı: {}", e)),
                        }
                    }
                    "/durum" | "/status" => reply(&status_text(&shared)),
                    "/yardim" | "/start" | "/help" => reply(
                        "Yaz Kızım komutları:\n/foto — webcam'den anlık kare\n/durum — sıcaklık ve baskı durumu",
                    ),
                    _ => reply("Bilinmeyen komut. /yardim yaz."),
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printer::Shared;

    /// YAZ_KIZIM_TG_API=http://127.0.0.1:8765/bot cargo test tg_sim -- --ignored
    #[test]
    #[ignore]
    fn tg_sim() {
        assert_eq!(find_chat_id("TOK").unwrap(), "42");
        let p = std::env::temp_dir().join("t.jpg");
        std::fs::write(&p, b"\xff\xd8JPEGDATA\xff\xd9").unwrap();
        send_photo("TOK", "42", &p, "başlık").unwrap();
        let mut c = Config::default();
        c.tg_enabled = true;
        c.tg_token = "TOK".into();
        c.tg_chat = "42".into();
        let shared: SharedRef = Arc::new(Mutex::new(Shared::default()));
        spawn_bot(shared, Arc::new(Mutex::new(c)), Arc::new(Mutex::new(vec![])));
        std::thread::sleep(Duration::from_secs(4));
    }
}
