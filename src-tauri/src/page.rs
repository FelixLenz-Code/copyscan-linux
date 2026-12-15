//! Eine gescannte Seite samt nicht-destruktiver Bearbeitung.
//!
//! Das rohe Scan-PNG bleibt unangetastet; alle Änderungen sind nur Parameter
//! (`Edits`), die bei Bedarf frisch auf das Original angewandt werden. Der
//! teure Teil (Drehung, Deskew, Auto-Weiß) wird je Auflösungsstufe gecacht,
//! damit Regler (Helligkeit/Kontrast) flüssig bleiben.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use image::{codecs::jpeg::JpegEncoder, GrayImage, RgbImage};
use serde::{Deserialize, Serialize};

use crate::imaging::{self, ColorMode};
use crate::{analyze, ocr};

/// Kantenlänge des schnellen Vorschau-Basisbilds.
const PREVIEW_MAX: u32 = 1600;
/// Kantenlänge der Miniaturen in der Seitenleiste.
const THUMB_MAX: u32 = 360;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Edits {
    /// 0/90/180/270 Grad im Uhrzeigersinn
    pub rotation: u32,
    /// Zuschnitt als Anteile 0..1 (l, t, r, b), bezogen auf das gedrehte Bild
    pub crop: Option<[f32; 4]>,
    pub color: ColorMode,
    pub contrast: f32,
    pub brightness: f32,
    /// Schräglage automatisch geraderücken
    pub deskew: bool,
    /// Hintergrund weiß, Schrift schwarz
    pub autowhite: bool,
}

impl Edits {
    /// Startwerte passend zum Scanmodus: Farbfilter wie gescannt; Auto-Weiß
    /// ist an, denn der Rohscan ist flau – nur bei S/W-Scans nutzlos.
    pub fn defaults_for(scan_mode: &str) -> Self {
        let color = match scan_mode {
            "Gray" => ColorMode::Gray,
            "Lineart" => ColorMode::Bw,
            _ => ColorMode::Color,
        };
        Edits {
            rotation: 0,
            crop: None,
            color,
            contrast: 1.0,
            brightness: 1.0,
            deskew: false,
            autowhite: scan_mode != "Lineart",
        }
    }

    fn geo_sig(&self) -> (u32, bool, bool) {
        (self.rotation, self.deskew, self.autowhite)
    }
}

/// Was die Oberfläche über eine Seite wissen muss.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo {
    pub id: u64,
    pub version: u64,
    pub edits: Edits,
    pub defaults: Edits,
    pub format: String,
    pub dpi: u32,
    /// Pixelmaße der fertigen Ausgabe – berechnet, nicht gerendert
    pub width: u32,
    pub height: u32,
    /// Pixelmaße ohne Zuschnitt (für das Zuschnitt-Werkzeug)
    pub uncropped_width: u32,
    pub uncropped_height: u32,
    /// Version, zu der die Miniatur fertig ist (0 = noch keine)
    pub thumb_version: u64,
    /// Cache-Schlüssel der Vorschau ohne Helligkeit/Kontrast
    pub plain_key: String,
    /// mittlere Helligkeit des Vorschaubilds (0..255) – damit die Oberfläche
    /// Kontrast beim Ziehen exakt wie Pillow nachbilden kann
    pub mean: Option<f32>,
}

type Sig = (u32, bool, bool);

pub struct Page {
    pub id: u64,
    pub original: PathBuf,
    pub format: String,
    pub dpi: u32,
    pub edits: Edits,
    pub defaults: Edits,
    /// Zählt jede Bearbeitung hoch; Cache-Schlüssel für die Oberfläche.
    pub version: u64,
    /// Pixelmaße des Rohscans (aus dem PNG-Kopf, ohne Dekodieren)
    orig_size: (u32, u32),
    base: Option<RgbImage>,
    skew: Option<(u32, f32)>,
    geo_base: Option<(Sig, RgbImage, f32)>,
    geo_full: Option<(Sig, RgbImage)>,
    /// fertige Ausgabe in voller Auflösung, passend zu `version`
    rendered: Option<(u64, RgbImage)>,
    jpeg_full: Option<(u64, Vec<u8>)>,
    jpeg_thumb: Option<(u64, Vec<u8>)>,
    /// Vorschau-JPEGs: (Version, Art, Daten)
    jpeg_preview: Vec<(u64, Preview, Vec<u8>)>,
    /// Vorschau ohne Helligkeit/Kontrast, gecacht nach allem anderen –
    /// bleibt beim Ziehen der Regler gültig
    jpeg_plain: Option<(String, Vec<u8>)>,
}

/// Arten der schnellen Vorschau
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Preview {
    /// fertig bearbeitet
    Final,
    /// ohne Zuschnitt (Zuschnitt-Werkzeug)
    Uncropped,
    /// ohne Helligkeit/Kontrast – die setzt die Oberfläche beim Ziehen live
    Plain,
}

impl Page {
    pub fn new(id: u64, original: PathBuf, format: String, dpi: u32, scan_mode: &str) -> Self {
        let defaults = Edits::defaults_for(scan_mode);
        let orig_size = image::image_dimensions(&original).unwrap_or((0, 0));
        Page {
            id,
            original,
            format,
            dpi,
            edits: defaults.clone(),
            defaults,
            version: 1,
            orig_size,
            base: None,
            skew: None,
            geo_base: None,
            geo_full: None,
            rendered: None,
            jpeg_full: None,
            jpeg_thumb: None,
            jpeg_preview: Vec::new(),
            jpeg_plain: None,
        }
    }

    /// Ausgabemaße berechnen statt rendern: Drehung, Geraderücken (wie
    /// `rotate_expand`) und Zuschnitt (wie `imaging::crop`).
    fn dims(&mut self) -> ((u32, u32), (u32, u32)) {
        let (mut w, mut h) = self.orig_size;
        if self.edits.rotation % 180 == 90 {
            std::mem::swap(&mut w, &mut h);
        }
        if self.edits.deskew {
            let a = self.skew_angle().unwrap_or(0.0);
            if a.abs() >= 0.3 {
                let (s, c) = a.to_radians().sin_cos();
                let nw = (w as f32 * c.abs() + h as f32 * s.abs()).ceil() as u32;
                let nh = (w as f32 * s.abs() + h as f32 * c.abs()).ceil() as u32;
                (w, h) = (nw, nh);
            }
        }
        let uncropped = (w, h);
        let out = match self.edits.crop {
            Some(f) => {
                let px = |v: f32, n: u32| (v.clamp(0.0, 1.0) * n as f32) as u32;
                let (l, t, r, b) = (px(f[0], w), px(f[1], h), px(f[2], w), px(f[3], h));
                if r > l && b > t { (r - l, b - t) } else { (w, h) }
            }
            None => (w, h),
        };
        (uncropped, out)
    }

    pub fn info(&mut self) -> PageInfo {
        let ((uw, uh), (w, h)) = self.dims();
        let sig = self.edits.geo_sig();
        let mean = self.geo_base.as_ref().filter(|g| g.0 == sig).map(|g| g.2);
        PageInfo {
            id: self.id,
            version: self.version,
            edits: self.edits.clone(),
            defaults: self.defaults.clone(),
            format: self.format.clone(),
            dpi: self.dpi,
            width: w,
            height: h,
            uncropped_width: uw,
            uncropped_height: uh,
            thumb_version: self.jpeg_thumb.as_ref().map(|t| t.0).unwrap_or(0),
            plain_key: self.plain_key(),
            mean,
        }
    }

    pub fn set_edits(&mut self, edits: Edits) {
        if edits != self.edits {
            // Nach dem Drehen passt der alte Zuschnitt nicht mehr.
            let mut edits = edits;
            if edits.rotation != self.edits.rotation {
                edits.crop = None;
            }
            self.edits = edits;
            self.version += 1;
        }
    }

    fn open_original(&mut self) -> Result<RgbImage> {
        let img = image::open(&self.original)
            .with_context(|| format!("Scan nicht lesbar: {}", self.original.display()))?
            .to_rgb8();
        self.orig_size = img.dimensions();
        // Basisbild gleich mit ableiten: spart ein zweites Dekodieren des
        // (bei 300 dpi ~12 MB großen) PNGs.
        if self.base.is_none() {
            self.base = Some(imaging::thumbnail(&img, PREVIEW_MAX));
        }
        Ok(img)
    }

    fn base_image(&mut self) -> Result<&RgbImage> {
        if self.base.is_none() {
            self.open_original()?;
        }
        Ok(self.base.as_ref().unwrap())
    }

    /// Schräglage aus dem Basisbild, gecacht je 90°-Drehung – Vorschau und
    /// Vollbild verwenden so exakt denselben Winkel.
    fn skew_angle(&mut self) -> Result<f32> {
        let rot = self.edits.rotation;
        if let Some((r, a)) = self.skew {
            if r == rot {
                return Ok(a);
            }
        }
        let base = imaging::rotate_quarter(self.base_image()?.clone(), rot);
        let a = imaging::detect_skew(&base);
        self.skew = Some((rot, a));
        Ok(a)
    }

    fn geo(&mut self, full: bool) -> Result<RgbImage> {
        let sig = self.edits.geo_sig();
        if full {
            if let Some((s, img)) = &self.geo_full {
                if *s == sig {
                    return Ok(img.clone());
                }
            }
        } else if let Some((s, img, _)) = &self.geo_base {
            if *s == sig {
                return Ok(img.clone());
            }
        }
        let src = if full { self.open_original()? } else { self.base_image()?.clone() };
        let mut img = imaging::rotate_quarter(src, self.edits.rotation);
        if self.edits.deskew {
            let a = self.skew_angle()?;
            img = imaging::rotate_expand(&img, a);
        }
        if self.edits.autowhite {
            img = imaging::whiten_document(&img);
        }
        if full {
            self.geo_full = Some((sig, img.clone()));
        } else {
            let mean = imaging::mean_luma(&img);
            self.geo_base = Some((sig, img.clone(), mean));
        }
        Ok(img)
    }

    fn finish(&self, mut img: RgbImage, kind: Preview) -> RgbImage {
        if let (Some(c), false) = (self.edits.crop, kind == Preview::Uncropped) {
            img = imaging::crop(img, c);
        }
        let (b, c) = if kind == Preview::Plain { (1.0, 1.0) } else { (self.edits.brightness, self.edits.contrast) };
        imaging::adjust(&mut img, b, c, self.edits.color);
        img
    }

    /// Schnelle Vorschau aus dem verkleinerten Basisbild (JPEG, gecacht).
    pub fn preview_jpeg(&mut self, kind: Preview) -> Result<Vec<u8>> {
        if kind == Preview::Plain {
            let key = self.plain_key();
            if let Some((k, data)) = &self.jpeg_plain {
                if *k == key {
                    return Ok(data.clone());
                }
            }
            let geo = self.geo(false)?;
            let data = encode_jpeg(&self.finish(geo, kind), 88)?;
            self.jpeg_plain = Some((key, data.clone()));
            return Ok(data);
        }
        let v = self.version;
        if let Some((_, _, data)) = self.jpeg_preview.iter().find(|p| p.0 == v && p.1 == kind) {
            return Ok(data.clone());
        }
        let geo = self.geo(false)?;
        let data = encode_jpeg(&self.finish(geo, kind), 88)?;
        self.jpeg_preview.retain(|p| p.0 == v);
        self.jpeg_preview.push((v, kind, data.clone()));
        Ok(data)
    }

    /// Schlüssel der Plain-Vorschau: alles außer Helligkeit und Kontrast.
    pub fn plain_key(&self) -> String {
        let e = &self.edits;
        format!("{}-{}-{}-{:?}-{:?}", e.rotation, e.deskew, e.autowhite, e.crop, e.color)
    }

    /// Fertige Ausgabe in voller Auflösung (gecacht je Version).
    pub fn render_full(&mut self) -> Result<RgbImage> {
        if let Some((v, img)) = &self.rendered {
            if *v == self.version {
                return Ok(img.clone());
            }
        }
        let geo = self.geo(true)?;
        let img = self.finish(geo, Preview::Final);
        self.rendered = Some((self.version, img.clone()));
        Ok(img)
    }

    /// Vollbild als JPEG – nur fürs Hineinzoomen, wenn die Vorschau nicht reicht.
    pub fn full_jpeg(&mut self) -> Result<Vec<u8>> {
        if let Some((v, data)) = &self.jpeg_full {
            if *v == self.version {
                return Ok(data.clone());
            }
        }
        let img = self.render_full()?;
        let data = encode_jpeg(&img, 92)?;
        self.jpeg_full = Some((self.version, data.clone()));
        Ok(data)
    }

    /// Miniatur aus dem Vorschaubild – die volle Auflösung braucht es dafür nicht.
    pub fn thumb_jpeg(&mut self) -> Result<Vec<u8>> {
        if let Some((v, data)) = &self.jpeg_thumb {
            if *v == self.version {
                return Ok(data.clone());
            }
        }
        let geo = self.geo(false)?;
        let img = self.finish(geo, Preview::Final);
        let data = encode_jpeg(&imaging::thumbnail(&img, THUMB_MAX), 85)?;
        self.jpeg_thumb = Some((self.version, data.clone()));
        Ok(data)
    }

    /// Startwerte ersetzen (frisch angelegte Seite, z. B. Ausweiskopie).
    pub fn set_defaults(&mut self, e: Edits) {
        self.defaults = e.clone();
        self.edits = e;
        self.version += 1;
    }

    /// Auflösung des Vorschau-Basisbilds.
    fn base_dpi(&mut self) -> Result<f32> {
        let w = self.base_image()?.width().max(self.base_image()?.height()) as f32;
        let ow = self.orig_size.0.max(self.orig_size.1).max(1) as f32;
        Ok(self.dpi as f32 * w / ow)
    }

    /// Nach der Textrichtung drehen (Tesseract-OSD auf dem Basisbild). Gilt
    /// auch als Startwert, damit „Zurücksetzen“ die Drehung behält.
    pub fn auto_orient(&mut self, tmp: &Path) -> Result<()> {
        let dpi = self.base_dpi()?.round() as u32;
        let gray = imaging::to_gray(self.base_image()?);
        if let Some(r) = ocr::orientation(&gray, dpi, tmp) {
            self.edits.rotation = r;
            self.defaults.rotation = r;
            self.version += 1;
        }
        Ok(())
    }

    /// Erkannte Vorlage auf dem Glas (Anteile des ungeschnittenen Bilds).
    pub fn detect_crop(&mut self) -> Result<Option<[f32; 4]>> {
        let pad = self.base_dpi()? * 2.0 / 25.4;
        let geo = self.geo(false)?;
        Ok(analyze::auto_crop(&geo, pad))
    }

    /// Format „Auto“: auf die erkannte Vorlage zuschneiden.
    pub fn auto_crop(&mut self) -> Result<()> {
        if let Some(c) = self.detect_crop()? {
            self.edits.crop = Some(c);
            self.defaults.crop = Some(c);
            self.version += 1;
        }
        Ok(())
    }

    pub fn is_blank(&mut self) -> Result<bool> {
        Ok(analyze::is_blank(&self.geo(false)?))
    }

    /// Fertige Seite verkleinert und grau, höchstens `max_dpi` – Eingabe der
    /// Texterkennung. Liefert Bild, dessen dpi und den Faktor zurück zur
    /// vollen Auflösung.
    pub fn ocr_image(&mut self, max_dpi: u32) -> Result<(GrayImage, u32, f32)> {
        let img = self.render_full()?;
        let (w, h) = img.dimensions();
        let (img, dpi) = if self.dpi > max_dpi {
            let s = max_dpi as f32 / self.dpi as f32;
            let small = image::imageops::resize(
                &img,
                ((w as f32 * s) as u32).max(1),
                ((h as f32 * s) as u32).max(1),
                image::imageops::FilterType::Triangle,
            );
            (small, max_dpi)
        } else {
            (img, self.dpi)
        };
        let back = w as f32 / img.width() as f32;
        Ok((imaging::to_gray(&img), dpi, back))
    }

    /// Großen Speicher freigeben (Vollbild-Caches), z. B. für Seiten, die
    /// gerade nicht bearbeitet werden. Bei 600 dpi sind das ~100 MB je Seite.
    pub fn release_full(&mut self) {
        self.geo_full = None;
        self.rendered = None;
        self.jpeg_full = None;
    }

    /// Zugeschnittene Seiten weichen vom Standardformat ab: dann gilt die
    /// natürliche Größe (aus Pixeln und dpi) statt einer A4-Streckung.
    pub fn output_format(&self) -> Option<&str> {
        if self.edits.crop.is_some() {
            None
        } else {
            Some(&self.format)
        }
    }
}

pub fn encode_jpeg(img: &RgbImage, quality: u8) -> Result<Vec<u8>> {
    let mut buf = Cursor::new(Vec::with_capacity(img.as_raw().len() / 8));
    JpegEncoder::new_with_quality(&mut buf, quality).encode_image(img)?;
    Ok(buf.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    /// Schräge Textseite als PNG auf Platte – wie ein echter Scan.
    fn skewed_scan(path: &std::path::Path) {
        let mut img = RgbImage::from_pixel(900, 1270, Rgb([232, 234, 240]));
        for line in 0..30 {
            let y0 = 80 + line * 38;
            for y in y0..y0 + 12 {
                for x in 80..820 {
                    img.put_pixel(x, y, Rgb([90, 90, 95]));
                }
            }
        }
        imaging::rotate_expand(&img, 2.5).save(path).unwrap();
    }

    #[test]
    fn berechnete_masse_stimmen_mit_rendering() {
        let path = std::env::temp_dir().join(format!("copyscan_dims_{}.png", std::process::id()));
        skewed_scan(&path);
        let mut page = Page::new(1, path.clone(), "a4".into(), 300, "Color");
        for rotation in [0, 90] {
            for deskew in [false, true] {
                for crop in [None, Some([0.1, 0.23, 0.77, 0.9])] {
                    let mut e = page.edits.clone();
                    e.rotation = rotation;
                    e.deskew = deskew;
                    e.crop = crop;
                    page.set_edits(e);
                    let info = page.info();
                    let img = page.render_full().unwrap();
                    assert_eq!(img.dimensions(), (info.width, info.height), "rot {rotation} deskew {deskew} crop {crop:?}");
                }
            }
        }
        // Vorschau-Cache: gleiche Version liefert dieselben Bytes
        let a = page.preview_jpeg(Preview::Final).unwrap();
        let b = page.preview_jpeg(Preview::Final).unwrap();
        assert_eq!(a, b);
        assert!(page.info().mean.is_some());
        let _ = std::fs::remove_file(path);
    }
}
