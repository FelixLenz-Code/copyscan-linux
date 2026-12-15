//! Eine gescannte Seite samt nicht-destruktiver Bearbeitung.
//!
//! Das rohe Scan-PNG bleibt unangetastet; alle Änderungen sind nur Parameter
//! (`Edits`), die bei Bedarf frisch auf das Original angewandt werden. Der
//! teure Teil (Drehung, Deskew, Auto-Weiß) wird je Auflösungsstufe gecacht,
//! damit Regler (Helligkeit/Kontrast) flüssig bleiben.

use std::io::Cursor;
use std::path::PathBuf;

use anyhow::{Context, Result};
use image::{codecs::jpeg::JpegEncoder, RgbImage};
use serde::{Deserialize, Serialize};

use crate::imaging::{self, ColorMode};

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
    /// Pixelmaße der fertigen Ausgabe (nach allen Bearbeitungen)
    pub width: u32,
    pub height: u32,
    /// Pixelmaße ohne Zuschnitt (für das Zuschnitt-Werkzeug)
    pub uncropped_width: u32,
    pub uncropped_height: u32,
    /// Version, zu der width/height gehören (0 = noch nie gerendert)
    pub rendered_version: u64,
}

pub struct Page {
    pub id: u64,
    pub original: PathBuf,
    pub format: String,
    pub dpi: u32,
    pub edits: Edits,
    pub defaults: Edits,
    /// Zählt jede Bearbeitung hoch; Cache-Schlüssel für die Oberfläche.
    pub version: u64,
    base: Option<RgbImage>,
    skew: Option<(u32, f32)>,
    geo_base: Option<((u32, bool, bool), RgbImage)>,
    geo_full: Option<((u32, bool, bool), RgbImage)>,
    /// fertige Ausgabe in voller Auflösung, passend zu `version`
    rendered: Option<(u64, RgbImage)>,
    jpeg_full: Option<(u64, Vec<u8>)>,
    jpeg_thumb: Option<(u64, Vec<u8>)>,
    out_size: (u32, u32),
    out_version: u64,
    uncropped_size: (u32, u32),
}

impl Page {
    pub fn new(id: u64, original: PathBuf, format: String, dpi: u32, scan_mode: &str) -> Self {
        let defaults = Edits::defaults_for(scan_mode);
        Page {
            id,
            original,
            format,
            dpi,
            edits: defaults.clone(),
            defaults,
            version: 1,
            base: None,
            skew: None,
            geo_base: None,
            geo_full: None,
            rendered: None,
            jpeg_full: None,
            jpeg_thumb: None,
            out_size: (0, 0),
            out_version: 0,
            uncropped_size: (0, 0),
        }
    }

    pub fn info(&self) -> PageInfo {
        PageInfo {
            id: self.id,
            version: self.version,
            edits: self.edits.clone(),
            defaults: self.defaults.clone(),
            format: self.format.clone(),
            dpi: self.dpi,
            width: self.out_size.0,
            height: self.out_size.1,
            uncropped_width: self.uncropped_size.0,
            uncropped_height: self.uncropped_size.1,
            rendered_version: self.out_version,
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

    fn open_original(&self) -> Result<RgbImage> {
        let img = image::open(&self.original)
            .with_context(|| format!("Scan nicht lesbar: {}", self.original.display()))?;
        Ok(img.to_rgb8())
    }

    fn base_image(&mut self) -> Result<&RgbImage> {
        if self.base.is_none() {
            let full = self.open_original()?;
            self.base = Some(imaging::thumbnail(&full, PREVIEW_MAX));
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
        let cached = if full { &self.geo_full } else { &self.geo_base };
        if let Some((s, img)) = cached {
            if *s == sig {
                return Ok(img.clone());
            }
        }
        let src = if full {
            let orig = self.open_original()?;
            // Basisbild gleich mit ableiten: spart später ein zweites Dekodieren
            // des (bei 300 dpi ~12 MB großen) PNGs für die erste Vorschau.
            if self.base.is_none() {
                self.base = Some(imaging::thumbnail(&orig, PREVIEW_MAX));
            }
            orig
        } else {
            self.base_image()?.clone()
        };
        let mut img = imaging::rotate_quarter(src, self.edits.rotation);
        if self.edits.deskew {
            let a = self.skew_angle()?;
            img = imaging::rotate_expand(&img, a);
        }
        if self.edits.autowhite {
            img = imaging::whiten_document(&img);
        }
        if full {
            self.uncropped_size = img.dimensions();
            self.geo_full = Some((sig, img.clone()));
        } else {
            self.geo_base = Some((sig, img.clone()));
        }
        Ok(img)
    }

    fn finish(&self, mut img: RgbImage, skip_crop: bool) -> RgbImage {
        if let (Some(c), false) = (self.edits.crop, skip_crop) {
            img = imaging::crop(img, c);
        }
        imaging::adjust(&mut img, self.edits.brightness, self.edits.contrast, self.edits.color);
        img
    }

    /// Schnelle Vorschau aus dem verkleinerten Basisbild (JPEG).
    pub fn preview_jpeg(&mut self, skip_crop: bool) -> Result<Vec<u8>> {
        let geo = self.geo(false)?;
        let img = self.finish(geo, skip_crop);
        encode_jpeg(&img, 88)
    }

    /// Fertige Ausgabe in voller Auflösung (gecacht je Version).
    pub fn render_full(&mut self) -> Result<RgbImage> {
        if let Some((v, img)) = &self.rendered {
            if *v == self.version {
                return Ok(img.clone());
            }
        }
        let geo = self.geo(true)?;
        let img = self.finish(geo, false);
        self.out_size = img.dimensions();
        self.out_version = self.version;
        self.rendered = Some((self.version, img.clone()));
        Ok(img)
    }

    /// Vollbild als JPEG für die Arbeitsfläche (zeigt die echte Scan-Schärfe).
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

    pub fn thumb_jpeg(&mut self) -> Result<Vec<u8>> {
        if let Some((v, data)) = &self.jpeg_thumb {
            if *v == self.version {
                return Ok(data.clone());
            }
        }
        let img = self.render_full()?;
        let data = encode_jpeg(&imaging::thumbnail(&img, THUMB_MAX), 85)?;
        self.jpeg_thumb = Some((self.version, data.clone()));
        Ok(data)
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
