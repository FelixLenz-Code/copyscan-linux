//! Minimaler, verlustfreier Bild-zu-PDF-Schreiber (Ersatz für img2pdf).
//!
//! Jede Seite ist ein Bild, Flate-komprimiert mit PNG-Prädiktor. Graustufen-
//! und S/W-Seiten werden als 8- bzw. 1-Bit-Graubild abgelegt; das macht
//! gescannte Textseiten um ein Vielfaches kleiner als RGB.

use std::io::Write;

use anyhow::Result;
use flate2::{write::ZlibEncoder, Compression};
use image::RgbImage;

use crate::imaging::ColorMode;

const MM_TO_PT: f32 = 72.0 / 25.4;

pub struct PdfPage {
    pub image: RgbImage,
    pub color: ColorMode,
    pub dpi: u32,
    /// feste Seitengröße in mm (Hochformat) oder None = natürliche Größe
    pub paper_mm: Option<(f32, f32)>,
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
            let s = (pw / img_w).min(ph / img_h);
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

/// Schreibt `count` Seiten; `get(i)` liefert Seite i erst bei Bedarf, damit nie
/// mehr als ein Vollbild gleichzeitig im Speicher liegt.
pub fn write_pdf(
    count: usize,
    mut get: impl FnMut(usize) -> Result<PdfPage>,
    out: impl Write,
) -> Result<()> {
    let mut w = Counting { inner: out, pos: 0 };
    // Objektnummern: 1 Katalog, 2 Seitenbaum, danach je Seite: Seite, Inhalt, Bild
    let total_objs = 2 + count * 3;
    let mut offsets = vec![0usize; total_objs];
    let page_obj = |i: usize| 3 + i * 3;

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

    for i in 0..count {
        let page = get(i)?;
        let (pid, cid, iid) = (page_obj(i), page_obj(i) + 1, page_obj(i) + 2);
        let (pw, ph, x, y, dw, dh) = layout(&page);
        let head = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.2} {ph:.2}] \
             /Resources << /XObject << /Im0 {iid} 0 R >> >> /Contents {cid} 0 R >>"
        );
        obj(&mut w, &mut offsets, pid, head.as_bytes(), None)?;
        let content = format!("q {dw:.3} 0 0 {dh:.3} {x:.3} {y:.3} cm /Im0 Do Q");
        let head = format!("<< /Length {} >>", content.len());
        obj(&mut w, &mut offsets, cid, head.as_bytes(), Some(content.as_bytes()))?;
        let (data, space, bpc, colors) = encode_pixels(&page)?;
        let (iw, ih) = page.image.dimensions();
        drop(page);
        let head = format!(
            "<< /Type /XObject /Subtype /Image /Width {iw} /Height {ih} /ColorSpace {space} \
             /BitsPerComponent {bpc} /Filter /FlateDecode \
             /DecodeParms << /Predictor 12 /Colors {colors} /BitsPerComponent {bpc} /Columns {iw} >> \
             /Length {} >>",
            data.len()
        );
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
        let page = PdfPage {
            image: RgbImage::from_pixel(3508, 2480, Rgb([255, 255, 255])),
            color: ColorMode::Bw,
            dpi: 300,
            paper_mm: Some((210.0, 297.0)),
        };
        let (pw, ph, ..) = layout(&page);
        assert!(pw > ph);
        assert!((pw - 297.0 * MM_TO_PT).abs() < 0.5);
    }

    #[test]
    fn pdf_ist_wohlgeformt() {
        let pages = vec![
            PdfPage { image: RgbImage::from_pixel(50, 70, Rgb([10, 200, 30])), color: ColorMode::Color, dpi: 100, paper_mm: None },
            PdfPage { image: RgbImage::from_pixel(50, 70, Rgb([90, 90, 90])), color: ColorMode::Gray, dpi: 100, paper_mm: Some((210.0, 297.0)) },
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
