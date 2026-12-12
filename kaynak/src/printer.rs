//! Seri port iş parçacığı: Marlin ile "ok" akışlı konuşma, satır numarası +
//! checksum, yeniden gönderme (Resend), sıcaklık takibi, baskı akışı ve
//! diğer iş parçacıklarının kullandığı engelleyici sorgu API'si.

use crate::gcode::{self, Temps};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub type Reply = mpsc::Sender<Result<Vec<String>, String>>;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum JobKind {
    /// USB üzerinden baskı
    Print,
    /// M28 açıkken dosyayı SD karta yazma
    Upload,
}

pub struct Job {
    pub name: String,
    pub kind: JobKind,
    pub lines: Vec<String>,
    /// katman başlangıcı olan satır indeksleri (artan)
    pub layer_starts: Vec<usize>,
}

impl Job {
    /// G-code dosya içeriğinden iş oluştur; ;LAYER yorumlarını katman sınırı sayar.
    pub fn from_text(name: &str, text: &str, kind: JobKind) -> Job {
        let mut lines = Vec::new();
        let mut layer_starts = Vec::new();
        for raw in text.lines() {
            let t = raw.trim_start();
            if t.starts_with(";LAYER_CHANGE") || t.starts_with(";LAYER:") {
                if layer_starts.last() != Some(&lines.len()) {
                    layer_starts.push(lines.len());
                }
                continue;
            }
            if let Some(l) = gcode::clean_line(raw) {
                lines.push(l);
            }
        }
        Job { name: name.to_string(), kind, lines, layer_starts }
    }
}

pub enum Cmd {
    /// Hemen sıraya alınır, yanıt beklenmez (jog, sıcaklık, babystep...)
    Manual(String),
    /// Satırları sırayla gönder, hepsinin yanıtını topla
    Query { lines: Vec<String>, reply: Reply },
    Emergency,
    StartJob(Job),
    Pause,
    Resume,
    Cancel,
    Disconnect,
}

#[derive(Clone, Copy, Debug)]
pub struct TempSample {
    pub t: f64,
    pub hot: f64,
    pub hot_t: f64,
    pub bed: f64,
    pub bed_t: f64,
}

#[derive(Clone, PartialEq, Debug)]
pub enum JobState {
    Running,
    Done,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct JobStatus {
    pub name: String,
    pub kind: JobKind,
    pub total: usize,
    pub acked: usize,
    pub layer: usize,
    pub layers_total: usize,
    pub started: Instant,
    pub finished: Option<Instant>,
    pub paused: bool,
    pub state: JobState,
}

#[derive(Clone, Debug, Default)]
pub struct SdStatus {
    pub printing: bool,
    pub done: u64,
    pub total: u64,
    pub file: String,
    pub started: Option<Instant>,
    /// algılandığı andaki bayt (ekrandan başlatılan baskıda kalan süre buna göre hesaplanır)
    pub started_at: u64,
}

pub struct Shared {
    pub connected: bool,
    pub port: String,
    pub firmware: String,
    pub autoreport: bool,
    pub t0: Instant,
    pub temps: VecDeque<TempSample>,
    pub last: Option<TempSample>,
    pub log: VecDeque<String>,
    pub job: Option<JobStatus>,
    pub sd: SdStatus,
    /// SD kart durumu bu bağlantıda en az bir kez öğrenildi mi
    pub sd_checked: bool,
    pub halted: bool,
}

impl Default for Shared {
    fn default() -> Self {
        Shared {
            connected: false,
            port: String::new(),
            firmware: String::new(),
            autoreport: false,
            t0: Instant::now(),
            temps: VecDeque::new(),
            last: None,
            log: VecDeque::new(),
            job: None,
            sd: SdStatus::default(),
            sd_checked: false,
            halted: false,
        }
    }
}

impl Shared {
    pub fn log(&mut self, s: impl Into<String>) {
        let ts = chrono::Local::now().format("%H:%M:%S");
        self.log.push_back(format!("{} {}", ts, s.into()));
        while self.log.len() > 4000 {
            self.log.pop_front();
        }
    }
}

pub type SharedRef = Arc<Mutex<Shared>>;

#[derive(Clone)]
pub struct Printer {
    tx: mpsc::Sender<Cmd>,
    pub shared: SharedRef,
}

impl Printer {
    pub fn connect(
        port: &str,
        baud: u32,
        dtr: bool,
        shared: SharedRef,
        notify: mpsc::Sender<String>,
    ) -> Result<Printer, String> {
        // DTR varsayılan olarak kapalı: bazı kartlar DTR ile yeniden başlar ve bu,
        // yazıcıda SD karttan süren bir baskıyı keser.
        let sp = serialport::new(port, baud)
            .timeout(Duration::from_millis(20))
            .dtr_on_open(dtr)
            .open()
            .map_err(|e| format!("{} açılamadı: {}", port, e))?;
        let (tx, rx) = mpsc::channel();
        {
            let mut s = shared.lock().unwrap();
            s.port = port.to_string();
            s.halted = false;
            s.log(format!("-- {} @ {} açıldı", port, baud));
        }
        let sh = shared.clone();
        std::thread::spawn(move || {
            let mut w = Worker::new(sp, sh, rx, notify, dtr);
            w.run();
        });
        Ok(Printer { tx, shared })
    }

    pub fn send(&self, line: impl Into<String>) {
        let _ = self.tx.send(Cmd::Manual(line.into()));
    }

    pub fn cmd(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }

    pub fn emergency(&self) {
        let _ = self.tx.send(Cmd::Emergency);
    }

    /// Satırları gönderir ve son satırın "ok"una kadar gelen her şeyi döndürür.
    /// GUI iş parçacığından çağırma: engeller.
    pub fn query<S: AsRef<str>>(&self, lines: &[S], timeout: Duration) -> Result<Vec<String>, String> {
        let (rtx, rrx) = mpsc::channel();
        let lines: Vec<String> = lines.iter().map(|s| s.as_ref().to_string()).collect();
        self.tx
            .send(Cmd::Query { lines, reply: rtx })
            .map_err(|_| "Yazıcı bağlantısı yok.".to_string())?;
        match rrx.recv_timeout(timeout) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => Err("Yazıcıdan zamanında yanıt gelmedi.".into()),
            Err(_) => Err("Yazıcı bağlantısı koptu.".into()),
        }
    }

    pub fn q1(&self, line: &str, timeout_s: u64) -> Result<Vec<String>, String> {
        self.query(&[line], Duration::from_secs(timeout_s))
    }

    pub fn is_connected(&self) -> bool {
        self.shared.lock().unwrap().connected
    }
}

// ---------------------------------------------------------------- worker

#[derive(Clone, Copy, PartialEq, Debug)]
enum Internal {
    Firmware,
    Autoreport,
    Poll,
    SdPoll,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Origin {
    Manual,
    Internal(Internal),
    Query,
    Job(usize),
}

struct Inflight {
    n: u32,
    text: String,
    origin: Origin,
}

struct QueryState {
    lines: VecDeque<String>,
    collected: Vec<String>,
    reply: Reply,
}

struct JobRun {
    job: Job,
    next: usize,
    layer_ptr: usize,
    paused: bool,
}

struct Worker {
    port: Box<dyn serialport::SerialPort>,
    shared: SharedRef,
    rx: mpsc::Receiver<Cmd>,
    notify: mpsc::Sender<String>,
    rxbuf: Vec<u8>,
    next_n: u32,
    inflight: Option<Inflight>,
    resend: bool,
    manual: VecDeque<(String, Origin)>,
    queries: VecDeque<QueryState>,
    job: Option<JobRun>,
    last_rx: Instant,
    last_poll: Instant,
    last_sdpoll: Instant,
    alive: bool,
    dtr: bool,
}

impl Worker {
    fn new(
        port: Box<dyn serialport::SerialPort>,
        shared: SharedRef,
        rx: mpsc::Receiver<Cmd>,
        notify: mpsc::Sender<String>,
        dtr: bool,
    ) -> Worker {
        Worker {
            port,
            shared,
            rx,
            notify,
            rxbuf: Vec::new(),
            next_n: 1,
            inflight: None,
            resend: false,
            manual: VecDeque::new(),
            queries: VecDeque::new(),
            job: None,
            last_rx: Instant::now(),
            last_poll: Instant::now(),
            last_sdpoll: Instant::now(),
            alive: true,
            dtr,
        }
    }

    fn log(&self, s: impl Into<String>) {
        self.shared.lock().unwrap().log(s);
    }

    fn write_raw(&mut self, s: &str) {
        let data = format!("{}\n", s);
        if let Err(e) = self.port.write_all(data.as_bytes()) {
            self.fail_connection(format!("yazma hatası: {}", e));
        }
    }

    fn run(&mut self) {
        // DTR verildiyse kart yeniden başlayabilir: açılış mesajlarını bekle.
        // Verilmediyse kart çalışmaya devam eder (SD baskı kesilmez); kısa bekleme yeter.
        let wait = if self.dtr { 4500 } else { 1200 };
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(wait) && self.alive {
            self.read_lines(true);
        }
        if !self.alive {
            return;
        }
        self.write_raw("M110 N0");
        std::thread::sleep(Duration::from_millis(200));
        self.read_lines(true);
        self.next_n = 1;
        self.shared.lock().unwrap().connected = true;
        self.manual.push_back(("M115".into(), Origin::Internal(Internal::Firmware)));
        self.manual.push_back(("M155 S2".into(), Origin::Internal(Internal::Autoreport)));

        while self.alive {
            while let Ok(cmd) = self.rx.try_recv() {
                self.handle_cmd(cmd);
                if !self.alive {
                    return;
                }
            }
            self.read_lines(false);
            self.housekeeping();
            if self.inflight.is_none() && !self.resend {
                self.send_next();
            }
        }
    }

    fn handle_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Manual(l) => {
                if let Some(c) = gcode::clean_line(&l) {
                    self.manual.push_back((c, Origin::Manual));
                }
            }
            Cmd::Query { lines, reply } => {
                let lines: VecDeque<String> = lines.iter().filter_map(|l| gcode::clean_line(l)).collect();
                if lines.is_empty() {
                    let _ = reply.send(Ok(vec![]));
                } else {
                    self.queries.push_back(QueryState { lines, collected: vec![], reply });
                }
            }
            Cmd::Emergency => {
                self.write_raw("M112");
                self.log("!! ACİL DURDURMA (M112) gönderildi. Yazıcıyı kapatıp açman gerekir.");
                self.abort_all("Acil durdurma");
                self.shared.lock().unwrap().halted = true;
            }
            Cmd::StartJob(job) => {
                if self.job.is_some() {
                    self.log("!! Zaten süren bir iş var.");
                    return;
                }
                let st = JobStatus {
                    name: job.name.clone(),
                    kind: job.kind,
                    total: job.lines.len(),
                    acked: 0,
                    layer: 0,
                    layers_total: job.layer_starts.len(),
                    started: Instant::now(),
                    finished: None,
                    paused: false,
                    state: JobState::Running,
                };
                self.log(format!("-- İş başladı: {} ({} satır)", job.name, job.lines.len()));
                self.shared.lock().unwrap().job = Some(st);
                self.job = Some(JobRun { job, next: 0, layer_ptr: 0, paused: false });
            }
            Cmd::Pause => {
                if let Some(j) = &mut self.job {
                    j.paused = true;
                }
                if let Some(s) = &mut self.shared.lock().unwrap().job {
                    s.paused = true;
                }
                self.log("-- Duraklatıldı (satır gönderimi durdu, ısıtıcılar açık).");
            }
            Cmd::Resume => {
                if let Some(j) = &mut self.job {
                    j.paused = false;
                }
                if let Some(s) = &mut self.shared.lock().unwrap().job {
                    s.paused = false;
                }
                self.log("-- Devam ediliyor.");
            }
            Cmd::Cancel => {
                if let Some(j) = self.job.take() {
                    self.set_job_state(JobState::Cancelled);
                    self.log("-- İş iptal edildi.");
                    match j.job.kind {
                        JobKind::Print => {
                            for l in ["M104 S0", "M140 S0", "M107", "G91", "G1 Z10 F600", "G90", "G1 X0 Y200 F3000"] {
                                self.manual.push_back((l.into(), Origin::Manual));
                            }
                        }
                        JobKind::Upload => self.manual.push_back(("M29".into(), Origin::Manual)),
                    }
                }
            }
            Cmd::Disconnect => {
                let _ = self.port.flush();
                self.abort_all("Bağlantı kesildi");
                self.alive = false;
                let mut s = self.shared.lock().unwrap();
                s.connected = false;
                s.sd = SdStatus::default();
                s.sd_checked = false;
                s.log("-- Bağlantı kapatıldı. (Yazıcıya komut gönderilmedi; SD karttan baskı varsa devam eder.)");
            }
        }
    }

    fn set_job_state(&mut self, st: JobState) {
        let mut s = self.shared.lock().unwrap();
        if let Some(j) = &mut s.job {
            j.state = st;
            j.finished = Some(Instant::now());
            j.paused = false;
        }
    }

    fn abort_all(&mut self, why: &str) {
        for q in self.queries.drain(..) {
            let _ = q.reply.send(Err(why.to_string()));
        }
        if self.job.take().is_some() {
            self.set_job_state(JobState::Failed(why.to_string()));
        }
        self.manual.clear();
        self.inflight = None;
        self.resend = false;
    }

    fn fail_connection(&mut self, why: String) {
        let job_running = self.job.as_ref().map(|j| j.job.kind == JobKind::Print).unwrap_or(false);
        self.abort_all(&why);
        self.alive = false;
        let sd_printing = {
            let mut s = self.shared.lock().unwrap();
            s.connected = false;
            s.log(format!("!! Bağlantı koptu: {}", why));
            let was = s.sd.printing;
            s.sd = SdStatus::default();
            s.sd_checked = false;
            was
        };
        if sd_printing && !job_running {
            let _ = self.notify.send(
                "ℹ️ USB bağlantısı koptu. SD karttan baskı yazıcıda devam ediyor, ama program artık takip edemiyor.".into(),
            );
        }
        if job_running {
            let _ = self.notify.send(format!(
                "⚠️ Yazıcı: USB bağlantısı koptu, baskı durdu. Isıtıcılar açık kalmış olabilir! ({})",
                why
            ));
        }
    }

    fn read_lines(&mut self, quiet_startup: bool) {
        let mut buf = [0u8; 1024];
        match self.port.read(&mut buf) {
            Ok(0) => {}
            Ok(n) => {
                self.rxbuf.extend_from_slice(&buf[..n]);
                self.last_rx = Instant::now();
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => {
                self.fail_connection(format!("okuma hatası: {}", e));
                return;
            }
        }
        while let Some(pos) = self.rxbuf.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = self.rxbuf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&raw).trim().to_string();
            if line.is_empty() {
                continue;
            }
            if quiet_startup {
                self.log(format!("<< {}", line));
            } else {
                self.handle_line(line);
            }
        }
    }

    fn handle_line(&mut self, line: String) {
        let is_temp_only = (line.starts_with("T:") || line.starts_with(" T:")) && !line.starts_with("ok");
        let is_plain_ok = line == "ok";
        let is_busy = line.contains("busy:");
        // arka plandaki SD yoklamasının cevapları konsolu doldurmasın
        let is_sd_poll = self.inflight.as_ref().map(|i| i.origin == Origin::Internal(Internal::SdPoll)).unwrap_or(false)
            && (line.contains("SD printing byte") || line.contains("Not SD printing") || line.starts_with("Current file:"));
        if !is_temp_only && !is_plain_ok && !is_busy && !is_sd_poll {
            self.log(format!("<< {}", line));
        }

        if let Some(t) = gcode::parse_temps(&line) {
            self.record_temp(t);
        }

        let origin = self.inflight.as_ref().map(|i| i.origin);
        if origin == Some(Origin::Query) && !is_plain_ok {
            if let Some(q) = self.queries.front_mut() {
                q.collected.push(line.clone());
            }
        }
        match origin {
            Some(Origin::Internal(Internal::Firmware)) if line.contains("FIRMWARE_NAME") => {
                self.shared.lock().unwrap().firmware = line.clone();
            }
            Some(Origin::Internal(Internal::Autoreport)) if line.contains("Unknown command") => {
                self.shared.lock().unwrap().autoreport = false;
            }
            _ => {}
        }

        if line.contains("Not SD printing") || line.contains("SD printing byte") {
            self.shared.lock().unwrap().sd_checked = true;
        }
        if let Some((d, t)) = gcode::parse_sd_progress(&line) {
            let newly = {
                let mut s = self.shared.lock().unwrap();
                let newly = !s.sd.printing;
                if newly {
                    s.sd.started = Some(Instant::now());
                    s.sd.started_at = d;
                    s.log(format!("-- SD karttan baskı algılandı (%{:.1})", d as f64 * 100.0 / t.max(1) as f64));
                }
                s.sd.printing = true;
                s.sd.done = d;
                s.sd.total = t;
                newly && s.sd.file.is_empty()
            };
            if newly {
                // dosya adını öğren (Marlin: "Current file: NAME.GCO ...")
                self.manual.push_back(("M27 C".into(), Origin::Internal(Internal::SdPoll)));
            }
        }
        if let Some(rest) = line.strip_prefix("Current file:") {
            let name = rest.trim().split_whitespace().next().unwrap_or("").to_string();
            if !name.is_empty() {
                self.shared.lock().unwrap().sd.file = name;
            }
        }
        if line.contains("Not SD printing") || line.contains("Done printing file") {
            let was = {
                let mut s = self.shared.lock().unwrap();
                // son yoklama dosyanın %98'ini geçmişse bitmiş say (iptal edilen baskıda bildirim yok)
                let was = s.sd.printing && s.sd.total > 0 && s.sd.done * 100 >= s.sd.total * 98;
                let any = s.sd.printing;
                s.sd.printing = false;
                s.sd.file.clear();
                was || (any && line.contains("Done printing"))
            };
            if was {
                let _ = self.notify.send("✅ Yazıcı: SD karttan baskı bitti.".into());
            }
        }

        if line.starts_with("Resend:") || line.starts_with("rs ") {
            self.resend = true;
            return;
        }
        let low = line.to_lowercase();
        if low.contains("printer halted") || low.contains("kill() called") || low.contains("thermal runaway") {
            let _ = self.notify.send(format!("🛑 Yazıcı durdu: {}", line));
            self.abort_all("Yazıcı durdu");
            self.shared.lock().unwrap().halted = true;
            return;
        }
        if line.starts_with("start") && self.shared.lock().unwrap().connected {
            self.log("!! Yazıcı yeniden başladı.");
            if self.job.as_ref().map(|j| j.job.kind == JobKind::Print).unwrap_or(false) {
                let _ = self.notify.send("⚠️ Yazıcı yeniden başladı, baskı durdu.".into());
            }
            self.abort_all("Yazıcı yeniden başladı");
            self.next_n = 1;
            self.write_raw("M110 N0");
            return;
        }
        if line.starts_with("ok") {
            self.handle_ok();
        }
    }

    fn record_temp(&mut self, t: Temps) {
        let mut s = self.shared.lock().unwrap();
        let prev = s.last;
        let sample = TempSample {
            t: s.t0.elapsed().as_secs_f64(),
            hot: t.hot,
            hot_t: t.hot_t.or(prev.map(|p| p.hot_t)).unwrap_or(0.0),
            bed: if t.bed.is_nan() { prev.map(|p| p.bed).unwrap_or(0.0) } else { t.bed },
            bed_t: t.bed_t.or(prev.map(|p| p.bed_t)).unwrap_or(0.0),
        };
        s.last = Some(sample);
        s.temps.push_back(sample);
        while s.temps.len() > 7200 {
            s.temps.pop_front();
        }
    }

    fn handle_ok(&mut self) {
        if self.resend {
            self.resend = false;
            if let Some(inf) = &self.inflight {
                let l = gcode::with_checksum(inf.n, &inf.text);
                self.log(format!("-- yeniden gönderiliyor: N{}", inf.n));
                self.write_raw(&l);
            }
            return;
        }
        let Some(inf) = self.inflight.take() else { return };
        match inf.origin {
            Origin::Query => {
                let done = self.queries.front().map(|q| q.lines.is_empty()).unwrap_or(false);
                if done {
                    if let Some(q) = self.queries.pop_front() {
                        let _ = q.reply.send(Ok(q.collected));
                    }
                }
            }
            Origin::Internal(Internal::Autoreport) => {
                let mut s = self.shared.lock().unwrap();
                if !s.log.back().map(|l| l.contains("Unknown command")).unwrap_or(false) {
                    s.autoreport = true;
                }
            }
            Origin::Job(i) => {
                let finished = {
                    let mut s = self.shared.lock().unwrap();
                    let total = if let Some(j) = &mut s.job {
                        j.acked = i + 1;
                        j.total
                    } else {
                        0
                    };
                    i + 1 >= total && total > 0
                };
                if finished {
                    if let Some(j) = self.job.take() {
                        self.set_job_state(JobState::Done);
                        let dur = {
                            let s = self.shared.lock().unwrap();
                            s.job.as_ref().map(|j| j.started.elapsed()).unwrap_or_default()
                        };
                        self.log(format!("-- İş bitti: {}", j.job.name));
                        if j.job.kind == JobKind::Print {
                            let _ = self.notify.send(format!(
                                "✅ Baskı bitti — {} ({})",
                                j.job.name,
                                fmt_dur(dur)
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn housekeeping(&mut self) {
        let (autoreport, sd_printing, connected, temp_age) = {
            let s = self.shared.lock().unwrap();
            let age = s.last.map(|l| s.t0.elapsed().as_secs_f64() - l.t).unwrap_or(f64::MAX);
            (s.autoreport, s.sd.printing, s.connected, age)
        };
        // M155'i kabul edip rapor göndermeyen firmware'lere karşı: veri bayatsa yokla
        let autoreport = autoreport && temp_age < 6.0;
        if !connected {
            return;
        }
        // SD'ye yazarken (M28) gönderilen her satır dosyaya yazılır: yoklama yok.
        if self.job.as_ref().map(|j| j.job.kind == JobKind::Upload).unwrap_or(false) {
            return;
        }
        let has_poll = |m: &VecDeque<(String, Origin)>, k: Internal| m.iter().any(|(_, o)| *o == Origin::Internal(k));
        if !autoreport && self.last_poll.elapsed() > Duration::from_millis(2500) {
            self.last_poll = Instant::now();
            if !has_poll(&self.manual, Internal::Poll) {
                self.manual.push_back(("M105".into(), Origin::Internal(Internal::Poll)));
            }
        }
        // SD kart durumunu her zaman yokla: baskı yazıcının ekranından da başlatılmış
        // olabilir. USB baskı sürerken yoklama yok (akış temiz kalsın).
        let usb_printing = self.job.as_ref().map(|j| j.job.kind == JobKind::Print).unwrap_or(false);
        let every = if sd_printing { 5 } else { 10 };
        if !usb_printing && self.last_sdpoll.elapsed() > Duration::from_secs(every) {
            self.last_sdpoll = Instant::now();
            if !has_poll(&self.manual, Internal::SdPoll) {
                self.manual.push_back(("M27".into(), Origin::Internal(Internal::SdPoll)));
            }
        }
        // Uzun süre hiç veri gelmezse "ok" kaybolmuş say.
        if self.inflight.is_some() && self.last_rx.elapsed() > Duration::from_secs(240) {
            let inf = self.inflight.take().unwrap();
            self.log(format!("!! '{}' için 240 sn yanıt gelmedi, devam ediliyor.", inf.text));
            if inf.origin == Origin::Query {
                if let Some(q) = self.queries.pop_front() {
                    let _ = q.reply.send(Err(format!("'{}' yanıt vermedi", inf.text)));
                }
            }
            self.last_rx = Instant::now();
        }
    }

    fn send_next(&mut self) {
        let (text, origin) = if let Some(m) = self.manual.pop_front() {
            m
        } else if let Some(q) = self.queries.front_mut() {
            match q.lines.pop_front() {
                Some(l) => (l, Origin::Query),
                None => return,
            }
        } else if let Some(j) = &mut self.job {
            if j.paused || j.next >= j.job.lines.len() {
                return;
            }
            let i = j.next;
            j.next += 1;
            let mut new_layer = false;
            while j.layer_ptr < j.job.layer_starts.len() && j.job.layer_starts[j.layer_ptr] <= i {
                j.layer_ptr += 1;
                new_layer = true;
            }
            if new_layer {
                let lp = j.layer_ptr;
                if let Some(s) = &mut self.shared.lock().unwrap().job {
                    s.layer = lp;
                }
            }
            (j.job.lines[i].clone(), Origin::Job(i))
        } else {
            return;
        };
        if origin == Origin::Manual || origin == Origin::Query {
            self.log(format!(">> {}", text));
        }
        let n = self.next_n;
        self.next_n = self.next_n.wrapping_add(1);
        let l = gcode::with_checksum(n, &text);
        self.inflight = Some(Inflight { n, text, origin });
        self.last_rx = Instant::now();
        self.write_raw(&l);
    }
}

pub fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{} sa {} dk", s / 3600, (s % 3600) / 60)
    } else {
        format!("{} dk {} sn", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sahte Marlin ile uçtan uca test: FAKE_PORT=/dev/pts/N cargo test sim -- --ignored
    #[test]
    #[ignore]
    fn sim_end_to_end() {
        let port = std::env::var("FAKE_PORT").expect("FAKE_PORT");
        let shared: SharedRef = Arc::new(Mutex::new(Shared::default()));
        let (ntx, _nrx) = mpsc::channel();
        let p = Printer::connect(&port, 115200, false, shared.clone(), ntx).unwrap();
        let t = Instant::now();
        while !p.is_connected() && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(p.is_connected());
        let r = p.q1("M851", 5).unwrap();
        assert_eq!(gcode::parse_probe_offset(&r), Some((-31.8, -40.5, -2.1)));
        let r = p.q1("G28", 10).unwrap();
        assert!(r.iter().any(|l| l.contains("busy")));
        let r = p.q1("G30 X25.0 Y30.0", 5).unwrap();
        assert!(r.iter().find_map(|l| gcode::parse_g30(l)).is_some());
        let r = p.q1("M420 V", 5).unwrap();
        let g = gcode::parse_mesh(&r).unwrap();
        assert_eq!((g.len(), g[0].len()), (4, 4));

        let mut txt = String::new();
        for i in 0..400 {
            if i % 50 == 0 {
                txt.push_str(";LAYER_CHANGE\n");
            }
            txt.push_str(&format!("G1 X{} Y{} ; hareket\n", i, i));
        }
        p.cmd(Cmd::StartJob(Job::from_text("test", &txt, JobKind::Print)));
        // baskı sürerken manuel komut araya girebilmeli
        p.send("M220 S110");
        let t = Instant::now();
        loop {
            let Some(st) = shared.lock().unwrap().job.clone() else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            if st.state != JobState::Running {
                assert_eq!(st.state, JobState::Done);
                assert_eq!(st.acked, 400);
                assert_eq!(st.layer, 8);
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(60), "iş bitmedi");
            std::thread::sleep(Duration::from_millis(50));
        }
        let resends = shared.lock().unwrap().log.iter().filter(|l| l.contains("yeniden gönderiliyor")).count();
        assert!(resends > 0, "test hiç resend üretmedi");
        p.cmd(Cmd::Disconnect);
    }

    /// Ekrandan başlatılmış SD baskıyı algılama: FAKE_PORT=... cargo test sd_detect -- --ignored
    #[test]
    #[ignore]
    fn sd_detect() {
        let port = std::env::var("FAKE_PORT").expect("FAKE_PORT");
        let shared: SharedRef = Arc::new(Mutex::new(Shared::default()));
        let (ntx, nrx) = mpsc::channel();
        let p = Printer::connect(&port, 115200, false, shared.clone(), ntx).unwrap();
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(30) {
            let s = shared.lock().unwrap();
            if s.sd.printing && s.sd.file == "TEST.GCO" {
                break;
            }
            drop(s);
            std::thread::sleep(Duration::from_millis(200));
        }
        {
            let s = shared.lock().unwrap();
            assert!(s.sd.printing, "SD baskı algılanmadı");
            assert_eq!(s.sd.file, "TEST.GCO");
            assert!(!s.log.iter().any(|l| l.contains("SD printing byte")), "yoklama konsolu dolduruyor");
        }
        // sahte yazıcı baskıyı bitirince bildirim gelmeli
        let msg = nrx.recv_timeout(Duration::from_secs(40)).expect("bitiş bildirimi gelmedi");
        assert!(msg.contains("SD karttan baskı bitti"), "{}", msg);
        assert!(!shared.lock().unwrap().sd.printing);
        p.cmd(Cmd::Disconnect);
    }

    #[test]
    fn job_layers() {
        let txt = "; başlık\nG28\n;LAYER_CHANGE\n;Z:0.2\nG1 X1\nG1 X2 ; yorum\n;LAYER_CHANGE\nG1 X3\n";
        let j = Job::from_text("t", txt, JobKind::Print);
        assert_eq!(j.lines, vec!["G28", "G1 X1", "G1 X2", "G1 X3"]);
        assert_eq!(j.layer_starts, vec![1, 3]);
    }
}
