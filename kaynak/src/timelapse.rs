//! Webcam timelapse: USB baskıda her katman değişiminde ffmpeg ile kare alır,
//! baskı bitince kareleri MP4 videoya birleştirir.

use crate::config::Config;
use crate::printer::{JobKind, JobState, SharedRef};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn ffmpeg_cmd(ffmpeg: &str) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(if ffmpeg.trim().is_empty() { "ffmpeg" } else { ffmpeg.trim() });
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

pub fn ffmpeg_ok(ffmpeg: &str) -> bool {
    ffmpeg_cmd(ffmpeg).arg("-version").output().map(|o| o.status.success()).unwrap_or(false)
}

/// DirectShow kameralarını listeler (Windows).
pub fn list_cameras(ffmpeg: &str) -> Result<Vec<String>, String> {
    let out = ffmpeg_cmd(ffmpeg)
        .args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"])
        .output()
        .map_err(|e| format!("ffmpeg çalıştırılamadı ({}). ffmpeg.org'dan indirip yolunu Ayarlar'a yaz.", e))?;
    let text = String::from_utf8_lossy(&out.stderr);
    let mut cams = Vec::new();
    let mut in_video = false;
    for l in text.lines() {
        if l.contains("DirectShow video devices") {
            in_video = true;
            continue;
        }
        if l.contains("DirectShow audio devices") {
            in_video = false;
            continue;
        }
        if l.contains("Alternative name") {
            continue;
        }
        if let (Some(a), Some(b)) = (l.find('"'), l.rfind('"')) {
            if b > a {
                let name = &l[a + 1..b];
                if l.contains("(video)") || (in_video && !l.contains("(audio)")) {
                    if !cams.contains(&name.to_string()) {
                        cams.push(name.to_string());
                    }
                }
            }
        }
    }
    Ok(cams)
}

pub fn capture(ffmpeg: &str, camera: &str, out: &Path) -> Result<(), String> {
    let o = ffmpeg_cmd(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "dshow"])
        .arg("-i")
        .arg(format!("video={}", camera))
        // ilk ~2 sn atılır: kamera otomatik pozlamayı oturtsun (ilk kareler karanlık gelir)
        .args(["-ss", "2", "-frames:v", "1", "-q:v", "3"])
        .arg(out)
        .output()
        .map_err(|e| e.to_string())?;
    if o.status.success() && out.exists() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
    }
}

pub fn assemble(ffmpeg: &str, dir: &Path, fps: u32, out: &Path) -> Result<(), String> {
    let o = ffmpeg_cmd(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-framerate"])
        .arg(fps.max(1).to_string())
        .arg("-i")
        .arg(dir.join("kare_%05d.jpg"))
        .args([
            "-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-c:v", "libx264", "-preset", "veryfast", "-crf", "23", "-pix_fmt", "yuv420p",
        ])
        .arg(out)
        .output()
        .map_err(|e| e.to_string())?;
    if o.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
    }
}

#[derive(Default)]
pub struct TlStatus {
    pub text: String,
    pub frames: usize,
    pub last_video: Option<PathBuf>,
}

struct Session {
    started: Instant,
    dir: PathBuf,
    frames: usize,
    last_layer: usize,
    name: String,
}

/// Baskı durumunu izleyen arka plan iş parçacığı.
pub fn spawn(shared: SharedRef, cfg: Arc<Mutex<Config>>, status: Arc<Mutex<TlStatus>>) {
    std::thread::spawn(move || {
        let busy = Arc::new(AtomicBool::new(false));
        let mut session: Option<Session> = None;
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let (enabled, camera, ffmpeg, base, fps) = {
                let c = cfg.lock().unwrap();
                (c.tl_enabled, c.tl_camera.clone(), c.ffmpeg.clone(), c.timelapse_dir(), c.tl_fps)
            };
            let job = shared.lock().unwrap().job.clone();
            let Some(job) = job else { continue };
            if job.kind != JobKind::Print {
                continue;
            }
            let running = job.state == JobState::Running;

            // yeni baskı başladı
            if running && enabled && !camera.is_empty() && session.as_ref().map(|s| s.started != job.started).unwrap_or(true) {
                let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
                let dir = base.join(format!("{}_{}", stamp, sanitize(&job.name)));
                if std::fs::create_dir_all(&dir).is_ok() {
                    session = Some(Session { started: job.started, dir, frames: 0, last_layer: 0, name: job.name.clone() });
                    let mut st = status.lock().unwrap();
                    st.text = "Timelapse kaydı başladı".into();
                    st.frames = 0;
                } else {
                    status.lock().unwrap().text = format!("Klasör açılamadı: {}", base.display());
                }
            }

            let Some(s) = session.as_mut() else { continue };
            if s.started != job.started {
                continue;
            }

            if running && job.layer > s.last_layer {
                s.last_layer = job.layer;
                if !busy.load(Ordering::SeqCst) {
                    busy.store(true, Ordering::SeqCst);
                    s.frames += 1;
                    let path = s.dir.join(format!("kare_{:05}.jpg", s.frames));
                    let (b, st, ff, cam) = (busy.clone(), status.clone(), ffmpeg.clone(), camera.clone());
                    let n = s.frames;
                    std::thread::spawn(move || {
                        let r = capture(&ff, &cam, &path);
                        let mut st = st.lock().unwrap();
                        match r {
                            Ok(()) => {
                                st.frames = n;
                                st.text = format!("Kare {} alındı", n);
                            }
                            Err(e) => st.text = format!("Kare alınamadı: {}", e),
                        }
                        b.store(false, Ordering::SeqCst);
                    });
                }
            }

            if !running {
                // baskı bitti/iptal: videoyu birleştir
                while busy.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(100));
                }
                let s = session.take().unwrap();
                // kare numaraları boşluksuz olsun (başarısız karelerde boşluk kalabilir)
                renumber(&s.dir);
                let count = std::fs::read_dir(&s.dir).map(|d| d.count()).unwrap_or(0);
                if count >= 2 {
                    status.lock().unwrap().text = "Video birleştiriliyor...".into();
                    let out = s.dir.join(format!("{}.mp4", sanitize(&s.name)));
                    let r = assemble(&ffmpeg, &s.dir, fps, &out);
                    let mut st = status.lock().unwrap();
                    match r {
                        Ok(()) => {
                            st.text = format!("Timelapse hazır: {}", out.display());
                            st.last_video = Some(out);
                        }
                        Err(e) => st.text = format!("Video birleştirilemedi: {}", e),
                    }
                } else {
                    status.lock().unwrap().text = "Timelapse için yeterli kare yok.".into();
                }
            }
        }
    });
}

fn renumber(dir: &Path) {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|d| d.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    files.retain(|p| p.extension().map(|e| e == "jpg").unwrap_or(false));
    files.sort();
    for (i, f) in files.iter().enumerate() {
        let target = dir.join(format!("kare_{:05}.jpg", i + 1));
        if *f != target {
            let _ = std::fs::rename(f, target);
        }
    }
}

fn sanitize(s: &str) -> String {
    let stem = Path::new(s).file_stem().and_then(|x| x.to_str()).unwrap_or(s);
    let r: String = stem
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(40)
        .collect();
    if r.is_empty() { "baski".into() } else { r }
}
