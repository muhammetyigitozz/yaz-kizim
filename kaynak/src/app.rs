//! Arayüz.

use crate::config::Config;
use crate::level::{self, Action, LevelResult};
use crate::mesh::{self, MeshRecord, View3D};
use crate::notify;
use crate::printer::{fmt_dur, Cmd, Job, JobKind, JobState, Printer, Shared, SharedRef};
use crate::timelapse::{self, TlStatus};
use crate::workflows::{self, Wf, WfRef};
use eframe::egui::{self, Color32, RichText, Vec2};
use egui_plot::{Legend, Line, Plot, PlotPoints};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Kontrol,
    Baski,
    Tabla,
    Sicaklik,
    Sihirbaz,
    Konsol,
    Ayarlar,
}

#[derive(PartialEq, Clone, Copy)]
enum TablaTab {
    Seviye,
    Mesh,
}

struct LoadedFile {
    path: String,
    name: String,
    text: String,
    lines: usize,
    layers: usize,
}

pub struct App {
    cfg: Config,
    cfg_shared: Arc<Mutex<Config>>,
    shared: SharedRef,
    printer: Option<Printer>,
    wf: WfRef,
    notify_tx: mpsc::Sender<String>,
    notify_log: Arc<Mutex<Vec<String>>>,
    tl: Arc<Mutex<TlStatus>>,

    tab: Tab,
    tabla_tab: TablaTab,
    ports: Vec<String>,
    /// port adı -> okunur açıklama (örn. "USB-SERIAL CH340")
    port_labels: std::collections::HashMap<String, String>,
    console_input: String,
    file: Option<LoadedFile>,
    jog_xy: f64,
    jog_z: f64,
    set_hot: f64,
    set_bed: f64,
    feed: f64,
    flow: f64,
    fan: f64,
    babystep: f64,

    history: Vec<MeshRecord>,
    mesh_sel: usize,
    cmp_a: usize,
    cmp_b: usize,
    show_diff: bool,
    view3d: View3D,
    mesh_note: String,

    esteps_remaining: f64,
    zoff_cur: f64,
    stab_bed: bool,
    cameras: Vec<String>,
    popup: Option<String>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut style = (*cc.egui_ctx.global_style()).clone();
        style.spacing.item_spacing = Vec2::new(8.0, 6.0);
        style.spacing.button_padding = Vec2::new(10.0, 5.0);
        cc.egui_ctx.set_global_style(style);

        let cfg = Config::load();
        let cfg_shared = Arc::new(Mutex::new(cfg.clone()));
        let shared: SharedRef = Arc::new(Mutex::new(Shared::default()));
        let notify_log = Arc::new(Mutex::new(Vec::new()));
        let notify_tx = notify::spawn(cfg_shared.clone(), notify_log.clone());
        let tl = Arc::new(Mutex::new(TlStatus::default()));
        notify::spawn_bot(shared.clone(), cfg_shared.clone(), notify_log.clone());
        timelapse::spawn(shared.clone(), cfg_shared.clone(), tl.clone());
        let history = mesh::load_history();
        let n = history.len();
        let mut app = App {
            cfg,
            cfg_shared,
            shared,
            printer: None,
            wf: Arc::new(Mutex::new(Wf::default())),
            notify_tx,
            notify_log,
            tl,
            tab: Tab::Kontrol,
            tabla_tab: TablaTab::Seviye,
            ports: Vec::new(),
            port_labels: Default::default(),
            console_input: String::new(),
            file: None,
            jog_xy: 10.0,
            jog_z: 1.0,
            set_hot: 200.0,
            set_bed: 60.0,
            feed: 100.0,
            flow: 100.0,
            fan: 100.0,
            babystep: 0.0,
            history,
            mesh_sel: n.saturating_sub(1),
            cmp_a: n.saturating_sub(2),
            cmp_b: n.saturating_sub(1),
            show_diff: false,
            view3d: View3D::default(),
            mesh_note: String::new(),
            esteps_remaining: 20.0,
            zoff_cur: 0.0,
            stab_bed: false,
            cameras: Vec::new(),
            popup: None,
        };
        app.refresh_ports();
        app
    }

    fn refresh_ports(&mut self) {
        let list = serialport::available_ports().unwrap_or_default();
        self.ports = list.iter().map(|p| p.port_name.clone()).collect();
        self.port_labels = list.iter().map(|p| (p.port_name.clone(), port_label(p))).collect();
        // test için: listede görünmeyen bir portu ortam değişkeniyle ekle
        if let Ok(p) = std::env::var("YAZ_KIZIM_PORT") {
            self.ports.push(p.clone());
            self.cfg.port = p;
            return;
        }
        if self.cfg.port.is_empty() || !self.ports.contains(&self.cfg.port) {
            // CH340 çipli USB-seri dönüştürücü varsa onu seç (çoğu Marlin kartında bu var)
            let ch340 = list.iter().find(|p| matches!(&p.port_type, serialport::SerialPortType::UsbPort(u) if u.vid == 0x1A86));
            if let Some(p) = ch340.or(list.first()) {
                self.cfg.port = p.port_name.clone();
            }
        }
    }

    fn connected(&self) -> bool {
        self.printer.as_ref().map(|p| p.is_connected()).unwrap_or(false)
    }

    fn wf_running(&self) -> bool {
        self.wf.lock().unwrap().running
    }

    fn job_running(&self) -> bool {
        let s = self.shared.lock().unwrap();
        s.job.as_ref().map(|j| j.state == JobState::Running).unwrap_or(false) || s.sd.printing
    }

    fn send(&self, l: &str) {
        if let Some(p) = &self.printer {
            p.send(l);
        }
    }

    fn start_wf(&mut self, name: &str, f: impl FnOnce(&workflows::Ctx) -> Result<(), String> + Send + 'static) {
        let Some(p) = &self.printer else { return };
        if !workflows::start(p, &self.wf, &self.cfg, name, f) {
            self.popup = Some("Zaten süren bir işlem var.".into());
        }
    }

    fn toggle_connect(&mut self) {
        if let Some(p) = self.printer.take() {
            // Isıtıcıları yalnızca yazıcının baskı yapmadığından eminsek kapat.
            // SD karttan süren baskı (ekrandan başlatılmış olsa bile) etkilenmemeli.
            let safe_to_cool = {
                let s = self.shared.lock().unwrap();
                let usb_job = s.job.as_ref().map(|j| j.state == JobState::Running).unwrap_or(false);
                s.connected && s.sd_checked && !s.sd.printing && !usb_job
            };
            if safe_to_cool {
                p.send("M104 S0");
                p.send("M140 S0");
                std::thread::sleep(Duration::from_millis(300));
            }
            p.cmd(Cmd::Disconnect);
            return;
        }
        match Printer::connect(&self.cfg.port, self.cfg.baud, self.cfg.dtr, self.shared.clone(), self.notify_tx.clone()) {
            Ok(p) => self.printer = Some(p),
            Err(e) => self.popup = Some(e),
        }
    }

    /// Arka plandan gelen yeni mesh'i geçmişe ekle.
    fn absorb_results(&mut self) {
        let new_mesh = self.wf.lock().unwrap().new_mesh.take();
        if let Some(g) = new_mesh {
            let note = std::mem::take(&mut self.mesh_note);
            self.history.push(MeshRecord::new(g, &note));
            mesh::save_history(&self.history);
            let n = self.history.len();
            self.mesh_sel = n - 1;
            self.cmp_b = n - 1;
            self.cmp_a = n.saturating_sub(2);
        }
        // biten işlem hata verdiyse pencere olarak göster (alt çubuk tek satır)
        if let Some(e) = self.wf.lock().unwrap().error.take() {
            self.popup = Some(e);
        }
        if let Some((x, y, _)) = self.wf.lock().unwrap().probe_offset {
            self.cfg.probe_ox = x;
            self.cfg.probe_oy = y;
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        let before = serde_json::to_string(&self.cfg).unwrap_or_default();
        self.absorb_results();
        if self.printer.as_ref().map(|p| !p.is_connected()).unwrap_or(false) {
            // bağlantı koptuysa ya da kapatıldıysa
            let halted_or_lost = !self.shared.lock().unwrap().connected;
            if halted_or_lost && !self.wf_running() {
                // Printer nesnesi duruyor; kullanıcı yeniden bağlanabilsin
            }
        }

        egui::Panel::top("ust").show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("alt").show(ui, |ui| self.bottom_bar(ui));
        egui::Panel::left("sekmeler").exact_size(150.0).resizable(false).show(ui, |ui| {
            ui.add_space(8.0);
            for (t, name) in [
                (Tab::Kontrol, "Kontrol"),
                (Tab::Baski, "Baskı"),
                (Tab::Tabla, "Tabla"),
                (Tab::Sicaklik, "Sıcaklık / PID"),
                (Tab::Sihirbaz, "Sihirbazlar"),
                (Tab::Konsol, "Konsol"),
                (Tab::Ayarlar, "Ayarlar"),
            ] {
                let sel = self.tab == t;
                if ui.add_sized([136.0, 32.0], egui::Button::selectable(sel, name)).clicked() {
                    self.tab = t;
                }
            }
        });
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.tab {
                Tab::Kontrol => self.tab_kontrol(ui),
                Tab::Baski => self.tab_baski(ui),
                Tab::Tabla => self.tab_tabla(ui),
                Tab::Sicaklik => self.tab_sicaklik(ui),
                Tab::Sihirbaz => self.tab_sihirbaz(ui),
                Tab::Konsol => self.tab_konsol(ui),
                Tab::Ayarlar => self.tab_ayarlar(ui),
            });
        });

        if let Some(msg) = self.popup.clone() {
            let mut open = true;
            egui::Window::new("Bilgi")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    ui.label(&msg);
                    if ui.button("Tamam").clicked() {
                        self.popup = None;
                    }
                });
            if !open {
                self.popup = None;
            }
        }

        let after = serde_json::to_string(&self.cfg).unwrap_or_default();
        if before != after {
            self.cfg.save();
            *self.cfg_shared.lock().unwrap() = self.cfg.clone();
        }
    }
}

// ------------------------------------------------------------------ çubuklar
impl App {
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Yaz Kızım").strong());
            ui.separator();
            let connected = self.connected();
            ui.add_enabled_ui(!connected, |ui| {
                let full = |p: &str| match self.port_labels.get(p) {
                    Some(l) if !l.is_empty() => format!("{}  —  {}", p, l),
                    _ => p.to_string(),
                };
                let sel = if self.cfg.port.is_empty() { "port yok".to_string() } else { full(&self.cfg.port) };
                let items: Vec<(String, String)> = self.ports.iter().map(|p| (p.clone(), full(p))).collect();
                egui::ComboBox::from_id_salt("port")
                    .width(300.0)
                    .selected_text(sel)
                    .show_ui(ui, |ui| {
                        for (p, text) in items {
                            ui.selectable_value(&mut self.cfg.port, p, text);
                        }
                    });
                if ui.button("Yenile").on_hover_text("Portları yenile").clicked() {
                    self.refresh_ports();
                }
            });
            let label = if connected { "Bağlantıyı kes" } else { "Bağlan" };
            if ui.add_enabled(!self.wf_running() || connected, egui::Button::new(label)).clicked() {
                self.toggle_connect();
            }
            let (txt, col) = {
                let s = self.shared.lock().unwrap();
                if s.halted {
                    ("Yazıcı durdu — kapatıp aç".to_string(), Color32::from_rgb(200, 40, 40))
                } else if s.connected {
                    (format!("Bağlı: {}", s.port), Color32::from_rgb(30, 140, 60))
                } else if self.printer.is_some() {
                    ("Bağlanıyor...".to_string(), Color32::from_rgb(180, 120, 0))
                } else {
                    ("Bağlı değil".to_string(), Color32::GRAY)
                }
            };
            ui.label(RichText::new(txt).color(col));

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let stop = egui::Button::new(RichText::new("  ACİL DUR  ").color(Color32::WHITE).strong())
                    .fill(Color32::from_rgb(200, 30, 30));
                if ui.add_enabled(connected, stop).on_hover_text("M112: yazıcı hemen durur, yeniden açman gerekir").clicked() {
                    if let Some(p) = &self.printer {
                        p.emergency();
                    }
                }
                ui.separator();
                let last = self.shared.lock().unwrap().last;
                if let Some(t) = last {
                    ui.label(RichText::new(format!("Tabla {:.1} / {:.0} °C", t.bed, t.bed_t)).monospace());
                    ui.label(RichText::new(format!("Nozul {:.1} / {:.0} °C", t.hot, t.hot_t)).monospace());
                }
            });
        });
        ui.add_space(4.0);
    }

    fn bottom_bar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            let (running, name, status) = {
                let w = self.wf.lock().unwrap();
                (w.running, w.name.clone(), w.status.clone())
            };
            if running {
                ui.spinner();
                ui.label(RichText::new(&name).strong());
            }
            ui.label(&status);
            let job = self.shared.lock().unwrap().job.clone();
            if let Some(j) = job {
                if j.state == JobState::Running && j.kind == JobKind::Print {
                    ui.separator();
                    ui.label(format!("USB baskı %{:.1}", j.acked as f64 * 100.0 / j.total.max(1) as f64));
                }
            }
        });
        ui.add_space(3.0);
    }
}

/// Port için okunur açıklama: üretici ya da ürün adı.
fn port_label(p: &serialport::SerialPortInfo) -> String {
    match &p.port_type {
        serialport::SerialPortType::UsbPort(u) => {
            let mut name = u
                .product
                .clone()
                .or_else(|| u.manufacturer.clone())
                .unwrap_or_else(|| format!("USB {:04X}:{:04X}", u.vid, u.pid));
            // Windows ürün adına "(COM5)" ekler; tekrar etmesin
            if let Some(i) = name.find(" (COM") {
                name.truncate(i);
            }
            name
        }
        serialport::SerialPortType::BluetoothPort => "Bluetooth".into(),
        serialport::SerialPortType::PciPort => "Kart üstü seri port".into(),
        serialport::SerialPortType::Unknown => String::new(),
    }
}

fn section(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style()).inner_margin(10.0).show(ui, |ui| {
        ui.label(RichText::new(title).strong().size(15.0));
        ui.add_space(4.0);
        add(ui);
    });
    ui.add_space(6.0);
}

fn num(ui: &mut egui::Ui, label: &str, v: &mut f64, speed: f64, range: std::ops::RangeInclusive<f64>, suffix: &str) {
    ui.label(label);
    ui.add(egui::DragValue::new(v).speed(speed).range(range).suffix(suffix));
    ui.end_row();
}

fn numu(ui: &mut egui::Ui, label: &str, v: &mut u32, range: std::ops::RangeInclusive<u32>, suffix: &str) {
    ui.label(label);
    ui.add(egui::DragValue::new(v).range(range).suffix(suffix));
    ui.end_row();
}

// ------------------------------------------------------------------ Kontrol
impl App {
    fn tab_kontrol(&mut self, ui: &mut egui::Ui) {
        let can = self.connected() && !self.wf_running();
        let printing = self.job_running();

        ui.columns(2, |cols| {
            let ui = &mut cols[0];
            section(ui, "Eksen hareketi", |ui| {
                ui.add_enabled_ui(can && !printing, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Adım XY:");
                        for s in [0.1, 1.0, 10.0, 50.0] {
                            ui.selectable_value(&mut self.jog_xy, s, format!("{}", s));
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Adım Z:");
                        for s in [0.05, 0.1, 1.0, 10.0] {
                            ui.selectable_value(&mut self.jog_z, s, format!("{}", s));
                        }
                    });
                    ui.add_space(4.0);
                    let b = Vec2::new(64.0, 34.0);
                    let mut mv: Option<String> = None;
                    egui::Grid::new("jog").spacing([6.0, 6.0]).show(ui, |ui| {
                        ui.label("");
                        if ui.add_sized(b, egui::Button::new("Y+")).clicked() { mv = Some(format!("Y{}", self.jog_xy)); }
                        ui.label("");
                        ui.label("   ");
                        if ui.add_sized(b, egui::Button::new("Z+")).clicked() { mv = Some(format!("Z{}", self.jog_z)); }
                        ui.end_row();
                        if ui.add_sized(b, egui::Button::new("X−")).clicked() { mv = Some(format!("X-{}", self.jog_xy)); }
                        if ui.add_sized(b, egui::Button::new("Home")).clicked() { self.send("G28"); }
                        if ui.add_sized(b, egui::Button::new("X+")).clicked() { mv = Some(format!("X{}", self.jog_xy)); }
                        ui.label("");
                        if ui.add_sized(b, egui::Button::new("Z−")).clicked() { mv = Some(format!("Z-{}", self.jog_z)); }
                        ui.end_row();
                        ui.label("");
                        if ui.add_sized(b, egui::Button::new("Y−")).clicked() { mv = Some(format!("Y-{}", self.jog_xy)); }
                        ui.label("");
                        ui.end_row();
                    });
                    if let Some(m) = mv {
                        let f = if m.starts_with('Z') { 600 } else { 3000 };
                        self.send("G91");
                        self.send(&format!("G1 {} F{}", m, f));
                        self.send("G90");
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Home X").clicked() { self.send("G28 X"); }
                        if ui.button("Home Y").clicked() { self.send("G28 Y"); }
                        if ui.button("Home Z").clicked() { self.send("G28 Z"); }
                        if ui.button("Motorları bırak").on_hover_text("Dikkat: iki Z motoru serbest kalınca birbirinden kayabilir").clicked() {
                            self.send("M18 X Y E");
                        }
                    });
                });
            });

            section(ui, "Filament", |ui| {
                let hot = self.shared.lock().unwrap().last.map(|t| t.hot).unwrap_or(0.0);
                ui.add_enabled_ui(can && !printing && hot >= 170.0, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("10 mm it").clicked() {
                            self.send("M83");
                            self.send("G1 E10 F180");
                        }
                        if ui.button("10 mm geri çek").clicked() {
                            self.send("M83");
                            self.send("G1 E-10 F600");
                        }
                    });
                });
                if hot < 170.0 {
                    ui.label(RichText::new("Nozul 170 °C'nin altında; ekstrüder hareket etmez.").weak());
                }
            });
                    let ui = &mut cols[1];
            section(ui, "Sıcaklık ve fan", |ui| {
                ui.add_enabled_ui(self.connected(), |ui| {
                    egui::Grid::new("temps").num_columns(4).spacing([10.0, 6.0]).show(ui, |ui| {
                        ui.label("Nozul");
                        ui.add(egui::DragValue::new(&mut self.set_hot).range(0.0..=260.0).suffix(" °C"));
                        if ui.button("Ayarla").clicked() { self.send(&format!("M104 S{:.0}", self.set_hot)); }
                        if ui.button("Kapat").clicked() { self.send("M104 S0"); }
                        ui.end_row();
                        ui.label("Tabla");
                        ui.add(egui::DragValue::new(&mut self.set_bed).range(0.0..=100.0).suffix(" °C"));
                        if ui.button("Ayarla").clicked() { self.send(&format!("M140 S{:.0}", self.set_bed)); }
                        if ui.button("Kapat").clicked() { self.send("M140 S0"); }
                        ui.end_row();
                    });
                    ui.horizontal(|ui| {
                        if ui.button("PLA ön ısıtma (200/60)").clicked() {
                            self.send("M104 S200");
                            self.send("M140 S60");
                        }
                        if ui.button("PETG (235/80)").clicked() {
                            self.send("M104 S235");
                            self.send("M140 S80");
                        }
                        if ui.button("Hepsini kapat").clicked() {
                            self.send("M104 S0");
                            self.send("M140 S0");
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add(egui::Slider::new(&mut self.fan, 0.0..=100.0).suffix(" %").text("Parça fanı"));
                        if ui.button("Uygula").clicked() {
                            self.send(&format!("M106 S{:.0}", self.fan * 2.55));
                        }
                    });
                });
            });
            section(ui, "Baskı sırasında canlı ayar", |ui| {
                ui.add_enabled_ui(self.connected(), |ui| {
                    ui.label("İlk katmanda Z ince ayarı (babystep, M290):");
                    ui.horizontal(|ui| {
                        for d in [-0.05, -0.01, 0.01, 0.05] {
                            let t = if d < 0.0 { format!("{:.2} (yaklaştır)", d) } else { format!("+{:.2} (uzaklaştır)", d) };
                            if ui.button(t).clicked() {
                                self.babystep += d;
                                self.send(&format!("M290 Z{:.2}", d));
                            }
                        }
                    });
                    ui.label(format!("Bu oturumdaki toplam babystep: {:+.2} mm", self.babystep));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.add(egui::Slider::new(&mut self.feed, 30.0..=200.0).suffix(" %").text("Hız"));
                        if ui.button("Uygula").clicked() { self.send(&format!("M220 S{:.0}", self.feed)); }
                    });
                    ui.horizontal(|ui| {
                        ui.add(egui::Slider::new(&mut self.flow, 70.0..=130.0).suffix(" %").text("Akış"));
                        if ui.button("Uygula").clicked() { self.send(&format!("M221 S{:.0}", self.flow)); }
                    });
                    ui.label(RichText::new("Babystep yazıcıya kaydedilmez. Kalıcı yapmak için Sihirbazlar > Z offset'i kullan.").weak());
                });
            });
        });
    }
}

// ------------------------------------------------------------------ Baskı
impl App {
    fn tab_baski(&mut self, ui: &mut egui::Ui) {
        let can = self.connected() && !self.wf_running();
        let job = self.shared.lock().unwrap().job.clone();
        let sd = self.shared.lock().unwrap().sd.clone();
        let running = job.as_ref().map(|j| j.state == JobState::Running).unwrap_or(false);

        section(ui, "G-code dosyası", |ui| {
            ui.horizontal(|ui| {
                if ui.button("Dosya seç...").clicked() {
                    if let Some(p) = rfd::FileDialog::new().add_filter("G-code", &["gcode", "gco", "g"]).pick_file() {
                        match std::fs::read_to_string(&p) {
                            Ok(text) => {
                                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("baski").to_string();
                                let j = Job::from_text(&name, &text, JobKind::Print);
                                self.file = Some(LoadedFile {
                                    path: p.display().to_string(),
                                    name,
                                    lines: j.lines.len(),
                                    layers: j.layer_starts.len(),
                                    text,
                                });
                            }
                            Err(e) => self.popup = Some(format!("Dosya okunamadı: {}", e)),
                        }
                    }
                }
                if let Some(f) = &self.file {
                    ui.label(RichText::new(&f.name).strong());
                    ui.label(format!("{} komut, {} katman", f.lines, f.layers));
                }
            });
            if let Some(f) = &self.file {
                ui.label(RichText::new(&f.path).weak().small());
            }
        });

        section(ui, "Bas", |ui| {
            let has = self.file.is_some();
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(can && has && !running && !sd.printing, egui::Button::new("USB'den bas")).clicked() {
                    let f = self.file.as_ref().unwrap();
                    let job = Job::from_text(&f.name, &f.text, JobKind::Print);
                    if let Some(p) = &self.printer {
                        p.cmd(Cmd::StartJob(job));
                    }
                }
                if ui.add_enabled(can && has && !running && !sd.printing, egui::Button::new("SD'ye yükle ve bas")).clicked() {
                    let path = self.file.as_ref().unwrap().path.clone();
                    self.start_wf("SD'ye yükleme", move |c| workflows::sd_upload(c, path, true));
                }
                if ui.add_enabled(can && has && !running && !sd.printing, egui::Button::new("SD'ye sadece yükle")).clicked() {
                    let path = self.file.as_ref().unwrap().path.clone();
                    self.start_wf("SD'ye yükleme", move |c| workflows::sd_upload(c, path, false));
                }
                if ui.add_enabled(can && !running && !sd.printing, egui::Button::new("SD yazma testi")).clicked() {
                    self.start_wf("SD testi", workflows::sd_test);
                }
            });
            if let Some(ok) = self.wf.lock().unwrap().sd_supported {
                ui.label(if ok { "Bu yazıcıda USB'den SD'ye yazma çalışıyor." } else { "Bu firmware USB'den SD'ye yazmayı desteklemiyor." });
            }
            ui.add_space(4.0);
            ui.label(RichText::new(
                "USB'den baskıda kablo çıkarsa ya da bilgisayar uykuya geçerse baskı yarıda kalır ve ısıtıcılar açık kalabilir. \
                 Uzun baskılar için 'SD'ye yükle ve bas' daha güvenli; yükleme yavaştır (saniyede birkaç KB), ama sonra kabloyu çekebilirsin.",
            ).weak());
        });

        if let Some(j) = &job {
            section(ui, &format!("{} — {}", if j.kind == JobKind::Print { "USB baskı" } else { "SD'ye yükleme" }, j.name), |ui| {
                let frac = j.acked as f32 / j.total.max(1) as f32;
                ui.add(egui::ProgressBar::new(frac).show_percentage());
                let el = j.finished.unwrap_or_else(std::time::Instant::now).duration_since(j.started);
                let mut info = format!("{}/{} komut   •   geçen {}", j.acked, j.total, fmt_dur(el));
                if j.state == JobState::Running && j.acked > 50 {
                    let rem = el.as_secs_f64() * (j.total - j.acked) as f64 / j.acked as f64;
                    info += &format!("   •   kalan ~{}", fmt_dur(Duration::from_secs_f64(rem)));
                }
                if j.layers_total > 0 {
                    info += &format!("   •   katman {}/{}", j.layer, j.layers_total);
                }
                ui.label(info);
                match &j.state {
                    JobState::Running => {
                        ui.horizontal(|ui| {
                            if j.paused {
                                if ui.button("Devam").clicked() {
                                    if let Some(p) = &self.printer { p.cmd(Cmd::Resume); }
                                }
                                ui.label("Duraklatıldı. Isıtıcılar açık, nozul parçanın üstünde bekliyor.");
                            } else if j.kind == JobKind::Print && ui.button("Duraklat").clicked() {
                                if let Some(p) = &self.printer { p.cmd(Cmd::Pause); }
                            }
                            if ui.button("İptal").clicked() {
                                if let Some(p) = &self.printer { p.cmd(Cmd::Cancel); }
                            }
                        });
                    }
                    JobState::Done => { ui.label(RichText::new("Bitti").color(Color32::from_rgb(30, 140, 60))); }
                    JobState::Cancelled => { ui.label("İptal edildi."); }
                    JobState::Failed(e) => { ui.label(RichText::new(format!("Durdu: {}", e)).color(Color32::from_rgb(200, 40, 40))); }
                }
            });
        }

        if sd.printing {
            section(ui, &format!("SD karttan baskı {}", if sd.file.is_empty() { "" } else { &sd.file }), |ui| {
                let frac = if sd.total > 0 { sd.done as f32 / sd.total as f32 } else { 0.0 };
                ui.add(egui::ProgressBar::new(frac).show_percentage());
                if let Some(st) = sd.started {
                    let mut t = format!("program {} önce fark etti", fmt_dur(st.elapsed()));
                    if let Some(eta) = notify::sd_eta(&sd) {
                        t += &format!("   •   kalan ~{}", fmt_dur(eta));
                    }
                    ui.label(t);
                }
                ui.horizontal(|ui| {
                    if ui.button("Duraklat (M25)").clicked() { self.send("M25"); }
                    if ui.button("Devam (M24)").clicked() { self.send("M24"); }
                    if ui.button("İptal").clicked() {
                        self.send("M524");
                        self.send("M104 S0");
                        self.send("M140 S0");
                        self.shared.lock().unwrap().sd.printing = false;
                    }
                });
                ui.label(RichText::new("Bu baskı kartta; USB kablosunu çekmek baskıyı durdurmaz.").weak());
            });
        }

        section(ui, "Timelapse", |ui| {
            ui.checkbox(&mut self.cfg.tl_enabled, "USB baskıda her katman değişiminde webcam'den kare al");
            if self.cfg.tl_camera.is_empty() {
                ui.label(RichText::new("Kamera seçilmedi: Ayarlar sekmesinden seç.").weak());
            } else {
                ui.label(format!("Kamera: {}", self.cfg.tl_camera));
            }
            let st = self.tl.lock().unwrap();
            if !st.text.is_empty() {
                ui.label(&st.text);
            }
            if let Some(v) = &st.last_video {
                ui.label(RichText::new(format!("Son video: {}", v.display())).weak());
            }
            ui.label(RichText::new("Timelapse sadece USB baskıda çalışır; SD'den baskıda program katman bilgisini görmez.").weak());
        });
    }
}

// ------------------------------------------------------------------ Tabla
impl App {
    fn tab_tabla(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tabla_tab, TablaTab::Seviye, RichText::new("Seviye asistanı").size(15.0));
            ui.selectable_value(&mut self.tabla_tab, TablaTab::Mesh, RichText::new("Mesh ve geçmiş").size(15.0));
        });
        ui.separator();
        match self.tabla_tab {
            TablaTab::Seviye => self.tab_seviye(ui),
            TablaTab::Mesh => self.tab_mesh(ui),
        }
    }

    fn tab_seviye(&mut self, ui: &mut egui::Ui) {
        let can = self.connected() && !self.wf_running() && !self.job_running();
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(300.0);
                section(ui, "Ölçüm", |ui| {
                    egui::Grid::new("lvl1").num_columns(2).show(ui, |ui| {
                        numu(ui, "Tabla ısısı (0 = kapalı)", &mut self.cfg.level_bed_temp, 0..=100, " °C");
                        numu(ui, "Köşe başına ölçüm", &mut self.cfg.samples, 1..=5, "");
                        num(ui, "Kenardan pay", &mut self.cfg.margin, 0.5, 5.0..=60.0, " mm");
                        num(ui, "Tolerans", &mut self.cfg.tol, 0.005, 0.01..=0.3, " mm");
                    });
                });
                section(ui, "Düğmeler", |ui| {
                    egui::Grid::new("lvl2").num_columns(2).show(ui, |ui| {
                        num(ui, "Vida adımı", &mut self.cfg.pitch, 0.05, 0.3..=1.5, " mm/tur");
                        num(ui, "Sol düğmeler X", &mut self.cfg.knob_xl, 1.0, -20.0..=240.0, " mm");
                        num(ui, "Sağ düğmeler X", &mut self.cfg.knob_xr, 1.0, -20.0..=240.0, " mm");
                        num(ui, "Ön düğmeler Y", &mut self.cfg.knob_yf, 1.0, -20.0..=240.0, " mm");
                        num(ui, "Arka düğmeler Y", &mut self.cfg.knob_yb, 1.0, -20.0..=240.0, " mm");
                        ui.label("Sabit tutulan");
                        egui::ComboBox::from_id_salt("ref").selected_text(self.cfg.reference.clone()).show_ui(ui, |ui| {
                            for r in std::iter::once("Ortalama").chain(level::KNOBS) {
                                ui.selectable_value(&mut self.cfg.reference, r.to_string(), r);
                            }
                        });
                        ui.end_row();
                        num(ui, "Prob X ofseti", &mut self.cfg.probe_ox, 0.1, -80.0..=80.0, " mm");
                        num(ui, "Prob Y ofseti", &mut self.cfg.probe_oy, 0.1, -80.0..=80.0, " mm");
                    });
                    ui.label(RichText::new("Ofsetler ölçüm başında M851'den otomatik okunur.").weak().small());
                });
                let b = egui::Button::new(RichText::new("ÖLÇ").size(18.0).strong()).min_size(Vec2::new(280.0, 44.0));
                if ui.add_enabled(can, b).clicked() {
                    self.start_wf("Seviye ölçümü", workflows::level_measure);
                }
                ui.add_space(4.0);
                if ui.add_enabled(self.wf.lock().unwrap().level.is_some(), egui::Button::new("Ayarlarla yeniden hesapla")).clicked() {
                    let pts = self.wf.lock().unwrap().level.as_ref().map(|l| l.points.clone()).unwrap_or_default();
                    if let Some(r) = level::compute(&pts, &self.cfg) {
                        self.wf.lock().unwrap().level = Some(r);
                    }
                }
                ui.add_space(8.0);
                ui.label(RichText::new(
                    "Döngü: ÖLÇ, düğmeleri çevir, yeniden ÖLÇ. Dördü de yeşil olunca Mesh sekmesinden yeni mesh al.",
                ).weak());
            });
            ui.vertical(|ui| {
                let res = self.wf.lock().unwrap().level.clone();
                let avail = ui.available_size();
                let side = avail.x.min(620.0).max(320.0);
                draw_knobs(ui, res.as_ref(), &self.cfg, side);
                if let Some(r) = &res {
                    let txt = if r.spread <= self.cfg.tol {
                        format!("Tabla seviyede. Düğmeler arası en büyük fark {:.3} mm.", r.spread)
                    } else {
                        format!("Düğmeler arası en büyük fark {:.3} mm. Renkli düğmeleri gösterildiği kadar çevir, sonra yeniden ölç.", r.spread)
                    };
                    ui.label(RichText::new(txt).size(15.0));
                    if r.resid > 0.08 {
                        ui.label(RichText::new(format!(
                            "Not: ölçümler tek bir düzleme {:.2} mm sapmayla oturuyor. Tabla eğri ya da gövde burulmuş olabilir; bunu mesh telafi eder.",
                            r.resid
                        )).weak());
                    }
                }
            });
        });
    }

    fn tab_mesh(&mut self, ui: &mut egui::Ui) {
        let can = self.connected() && !self.wf_running() && !self.job_running();
        section(ui, "Mesh al", |ui| {
            ui.horizontal(|ui| {
                ui.label("Not:");
                ui.add(egui::TextEdit::singleline(&mut self.mesh_note).hint_text("örn. kayış gerdikten sonra").desired_width(240.0));
                if ui.add_enabled(can, egui::Button::new("Kayıtlı mesh'i oku (M420 V)")).clicked() {
                    self.start_wf("Mesh okuma", |c| workflows::mesh(c, false));
                }
                if ui.add_enabled(can, egui::Button::new("Yeni mesh ölç ve kaydet (G28, G29, M500)")).clicked() {
                    self.start_wf("Mesh ölçümü", |c| workflows::mesh(c, true));
                }
            });
        });

        if self.history.is_empty() {
            ui.label("Henüz mesh kaydı yok.");
            return;
        }
        let n = self.history.len();
        self.mesh_sel = self.mesh_sel.min(n - 1);
        self.cmp_a = self.cmp_a.min(n - 1);
        self.cmp_b = self.cmp_b.min(n - 1);

        ui.horizontal(|ui| {
            ui.radio_value(&mut self.show_diff, false, "Tek mesh");
            ui.radio_value(&mut self.show_diff, true, "İki mesh'i karşılaştır");
            ui.separator();
            ui.add(egui::Slider::new(&mut self.view3d.exag, 20.0..=600.0).text("3D abartı"));
        });

        let grid: Option<(Vec<Vec<f64>>, bool, String)> = if !self.show_diff {
            ui.horizontal(|ui| {
                ui.label("Kayıt:");
                egui::ComboBox::from_id_salt("msel").width(380.0).selected_text(self.history[self.mesh_sel].label()).show_ui(ui, |ui| {
                    for (i, h) in self.history.iter().enumerate().rev() {
                        ui.selectable_value(&mut self.mesh_sel, i, h.label());
                    }
                });
                if ui.button("Sil").clicked() {
                    self.history.remove(self.mesh_sel);
                    mesh::save_history(&self.history);
                    self.mesh_sel = self.mesh_sel.saturating_sub(1);
                }
            });
            if self.history.is_empty() {
                return;
            }
            let h = &self.history[self.mesh_sel.min(self.history.len() - 1)];
            let (lo, hi) = h.range();
            Some((h.values.clone(), false, format!("En alçak {:+.3} mm, en yüksek {:+.3} mm, fark {:.3} mm", lo, hi, hi - lo)))
        } else {
            ui.horizontal(|ui| {
                ui.label("Önce:");
                egui::ComboBox::from_id_salt("ca").width(300.0).selected_text(self.history[self.cmp_a].label()).show_ui(ui, |ui| {
                    for (i, h) in self.history.iter().enumerate().rev() {
                        ui.selectable_value(&mut self.cmp_a, i, h.label());
                    }
                });
                ui.label("Sonra:");
                egui::ComboBox::from_id_salt("cb").width(300.0).selected_text(self.history[self.cmp_b].label()).show_ui(ui, |ui| {
                    for (i, h) in self.history.iter().enumerate().rev() {
                        ui.selectable_value(&mut self.cmp_b, i, h.label());
                    }
                });
            });
            match mesh::diff(&self.history[self.cmp_a], &self.history[self.cmp_b]) {
                Some(d) => {
                    let (lo, hi) = mesh::grid_range(&d);
                    Some((d, true, format!(
                        "Değişim (sonra − önce): en çok {:+.3} mm düştü, {:+.3} mm yükseldi. Kırmızı = yükselmiş, mavi = alçalmış.",
                        lo, hi
                    )))
                }
                None => {
                    ui.label("Bu iki mesh'in boyutu farklı, karşılaştırılamaz.");
                    None
                }
            }
        };

        if let Some((g, centered, info)) = grid {
            ui.label(info);
            ui.horizontal_top(|ui| {
                mesh::heatmap(ui, &g, centered, 330.0);
                let w = (ui.available_width() - 10.0).max(300.0);
                mesh::surface3d(ui, &g, &mut self.view3d, centered, Vec2::new(w, 420.0));
            });
        }
    }
}

fn draw_knobs(ui: &mut egui::Ui, res: Option<&LevelResult>, cfg: &Config, side: f32) {
    let tc = ui.visuals().text_color();
    let (resp, painter) = ui.allocate_painter(Vec2::new(side, side + 30.0), egui::Sense::hover());
    let r = resp.rect;
    let pad = 64.0;
    let size = side - 2.0 * pad;
    let o = r.min + Vec2::splat(pad);
    let b = cfg.bed_size as f32;
    let to = |x: f64, y: f64| egui::pos2(o.x + x as f32 / b * size, o.y + size - y as f32 / b * size);
    painter.rect_filled(egui::Rect::from_min_size(o, Vec2::splat(size)), 6.0, Color32::from_rgb(228, 234, 240));
    painter.text(egui::pos2(o.x + size / 2.0, o.y - 44.0), egui::Align2::CENTER_CENTER, "ARKA", egui::FontId::proportional(14.0), tc);
    painter.text(egui::pos2(o.x + size / 2.0, o.y + size + 46.0), egui::Align2::CENTER_CENTER, "ÖN (ekran tarafı, sen)", egui::FontId::proportional(14.0), tc);
    let Some(res) = res else {
        painter.text(r.center(), egui::Align2::CENTER_CENTER, "Bağlan ve ÖLÇ'e bas", egui::FontId::proportional(18.0), Color32::GRAY);
        return;
    };
    for k in &res.knobs {
        let p = to(k.x, k.y);
        let small = k.delta.abs() < 2.0 * cfg.tol;
        let col = match k.action {
            Action::Ok => Color32::from_rgb(45, 164, 78),
            _ if small => Color32::from_rgb(214, 170, 40),
            Action::Tighten => Color32::from_rgb(207, 34, 46),
            Action::Loosen => Color32::from_rgb(212, 118, 10),
        };
        let rad = (side * 0.085).max(36.0);
        painter.circle(p, rad, col, egui::Stroke::new(3.0, Color32::WHITE));
        let act = match k.action {
            Action::Ok => "TAMAM",
            Action::Tighten => "SIK",
            Action::Loosen => "GEVŞET",
        };
        painter.text(p + Vec2::new(0.0, -rad * 0.35), egui::Align2::CENTER_CENTER, act, egui::FontId::proportional(15.0), Color32::WHITE);
        let sub = if k.action == Action::Ok { "dokunma".to_string() } else { level::turn_text(k.turns) };
        painter.text(p + Vec2::new(0.0, rad * 0.25), egui::Align2::CENTER_CENTER, sub, egui::FontId::proportional(11.0), Color32::WHITE);
        let ly = if k.y < cfg.bed_size / 2.0 { rad + 14.0 } else { -rad - 14.0 };
        painter.text(p + Vec2::new(0.0, ly), egui::Align2::CENTER_CENTER, format!("{}  {:+.3} mm", k.name, k.delta), egui::FontId::proportional(13.0), tc);
    }
    if res.points.len() > 4 && res.points.len() <= 25 {
        for &(x, y, z) in &res.points {
            let p = to(x, y);
            painter.circle_filled(p, 3.5, Color32::from_gray(90));
            painter.text(p + Vec2::new(0.0, -12.0), egui::Align2::CENTER_CENTER, format!("{:+.3}", z), egui::FontId::monospace(11.0), Color32::from_gray(60));
        }
    }

    painter.text(
        egui::pos2(r.center().x, r.bottom() - 6.0),
        egui::Align2::CENTER_BOTTOM,
        "SIK = alttan bakınca saat yönü, tabla o köşede iner  •  GEVŞET = tersi, tabla yükselir",
        egui::FontId::proportional(12.0),
        tc,
    );
}

// ------------------------------------------------------------------ Sıcaklık / PID
impl App {
    fn tab_sicaklik(&mut self, ui: &mut egui::Ui) {
        let (pts, t_now) = {
            let s = self.shared.lock().unwrap();
            let now = s.t0.elapsed().as_secs_f64();
            let v: Vec<_> = s.temps.iter().filter(|p| now - p.t < 600.0).cloned().collect();
            (v, now)
        };
        section(ui, "Son 10 dakika", |ui| {
            let line = |f: &dyn Fn(&crate::printer::TempSample) -> f64| -> Vec<[f64; 2]> { pts.iter().map(|p| [p.t - t_now, f(p)]).collect() };
            Plot::new("temps").height(260.0).legend(Legend::default()).allow_scroll(false).show(ui, |pu| {
                pu.line(Line::new("Nozul", PlotPoints::from(line(&|p| p.hot))).color(Color32::from_rgb(220, 60, 40)).width(2.0));
                pu.line(Line::new("Nozul hedef", PlotPoints::from(line(&|p| p.hot_t))).color(Color32::from_rgb(240, 150, 130)));
                pu.line(Line::new("Tabla", PlotPoints::from(line(&|p| p.bed))).color(Color32::from_rgb(40, 100, 220)).width(2.0));
                pu.line(Line::new("Tabla hedef", PlotPoints::from(line(&|p| p.bed_t))).color(Color32::from_rgb(140, 170, 240)));
            });
            ui.label(RichText::new("Yatay eksen: şu andan geriye saniye.").weak().small());
        });

        let can = self.connected() && !self.wf_running() && !self.job_running();
        section(ui, "PID ayarı", |ui| {
            ui.label("Önerilen sıra: 1) 'Önce' testi  2) PID ayarı  3) 'Sonra' testi. Her test ısıtıcıyı hedefte 2 dakika tutup salınımı ölçer.");
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.stab_bed, false, "Nozul");
                ui.radio_value(&mut self.stab_bed, true, "Tabla");
                ui.separator();
                if self.stab_bed {
                    ui.label("Hedef");
                    ui.add(egui::DragValue::new(&mut self.cfg.pid_bed_temp).range(40..=100).suffix(" °C"));
                } else {
                    ui.label("Hedef");
                    ui.add(egui::DragValue::new(&mut self.cfg.pid_hot_temp).range(150..=250).suffix(" °C"));
                }
                ui.label("Döngü");
                ui.add(egui::DragValue::new(&mut self.cfg.pid_cycles).range(3..=15));
            });
            let bed = self.stab_bed;
            ui.horizontal(|ui| {
                if ui.add_enabled(can, egui::Button::new("1) Önce: kararlılık testi")).clicked() {
                    self.start_wf("Kararlılık testi", move |c| workflows::stability(c, bed, "Önce", 120));
                }
                if ui.add_enabled(can, egui::Button::new("2) PID otomatik ayar (M303)")).clicked() {
                    self.start_wf("PID ayarı", move |c| workflows::pid(c, bed));
                }
                if ui.add_enabled(can, egui::Button::new("3) Sonra: kararlılık testi")).clicked() {
                    self.start_wf("Kararlılık testi", move |c| workflows::stability(c, bed, "Sonra", 120));
                }
            });
            if !bed {
                ui.label(RichText::new("Nozul ayarında parça fanı %100 açılır, çünkü baskıda da açık olur.").weak());
            }
            let (pid, stab) = {
                let w = self.wf.lock().unwrap();
                (w.pid_result.clone(), w.stability.clone())
            };
            if let Some(p) = pid {
                ui.add_space(4.0);
                ui.label(RichText::new("Son PID sonucu:").strong());
                ui.label(RichText::new(p).monospace());
            }
            let heater = if bed { "Tabla" } else { "Nozul" };
            let rel: Vec<_> = stab.iter().filter(|s| s.heater == heater).collect();
            if !rel.is_empty() {
                ui.add_space(6.0);
                egui::Grid::new("stab").striped(true).num_columns(5).show(ui, |ui| {
                    for h in ["Test", "Ortalama", "Hedeften sapma", "Salınım (std)", "Min – maks"] {
                        ui.label(RichText::new(h).strong());
                    }
                    ui.end_row();
                    for s in &rel {
                        ui.label(&s.label);
                        ui.label(format!("{:.2} °C", s.mean));
                        ui.label(format!("{:+.2} °C", s.mean - s.target));
                        ui.label(format!("±{:.2} °C", s.std));
                        ui.label(format!("{:.1} – {:.1} °C", s.min, s.max));
                        ui.end_row();
                    }
                });
                Plot::new("stabplot").height(200.0).legend(Legend::default()).allow_scroll(false).show(ui, |pu| {
                    for s in &rel {
                        let col = if s.label == "Önce" { Color32::from_rgb(200, 120, 40) } else { Color32::from_rgb(40, 140, 80) };
                        pu.line(Line::new(s.label.clone(), PlotPoints::from(s.series.clone())).color(col).width(2.0));
                    }
                });
            }
        });
    }
}

// ------------------------------------------------------------------ Sihirbazlar
impl App {
    fn tab_sihirbaz(&mut self, ui: &mut egui::Ui) {
        let can = self.connected() && !self.wf_running() && !self.job_running();
        let (cur, extruded, zold, zready) = {
            let w = self.wf.lock().unwrap();
            (w.esteps_current, w.esteps_extruded, w.zoff_old, w.zoff_ready)
        };

        section(ui, "E-steps (ekstrüder adım) kalibrasyonu", |ui| {
            ui.label("1) Hazırla: mevcut değeri okur, nozulu 200 °C'ye ısıtır. Filament takılı olmalı.");
            if ui.add_enabled(can, egui::Button::new("Hazırla")).clicked() {
                self.start_wf("E-steps", workflows::esteps_prepare);
            }
            if let Some(e) = cur {
                ui.label(format!("Mevcut E adım değeri: {:.2} adım/mm", e));
                ui.label("2) Filamente, ekstrüderin giriş deliğinden 120 mm yukarıya kalemle işaret koy.");
                if ui.add_enabled(can, egui::Button::new("100 mm it")).clicked() {
                    self.start_wf("E-steps", workflows::esteps_extrude);
                }
                if extruded {
                    ui.label("3) İşaretle giriş deliği arasında kalan mesafeyi kumpasla ölç:");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut self.esteps_remaining).speed(0.1).range(0.0..=119.0).suffix(" mm"));
                        let moved = 120.0 - self.esteps_remaining;
                        let new = e * 100.0 / moved.max(1.0);
                        ui.label(format!("Gerçekte {:.1} mm itilmiş. Yeni değer: {:.2}", moved, new));
                        if ui.add_enabled(self.connected(), egui::Button::new("Uygula ve kaydet")).clicked() {
                            self.send(&format!("M92 E{:.2}", new));
                            self.send("M500");
                            self.send("M104 S0");
                            let mut w = self.wf.lock().unwrap();
                            w.esteps_current = Some(new);
                            w.esteps_extruded = false;
                            w.status = format!("E adım değeri {:.2} olarak kaydedildi. İstersen testi tekrarla.", new);
                        }
                    });
                    ui.label(RichText::new("Kalan mesafe 20 mm ise ekstrüder doğru ayarlı demektir.").weak());
                }
            }
        });

        section(ui, "Z offset sihirbazı (kâğıt testi)", |ui| {
            ui.label("Tablayı 60 °C, nozulu 150 °C'ye ısıtır, home alır ve nozulu tablanın ortasında Z=0'a indirir. Nozulun ucu temiz olmalı.");
            if ui.add_enabled(can && !zready, egui::Button::new("Hazırla")).clicked() {
                self.zoff_cur = 0.0;
                self.start_wf("Z offset", workflows::zoffset_prepare);
            }
            if zready {
                let old = zold.unwrap_or(0.0);
                ui.label(format!("Mevcut Z offset: {:.3} mm   •   nozul şu an Z = {:+.3}", old, self.zoff_cur));
                ui.horizontal(|ui| {
                    for d in [-0.1, -0.05, -0.01, 0.01, 0.05, 0.1] {
                        let t = if d < 0.0 { format!("{:.2}", d) } else { format!("+{:.2}", d) };
                        if ui.add_enabled(self.connected(), egui::Button::new(t)).clicked() {
                            if self.zoff_cur + d < -3.0 {
                                continue;
                            }
                            self.zoff_cur += d;
                            self.send("G91");
                            self.send(&format!("G1 Z{:.2} F120", d));
                            self.send("G90");
                        }
                    }
                });
                let new = old + self.zoff_cur;
                ui.label(RichText::new(format!("Kâğıt hafif sürtünüyorsa yeni Z offset: {:.3} mm", new)).strong());
                ui.horizontal(|ui| {
                    if ui.button("Kaydet").clicked() {
                        self.send(&format!("M851 Z{:.3}", new));
                        self.send("M211 S1");
                        self.send("M500");
                        self.send("G91");
                        self.send("G1 Z10 F600");
                        self.send("G90");
                        self.send("M104 S0");
                        self.send("M140 S0");
                        let mut w = self.wf.lock().unwrap();
                        w.zoff_ready = false;
                        w.zoff_old = Some(new);
                        w.status = format!("Z offset {:.3} mm olarak kaydedildi.", new);
                    }
                    if ui.button("Vazgeç").clicked() {
                        self.send("M211 S1");
                        self.send("G91");
                        self.send("G1 Z10 F600");
                        self.send("G90");
                        self.send("M104 S0");
                        self.send("M140 S0");
                        let mut w = self.wf.lock().unwrap();
                        w.zoff_ready = false;
                        w.status = "Z offset değişmedi.".into();
                    }
                });
                ui.label(RichText::new("Bu adımda yazılım Z sınırı kapalı (M211 S0). Nozulu tablaya bastırma; kâğıt yırtılıyorsa yukarı al.").color(Color32::from_rgb(180, 90, 0)));
            }
        });
    }
}

// ------------------------------------------------------------------ Konsol
impl App {
    fn tab_konsol(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut self.console_input).hint_text("G-code yaz, Enter'a bas (örn. M503)").desired_width(420.0));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.add_enabled(self.connected(), egui::Button::new("Gönder")).clicked() || enter) && !self.console_input.trim().is_empty() {
                let l = self.console_input.trim().to_string();
                if self.shared.lock().unwrap().job.as_ref().map(|j| j.state == JobState::Running && j.kind == JobKind::Upload).unwrap_or(false) {
                    self.popup = Some("SD'ye yükleme sürerken komut gönderilemez (dosyaya yazılır).".into());
                } else {
                    self.send(&l);
                }
                self.console_input.clear();
                r.request_focus();
            }
            for q in ["M503", "M115", "M851", "M420 V", "M105"] {
                if ui.add_enabled(self.connected(), egui::Button::new(q)).clicked() {
                    self.send(q);
                }
            }
            if ui.button("Temizle").clicked() {
                self.shared.lock().unwrap().log.clear();
            }
        });
        ui.separator();
        let log: Vec<String> = self.shared.lock().unwrap().log.iter().cloned().collect();
        egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).max_height(ui.available_height()).show(ui, |ui| {
            for l in log.iter().rev().take(1500).rev() {
                let col = if l.contains("!!") {
                    Color32::from_rgb(220, 60, 60)
                } else if l.contains(" >> ") {
                    Color32::from_rgb(90, 140, 230)
                } else {
                    ui.visuals().text_color()
                };
                ui.label(RichText::new(l).monospace().color(col));
            }
        });
    }
}

// ------------------------------------------------------------------ Ayarlar
impl App {
    fn tab_ayarlar(&mut self, ui: &mut egui::Ui) {
        section(ui, "Bağlantı", |ui| {
            egui::Grid::new("conn").num_columns(2).show(ui, |ui| {
                numu(ui, "Baud hızı", &mut self.cfg.baud, 9600..=1_000_000, "");
                ui.label("DTR");
                ui.checkbox(&mut self.cfg.dtr, "Bağlanırken DTR sinyali ver")
                    .on_hover_text("Kapalı kalması önerilir. Bazı kartlar DTR ile yeniden başlar ve SD karttan süren baskı kesilir. Yalnızca kartın veri göndermiyorsa aç.");
                ui.end_row();
                num(ui, "Baskı alanı (kare)", &mut self.cfg.bed_size, 1.0, 100.0..=400.0, " mm");
            });
            let fw = self.shared.lock().unwrap().firmware.clone();
            if !fw.is_empty() {
                ui.label(RichText::new(fw).weak().small());
            }
        });

        section(ui, "Telegram", |ui| {
            ui.label("Baskı bitince, yazıcı hata verince ya da USB bağlantısı koparsa telefonuna mesaj gelir. \
                      Bota /foto yazarsan webcam'den anlık kare, /durum yazarsan sıcaklık ve baskı durumu gönderir.");
            ui.checkbox(&mut self.cfg.tg_enabled, "Telegram'ı aç");
            egui::Grid::new("tg").num_columns(2).show(ui, |ui| {
                ui.label("Bot token");
                ui.add(egui::TextEdit::singleline(&mut self.cfg.tg_token).password(true).desired_width(360.0));
                ui.end_row();
                ui.label("Chat id");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.cfg.tg_chat).desired_width(200.0));
                    if ui.button("Chat id'yi bul").clicked() {
                        match notify::find_chat_id(&self.cfg.tg_token) {
                            Ok(id) => self.cfg.tg_chat = id,
                            Err(e) => self.popup = Some(e),
                        }
                    }
                });
                ui.end_row();
            });
            if ui.button("Test mesajı gönder").clicked() {
                let (t, c, log) = (self.cfg.tg_token.clone(), self.cfg.tg_chat.clone(), self.notify_log.clone());
                std::thread::spawn(move || {
                    let r = notify::send_telegram(&t, &c, "Yaz Kızım bağlandı. Komutlar için /yardim yaz.");
                    log.lock().unwrap().push(match r {
                        Ok(()) => "Test mesajı gönderildi.".into(),
                        Err(e) => e,
                    });
                });
            }
            ui.label(RichText::new(
                "Kurulum: 1) Telegram'da @BotFather'a /newbot yaz, botuna bir ad ver ve verdiği token'ı yukarı yapıştır. \
                 2) Kendi botunu aç ve ona herhangi bir mesaj at. 3) 'Chat id'yi bul'a bas. 4) 'Telegram'ı aç' kutusunu işaretle. \
                 Bot yalnızca bu chat id'den gelen komutlara cevap verir. /foto için Timelapse bölümünden kamera seçili olmalı.",
            ).weak());
            let nl = self.notify_log.lock().unwrap();
            for l in nl.iter().rev().take(4) {
                ui.label(RichText::new(l).small());
            }
        });

        section(ui, "Timelapse (webcam)", |ui| {
            ui.label("Kare almak ve videoyu birleştirmek için ffmpeg gerekir. ffmpeg.org'dan indirip ffmpeg.exe'nin yolunu aşağıya yaz");
            egui::Grid::new("tl").num_columns(2).show(ui, |ui| {
                ui.label("ffmpeg yolu");
                ui.add(egui::TextEdit::singleline(&mut self.cfg.ffmpeg).desired_width(320.0));
                ui.end_row();
                ui.label("Kamera");
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("cam")
                        .width(260.0)
                        .selected_text(if self.cfg.tl_camera.is_empty() { "seçilmedi" } else { &self.cfg.tl_camera })
                        .show_ui(ui, |ui| {
                            for c in self.cameras.clone() {
                                ui.selectable_value(&mut self.cfg.tl_camera, c.clone(), c);
                            }
                        });
                    if ui.button("Kameraları bul").clicked() {
                        match timelapse::list_cameras(&self.cfg.ffmpeg) {
                            Ok(c) if c.is_empty() => self.popup = Some("Kamera bulunamadı.".into()),
                            Ok(c) => self.cameras = c,
                            Err(e) => self.popup = Some(e),
                        }
                    }
                    if ui.add_enabled(!self.cfg.tl_camera.is_empty(), egui::Button::new("Deneme karesi")).clicked() {
                        let dir = self.cfg.timelapse_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        let out = dir.join("deneme.jpg");
                        match timelapse::capture(&self.cfg.ffmpeg, &self.cfg.tl_camera, &out) {
                            Ok(()) => self.popup = Some(format!("Kare kaydedildi: {}", out.display())),
                            Err(e) => self.popup = Some(format!("Kare alınamadı: {}", e)),
                        }
                    }
                });
                ui.end_row();
                ui.label("Kayıt klasörü");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.cfg.tl_dir).hint_text("boşsa programın yanındaki 'timelapse'").desired_width(320.0));
                    if ui.button("Seç...").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            self.cfg.tl_dir = d.display().to_string();
                        }
                    }
                });
                ui.end_row();
                numu(ui, "Video kare hızı", &mut self.cfg.tl_fps, 5..=60, " fps");
            });
            ui.checkbox(&mut self.cfg.tl_enabled, "USB baskılarda timelapse kaydet");
            if ui.button("ffmpeg kurulu mu?").clicked() {
                self.popup = Some(if timelapse::ffmpeg_ok(&self.cfg.ffmpeg) { "ffmpeg bulundu.".into() } else { "ffmpeg bulunamadı. ffmpeg.org'dan indirip ffmpeg.exe'nin tam yolunu 'ffmpeg yolu' alanına yaz.".into() });
            }
        });

        section(ui, "Hakkında", |ui| {
            ui.label("Yaz Kızım 0.1 — Marlin firmware kullanan 3D yazıcılar için.");
            ui.label(RichText::new(format!("Ayarlar ve mesh geçmişi şu klasörde: {}", crate::config::app_dir().display())).weak());
        });
    }
}
