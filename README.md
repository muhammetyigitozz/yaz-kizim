# Yaz Kızım

Marlin firmware kullanan 3D yazıcılar için Windows masaüstü programı. Yazıcıya USB kablosuyla bağlanır; baskı gönderir, tablayı seviyelemene yardım eder ve kalibrasyonları adım adım yaptırır.

Rust ve [egui](https://github.com/emilk/egui) ile yazıldı.

## Gereksinimler

- Marlin tabanlı firmware ve USB seri bağlantı
- Seviye asistanı ve mesh için BLTouch, CR Touch gibi bir tabla probu
- Baskı alanı, prob ofsetleri ve seviye düğmelerinin konumları **Ayarlar** ve **Tabla** sekmelerinden yazıcına göre ayarlanır

## Neler yapabilir?

- **Seviye asistanı:** Tabla probuyla tablanın köşelerini ölçer ve her seviye düğmesi için "sık" ya da "gevşet", kaç tur çevrileceğini gösterir.
- **Mesh haritası:** Tablanın yükseklik haritasını renkli tablo ve döndürülebilir 3D görüntü olarak gösterir. Ölçümleri saklar, iki ölçümü karşılaştırabilirsin.
- **Baskı:** G-code'u USB'den basar ya da SD karta yükleyip karttan bastırır. Karttan basarken kabloyu çekebilirsin.
- **Canlı ayar:** Baskı sırasında ilk katman yüksekliğini (babystep), hızı ve akışı değiştirebilirsin.
- **Sıcaklık ve PID:** Canlı sıcaklık grafiği, PID otomatik ayarı, ayardan önce ve sonra sıcaklığın ne kadar oynadığını ölçen test.
- **Sihirbazlar:** E-steps (ekstrüder adımı) ve Z offset (kâğıt testi).
- **Telegram:** Baskı bitince ya da bir sorun çıkınca mesaj gönderir. Bota `/foto` yazınca webcam'den anlık kare, `/durum` yazınca sıcaklık ve baskı durumunu gönderir.
- **Timelapse:** USB baskıda her katmanda webcam'den kare alır ve sonunda video yapar (ffmpeg gerekir).

## Kurulum

Henüz hazır `.exe` yok, kendin derlemen gerekiyor.

1. Rust'ı kur. PowerShell'de:
   ```powershell
   Invoke-WebRequest https://win.rustup.rs/x86_64 -OutFile $env:TEMP\rustup-init.exe
   & $env:TEMP\rustup-init.exe -y --default-host x86_64-pc-windows-gnu --profile minimal
   ```
2. MinGW-w64'ü kur (derleme için `dlltool` gerekiyor). Yönetici PowerShell'de: `choco install mingw -y`
3. PowerShell'i kapatıp yeni bir pencere aç.
4. Bu depoyu indir ve klasörde `derle.bat` dosyasını çalıştır.
5. Bitince klasörde `Yaz Kızım.exe` oluşur.

Visual Studio gerekmez.

## Kullanım

1. Yazıcıyı USB ile bilgisayara bağla.
2. Yazıcıya bağlanan başka bir program (dilimleyici, Pronterface vb.) açıksa kapat; aynı porta iki program bağlanamaz.
3. Programı aç, portu seç ve **Bağlan**'a bas.

## Telegram kurulumu

1. Telegram'da @BotFather'a `/newbot` yaz, bota bir ad ver ve verdiği token'ı kopyala.
2. Programda **Ayarlar > Telegram** bölümüne token'ı yapıştır.
3. Telegram'da kendi botunu aç ve ona herhangi bir mesaj at.
4. Programda **Chat id'yi bul**'a bas, sonra **Telegram'ı aç** kutusunu işaretle.

Bot yalnızca bu chat id'den gelen komutlara cevap verir. `/foto` için **Ayarlar > Timelapse** bölümünde bir kamera seçili olmalı.

## Dikkat

- USB'den baskı yaparken kablo çıkarsa ya da bilgisayar uykuya geçerse baskı yarıda kalır ve ısıtıcılar açık kalabilir. Uzun baskılar için **SD'ye yükle ve bas** daha güvenli.
- SD karta USB'den yazma her firmware'de çalışmayabilir. Önce **SD yazma testi** ile dene.
- **ACİL DUR** düğmesi yazıcıyı hemen durdurur. Sonra yazıcıyı kapatıp açman gerekir.
- Program henüz gerçek bir yazıcıda yeterince denenmedi. İlk kullanımda yazıcının başında ol.

## Klasör yapısı

```
kaynak/src/
  app.rs        arayüz
  printer.rs    seri port ve yazıcıyla konuşma
  gcode.rs      yazıcı yanıtlarını okuma
  level.rs      seviye hesabı
  mesh.rs       mesh geçmişi ve çizimler
  workflows.rs  çok adımlı işlemler (ölçüm, PID, sihirbazlar)
  notify.rs     Telegram
  timelapse.rs  webcam ve video
kaynak/test/
  fake_marlin.py  testler için sahte yazıcı
```

Testleri çalıştırmak için `kaynak` klasöründe: `cargo test`
