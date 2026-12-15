//! Minimaler, verlustfreier Bild-zu-PDF-Schreiber (Ersatz für img2pdf).
//!
//! Jede Seite ist ein Bild, Flate-komprimiert mit PNG-Prädiktor. Graustufen-
//! und S/W-Seiten werden als 8- bzw. 1-Bit-Graubild abgelegt; das macht
//! gescannte Textseiten um ein Vielfaches kleiner als RGB. Wahlweise kommt
//! unsichtbarer Text aus der Texterkennung darüber (durchsuchbares PDF), und
//! die kompakte Variante speichert Farb- und Graubilder als JPEG mit 200 dpi.

use std::io::Write;

use anyhow::Result;
use flate2::{write::ZlibEncoder, Compression};
use image::{imageops, RgbImage};

use crate::imaging::ColorMode;
use crate::ocr;

const MM_TO_PT: f32 = 72.0 / 25.4;

#[derive(Clone)]
pub struct PdfPage {
    pub image: RgbImage,
    pub color: ColorMode,
    pub dpi: u32,
    /// feste Seitengröße in mm (Hochformat) oder None = natürliche Größe
    pub paper_mm: Option<(f32, f32)>,
    /// Bild auf die Seite vergrößern (sonst höchstens Originalgröße)
    pub fill: bool,
    /// erkannter Text in Pixeln von `image` (leer = kein Textlayer)
    pub text: Vec<ocr::Line>,
    /// JPEG mit höchstens 200 dpi statt verlustfrei
    pub compact: bool,
}

impl PdfPage {
    pub fn new(image: RgbImage, color: ColorMode, dpi: u32, paper_mm: Option<(f32, f32)>) -> Self {
        PdfPage { image, color, dpi, paper_mm, fill: true, text: Vec::new(), compact: false }
    }
}

/// Kompakte Variante: auf höchstens 200 dpi verkleinern, dann JPEG – außer
/// das verlustfreie Bild ist kleiner (reine Textseiten). Liefert fertigen
/// Bild-Kopf (ohne Länge) und Daten.
fn encode_compact(page: &PdfPage) -> Result<(String, Vec<u8>)> {
    const MAX_DPI: u32 = 200;
    let (w, h) = page.image.dimensions();
    let img = if page.dpi > MAX_DPI {
        let s = MAX_DPI as f32 / page.dpi as f32;
        imageops::resize(
            &page.image,
            ((w as f32 * s).round() as u32).max(1),
            ((h as f32 * s).round() as u32).max(1),
            imageops::FilterType::Triangle,
        )
    } else {
        page.image.clone()
    };
    let (iw, ih) = img.dimensions();
    let mut jpeg = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 70);
    let space = if page.color == ColorMode::Gray {
        let gray = image::GrayImage::from_fn(iw, ih, |x, y| image::Luma([img.get_pixel(x, y)[0]]));
        enc.encode_image(&gray)?;
        "/DeviceGray"
    } else {
        enc.encode_image(&img)?;
        "/DeviceRGB"
    };
    let small = PdfPage::new(img, page.color, MAX_DPI, None);
    let (flate, fspace, bpc, colors) = encode_pixels(&small)?;
    if flate.len() < jpeg.len() {
        let head = format!(
            "<< /Type /XObject /Subtype /Image /Width {iw} /Height {ih} /ColorSpace {fspace} \
             /BitsPerComponent {bpc} /Filter /FlateDecode \
             /DecodeParms << /Predictor 12 /Colors {colors} /BitsPerComponent {bpc} /Columns {iw} >>"
        );
        return Ok((head, flate));
    }
    let head = format!(
        "<< /Type /XObject /Subtype /Image /Width {iw} /Height {ih} /ColorSpace {space} \
         /BitsPerComponent 8 /Filter /DCTDecode"
    );
    Ok((head, jpeg))
}

/// Bilddaten im passenden Farbraum + Prädiktor-Zeilenfilter ("Up").
fn encode_pixels(page: &PdfPage) -> Result<(Vec<u8>, &'static str, u8, u32)> {
    let (w, h) = page.image.dimensions();
    let raw = page.image.as_raw();
    let (colors, bpc, row_bytes): (u32, u8, usize) = match page.color {
        ColorMode::Color => (3, 8, w as usize * 3),
        ColorMode::Gray => (1, 8, w as usize),
        ColorMode::Bw => (1, 1, (w as usize).div_ceil(8)),
    };
    let mut rows: Vec<Vec<u8>> = Vec::with_capacity(h as usize);
    for y in 0..h as usize {
        let src = &raw[y * w as usize * 3..(y + 1) * w as usize * 3];
        let row = match page.color {
            ColorMode::Color => src.to_vec(),
            ColorMode::Gray => src.chunks_exact(3).map(|p| p[0]).collect(),
            ColorMode::Bw => {
                let mut r = vec![0u8; row_bytes];
                for (x, p) in src.chunks_exact(3).enumerate() {
                    if p[0] >= 128 {
                        r[x / 8] |= 0x80 >> (x % 8);
                    }
                }
                r
            }
        };
        rows.push(row);
    }
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::new(6));
    let zero = vec![0u8; row_bytes];
    for y in 0..rows.len() {
        let prev = if y == 0 { &zero } else { &rows[y - 1] };
        enc.write_all(&[2])?; // PNG-Filter "Up"
        let filtered: Vec<u8> = rows[y].iter().zip(prev).map(|(a, b)| a.wrapping_sub(*b)).collect();
        enc.write_all(&filtered)?;
    }
    let space = if colors == 3 { "/DeviceRGB" } else { "/DeviceGray" };
    Ok((enc.finish()?, space, bpc, colors))
}

/// Seiten- und Bildmaße in Punkt: wie img2pdf mit festem Format und
/// `auto_orient` – Querformat-Bilder bekommen eine Querformat-Seite, das Bild
/// wird eingepasst und zentriert.
fn layout(page: &PdfPage) -> (f32, f32, f32, f32, f32, f32) {
    let (w, h) = page.image.dimensions();
    let dpi = page.dpi.max(1) as f32;
    let img_w = w as f32 / dpi * 72.0;
    let img_h = h as f32 / dpi * 72.0;
    match page.paper_mm {
        None => (img_w, img_h, 0.0, 0.0, img_w, img_h),
        Some((pw, ph)) => {
            let (mut pw, mut ph) = (pw * MM_TO_PT, ph * MM_TO_PT);
            if (w > h) != (pw > ph) {
                std::mem::swap(&mut pw, &mut ph);
            }
            let mut s = (pw / img_w).min(ph / img_h);
            if !page.fill {
                s = s.min(1.0);
            }
            let (dw, dh) = (img_w * s, img_h * s);
            (pw, ph, (pw - dw) / 2.0, (ph - dh) / 2.0, dw, dh)
        }
    }
}

/// Zählt geschriebene Bytes mit (für die xref-Tabelle).
struct Counting<W: Write> {
    inner: W,
    pos: usize,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(b)?;
        self.pos += n;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Helvetica-Breiten (1/1000 em) für ASCII 32..126 – damit der unsichtbare
/// Text genau so breit ist wie das Wort im Bild.
const HELV: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667, 611, 778,
    722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278,
    278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

/// Zeichen in WinAnsiEncoding (Umlaute, ß, €, Anführungszeichen …).
fn winansi(text: &str) -> Vec<u8> {
    let text = text.replace('ﬁ', "fi").replace('ﬂ', "fl").replace('ﬀ', "ff");
    text.chars()
        .map(|c| match c as u32 {
            0x20..=0x7e | 0xa0..=0xff => c as u32 as u8,
            _ => match c {
                '€' => 0x80, '‚' => 0x82, '„' => 0x84, '…' => 0x85, '‘' => 0x91, '’' => 0x92,
                '“' => 0x93, '”' => 0x94, '•' => 0x95, '–' => 0x96, '—' => 0x97, '™' => 0x99,
                _ => b'?',
            },
        })
        .collect()
}

fn text_width(bytes: &[u8]) -> f32 {
    bytes
        .iter()
        .map(|&b| match b {
            32..=126 => HELV[(b - 32) as usize],
            0xdf => 611,                // ß
            0xc0..=0xde => 667,         // Großbuchstaben mit Akzent
            0xe0..=0xff => 556,         // Kleinbuchstaben mit Akzent
            _ => 556,
        } as f32)
        .sum()
}

/// Unsichtbarer Text (Darstellungsmodus 3) über dem Bild.
fn text_layer(page: &PdfPage, x: f32, y: f32, dw: f32, dh: f32) -> String {
    use std::fmt::Write as _;
    let (iw, ih) = page.image.dimensions();
    let (sx, sy) = (dw / iw as f32, dh / ih as f32);
    let mut out = String::from("BT 3 Tr\n");
    for line in &page.text {
        let fs = line.height * sy;
        if fs < 1.0 {
            continue;
        }
        // Grundlinie etwas über der Zeilenunterkante (Unterlängen)
        let base = y + dh - (line.top + line.height) * sy + fs * 0.2;
        for word in &line.words {
            let bytes = winansi(&word.text);
            let natural = text_width(&bytes) * fs / 1000.0;
            if natural <= 0.0 {
                continue;
            }
            let tz = (100.0 * word.width * sx / natural).clamp(10.0, 1000.0);
            let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
            let _ = writeln!(
                out,
                "/F1 {fs:.2} Tf {tz:.1} Tz 1 0 0 1 {:.2} {base:.2} Tm <{hex}20> Tj",
                x + word.left * sx
            );
        }
    }
    out.push_str("ET");
    out
}

fn deflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::new(6));
    enc.write_all(data)?;
    Ok(enc.finish()?)
}

/// Schreibt `count` Seiten; `get(i)` liefert Seite i erst bei Bedarf, damit nie
/// mehr als ein Vollbild gleichzeitig im Speicher liegt.
pub fn write_pdf(
    count: usize,
    mut get: impl FnMut(usize) -> Result<PdfPage>,
    out: impl Write,
) -> Result<()> {
    let mut w = Counting { inner: out, pos: 0 };
    // Objektnummern: 1 Katalog, 2 Seitenbaum, 3 Schrift, danach je Seite:
    // Seite, Inhalt, Bild
    let total_objs = 3 + count * 3;
    let mut offsets = vec![0usize; total_objs];
    let page_obj = |i: usize| 4 + i * 3;

    fn obj<W: Write>(w: &mut Counting<W>, offsets: &mut [usize], id: usize, head: &[u8], stream: Option<&[u8]>) -> Result<()> {
        offsets[id - 1] = w.pos;
        w.write_all(format!("{id} 0 obj\n").as_bytes())?;
        w.write_all(head)?;
        if let Some(data) = stream {
            w.write_all(b"\nstream\n")?;
            w.write_all(data)?;
            w.write_all(b"\nendstream")?;
        }
        w.write_all(b"\nendobj\n")?;
        Ok(())
    }

    w.write_all(b"%PDF-1.5\n%\xe2\xe3\xcf\xd3\n")?;
    obj(&mut w, &mut offsets, 1, b"<< /Type /Catalog /Pages 2 0 R >>", None)?;
    let kids: Vec<String> = (0..count).map(|i| format!("{} 0 R", page_obj(i))).collect();
    let pages_head = format!("<< /Type /Pages /Kids [{}] /Count {count} >>", kids.join(" "));
    obj(&mut w, &mut offsets, 2, pages_head.as_bytes(), None)?;
    obj(
        &mut w,
        &mut offsets,
        3,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        None,
    )?;

    for i in 0..count {
        let page = get(i)?;
        let (pid, cid, iid) = (page_obj(i), page_obj(i) + 1, page_obj(i) + 2);
        let (pw, ph, x, y, dw, dh) = layout(&page);
        let head = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.2} {ph:.2}] \
             /Resources << /XObject << /Im0 {iid} 0 R >> /Font << /F1 3 0 R >> >> /Contents {cid} 0 R >>"
        );
        obj(&mut w, &mut offsets, pid, head.as_bytes(), None)?;
        let mut content = format!("q {dw:.3} 0 0 {dh:.3} {x:.3} {y:.3} cm /Im0 Do Q");
        if !page.text.is_empty() {
            content.push('\n');
            content.push_str(&text_layer(&page, x, y, dw, dh));
        }
        let content = deflate(content.as_bytes())?;
        let head = format!("<< /Length {} /Filter /FlateDecode >>", content.len());
        obj(&mut w, &mut offsets, cid, head.as_bytes(), Some(&content))?;

        let head;
        let data;
        if page.compact && page.color != ColorMode::Bw {
            let (h, d) = encode_compact(&page)?;
            drop(page);
            head = format!("{h} /Length {} >>", d.len());
            data = d;
        } else {
            let (d, space, bpc, colors) = encode_pixels(&page)?;
            let (iw, ih) = page.image.dimensions();
            drop(page);
            head = format!(
                "<< /Type /XObject /Subtype /Image /Width {iw} /Height {ih} /ColorSpace {space} \
                 /BitsPerComponent {bpc} /Filter /FlateDecode \
                 /DecodeParms << /Predictor 12 /Colors {colors} /BitsPerComponent {bpc} /Columns {iw} >> \
                 /Length {} >>",
                d.len()
            );
            data = d;
        }
        obj(&mut w, &mut offsets, iid, head.as_bytes(), Some(&data))?;
    }

    let xref = w.pos;
    w.write_all(format!("xref\n0 {}\n0000000000 65535 f \n", total_objs + 1).as_bytes())?;
    for off in &offsets {
        w.write_all(format!("{off:010} 00000 n \n").as_bytes())?;
    }
    w.write_all(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", total_objs + 1)
            .as_bytes(),
    )?;
    w.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn a4_querformat_bekommt_querformat_seite() {
        let page = PdfPage::new(RgbImage::from_pixel(3508, 2480, Rgb([255, 255, 255])), ColorMode::Bw, 300, Some((210.0, 297.0)));
        let (pw, ph, ..) = layout(&page);
        assert!(pw > ph);
        assert!((pw - 297.0 * MM_TO_PT).abs() < 0.5);
    }

    #[test]
    fn originalgroesse_wird_nicht_vergroessert() {
        // A5 bei 300 dpi auf A4: ausgefüllt 141 %, sonst 100 %
        let img = RgbImage::from_pixel(1748, 2480, Rgb([255, 255, 255]));
        let mut page = PdfPage::new(img, ColorMode::Gray, 300, Some((210.0, 297.0)));
        let (.., dw, _) = layout(&page);
        assert!((dw - 210.0 * MM_TO_PT).abs() < 3.0);
        page.fill = false;
        let (.., dw, _) = layout(&page);
        assert!((dw - 148.0 * MM_TO_PT).abs() < 1.0);
    }

    #[test]
    fn umlaute_in_winansi() {
        assert_eq!(winansi("Größe €"), vec![b'G', b'r', 0xf6, 0xdf, b'e', b' ', 0x80]);
    }

    #[test]
    fn pdf_ist_wohlgeformt() {
        let pages = vec![
            PdfPage::new(RgbImage::from_pixel(50, 70, Rgb([10, 200, 30])), ColorMode::Color, 100, None),
            PdfPage { compact: true, ..PdfPage::new(RgbImage::from_pixel(50, 70, Rgb([90, 90, 90])), ColorMode::Gray, 100, Some((210.0, 297.0))) },
        ];
        let mut out = Vec::new();
        let mut it = pages.into_iter();
        write_pdf(2, |_| Ok(it.next().unwrap()), &mut out).unwrap();
        let text = String::from_utf8_lossy(&out);
        assert!(text.starts_with("%PDF-1.5"));
        assert!(text.contains("/Count 2"));
        assert!(text.trim_end().ends_with("%%EOF"));
    }
}
