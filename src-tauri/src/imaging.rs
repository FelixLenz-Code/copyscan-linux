//! Bildverarbeitung für gescannte Dokumente.
//!
//! Portiert die bewährte Pillow-Pipeline der Python-Version 1:1 (gleiche
//! Konstanten, gleiche Reihenfolge), nur parallelisiert mit rayon:
//!
//!   90°-Drehung → Geraderücken (Deskew) → Auto-Weiß → Zuschnitt
//!   → Helligkeit → Kontrast → Farbfilter
//!
//! Die ersten drei Schritte sind teuer und werden von `page.rs` gecacht; der
//! Rest ist billig und läuft bei jeder Reglerbewegung neu.

use image::{imageops, GrayImage, Rgb, RgbImage};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// Farbfilter einer Seite.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorMode {
    Color,
    Gray,
    Bw,
}

/// Luminanz wie Pillows `convert("L")` (ITU-R 601-2, Ganzzahl-Arithmetik).
#[inline]
pub fn luma(p: &Rgb<u8>) -> u8 {
    ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as u8
}

pub fn to_gray(img: &RgbImage) -> GrayImage {
    let (w, h) = img.dimensions();
    let mut out = GrayImage::new(w, h);
    out.par_chunks_mut(w as usize)
        .zip(img.par_chunks(w as usize * 3))
        .for_each(|(dst, src)| {
            for (d, s) in dst.iter_mut().zip(src.chunks_exact(3)) {
                *d = luma(&Rgb([s[0], s[1], s[2]]));
            }
        });
    out
}

/// Mittlere Helligkeit (Luma) eines Bildes.
pub fn mean_luma(img: &RgbImage) -> f32 {
    let sum: u64 = img.pixels().map(|p| luma(p) as u64).sum();
    sum as f32 / (img.width() as u64 * img.height() as u64).max(1) as f32
}

/// Seitenverhältnis-erhaltend verkleinern, sodass die längste Kante `max` ist.
pub fn thumbnail(img: &RgbImage, max: u32) -> RgbImage {
    let (w, h) = img.dimensions();
    if w <= max && h <= max {
        return img.clone();
    }
    let s = max as f32 / w.max(h) as f32;
    let nw = ((w as f32 * s).round() as u32).max(1);
    let nh = ((h as f32 * s).round() as u32).max(1);
    imageops::resize(img, nw, nh, imageops::FilterType::Triangle)
}

/// Drehung um Vielfache von 90° im Uhrzeigersinn.
pub fn rotate_quarter(img: RgbImage, deg: u32) -> RgbImage {
    match deg % 360 {
        90 => imageops::rotate90(&img),
        180 => imageops::rotate180(&img),
        270 => imageops::rotate270(&img),
        _ => img,
    }
}

// ---------------------------------------------------------------------------
//  Schräglage erkennen und ausgleichen
// ---------------------------------------------------------------------------

/// Bilineares Abtasten eines Graubilds; außerhalb gilt `fill`.
#[inline]
fn sample_gray(img: &GrayImage, x: f32, y: f32, fill: f32) -> f32 {
    let (w, h) = img.dimensions();
    if x < -0.5 || y < -0.5 || x > w as f32 - 0.5 || y > h as f32 - 0.5 {
        return fill;
    }
    let x = x.clamp(0.0, (w - 1) as f32);
    let y = y.clamp(0.0, (h - 1) as f32);
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let p = |xx, yy| img.get_pixel(xx, yy)[0] as f32;
    let top = p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx;
    let bot = p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx;
    top * (1.0 - fy) + bot * fy
}

/// Varianz der Zeilenmittelwerte nach Drehung um `angle` Grad (gegen den
/// Uhrzeigersinn, wie Pillow). Maximal, wenn Textzeilen waagerecht liegen:
/// dunkle Zeilen wechseln sich dann sauber mit hellen Zwischenräumen ab.
fn row_variance(img: &GrayImage, angle: f32) -> f64 {
    let (w, h) = img.dimensions();
    let (s, c) = angle.to_radians().sin_cos();
    let cx = w as f32 / 2.0;
    let cy = h as f32 / 2.0;
    let means: Vec<f64> = (0..h)
        .into_par_iter()
        .map(|y| {
            let dy = y as f32 + 0.5 - cy;
            let mut sum = 0.0f64;
            for x in 0..w {
                let dx = x as f32 + 0.5 - cx;
                let sx = dx * c - dy * s + cx - 0.5;
                let sy = dx * s + dy * c + cy - 0.5;
                sum += sample_gray(img, sx, sy, 255.0) as f64;
            }
            sum / w as f64
        })
        .collect();
    let n = means.len().max(1) as f64;
    let mean = means.iter().sum::<f64>() / n;
    means.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n
}

/// Pillows `ImageOps.autocontrast(cutoff=2)` für Graubilder.
fn autocontrast(img: &GrayImage, cutoff: f64) -> GrayImage {
    let mut hist = [0u64; 256];
    for p in img.pixels() {
        hist[p[0] as usize] += 1;
    }
    let total: u64 = hist.iter().sum();
    let cut = (total as f64 * cutoff / 100.0) as u64;
    let mut lo = 0usize;
    let mut acc = 0u64;
    while lo < 255 {
        acc += hist[lo];
        if acc > cut {
            break;
        }
        lo += 1;
    }
    let mut hi = 255usize;
    acc = 0;
    while hi > 0 {
        acc += hist[hi];
        if acc > cut {
            break;
        }
        hi -= 1;
    }
    if hi <= lo {
        return img.clone();
    }
    let scale = 255.0 / (hi - lo) as f32;
    let lut: Vec<u8> = (0..256)
        .map(|v| ((v as f32 - lo as f32) * scale).round().clamp(0.0, 255.0) as u8)
        .collect();
    let mut out = img.clone();
    for p in out.pixels_mut() {
        p[0] = lut[p[0] as usize];
    }
    out
}

/// Erkennt die Schräglage einer Textseite in Grad (0, wenn unsicher).
pub fn detect_skew(img: &RgbImage) -> f32 {
    const LIMIT: f32 = 8.0;
    const STEP: f32 = 0.4;
    let small = thumbnail(img, 700);
    let gray = autocontrast(&to_gray(&small), 2.0);
    let base = row_variance(&gray, 0.0);
    let steps = (2.0 * LIMIT / STEP).round() as i32;
    let (best_angle, best_score) = (0..=steps)
        .map(|i| -LIMIT + i as f32 * STEP)
        .filter(|a| a.abs() >= 1e-6)
        .map(|a| (a, row_variance(&gray, a)))
        .fold((0.0f32, base), |best, cur| if cur.1 > best.1 { cur } else { best });
    // nur anwenden, wenn deutlich besser als ungedreht und nicht winzig
    if best_angle.abs() < 0.3 || best_score < base * 1.05 {
        0.0
    } else {
        best_angle
    }
}

/// Dreht um `angle` Grad gegen den Uhrzeigersinn, vergrößert die Fläche
/// (expand) und füllt die Ecken weiß – wie `Image.rotate(..., expand=True)`.
pub fn rotate_expand(img: &RgbImage, angle: f32) -> RgbImage {
    if angle.abs() < 0.3 {
        return img.clone();
    }
    let (w, h) = img.dimensions();
    let (s, c) = angle.to_radians().sin_cos();
    let nw = (w as f32 * c.abs() + h as f32 * s.abs()).ceil() as u32;
    let nh = (w as f32 * s.abs() + h as f32 * c.abs()).ceil() as u32;
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let (ncx, ncy) = (nw as f32 / 2.0, nh as f32 / 2.0);
    let mut out = RgbImage::from_pixel(nw, nh, Rgb([255, 255, 255]));
    let src = img.as_raw();
    let stride = w as usize * 3;
    out.par_chunks_mut(nw as usize * 3)
        .enumerate()
        .for_each(|(y, row)| {
            let dy = y as f32 + 0.5 - ncy;
            for x in 0..nw as usize {
                let dx = x as f32 + 0.5 - ncx;
                let sx = dx * c - dy * s + cx - 0.5;
                let sy = dx * s + dy * c + cy - 0.5;
                if sx < -0.5 || sy < -0.5 || sx > w as f32 - 0.5 || sy > h as f32 - 0.5 {
                    continue;
                }
                let sx = sx.clamp(0.0, (w - 1) as f32);
                let sy = sy.clamp(0.0, (h - 1) as f32);
                let x0 = sx.floor() as usize;
                let y0 = sy.floor() as usize;
                let x1 = (x0 + 1).min(w as usize - 1);
                let y1 = (y0 + 1).min(h as usize - 1);
                let fx = sx - x0 as f32;
                let fy = sy - y0 as f32;
                for ch in 0..3 {
                    let p = |xx: usize, yy: usize| src[yy * stride + xx * 3 + ch] as f32;
                    let top = p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx;
                    let bot = p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx;
                    row[x * 3 + ch] = (top * (1.0 - fy) + bot * fy).round() as u8;
                }
            }
        });
    out
}

// ---------------------------------------------------------------------------
//  Auto-Weiß: Beleuchtung/Farbstich ausgleichen, Papier weiß, Schrift schwarz
// ---------------------------------------------------------------------------

/// Papier, das mindestens so hell wie WHITE_POINT × lokaler Hintergrund ist,
/// wird reines Weiß. Ohne Weißpunkt landete das Papier bei schwankendem Grau.
const WHITE_POINT: f32 = 0.90;
/// Anteil der dunkelsten Pixel, der reines Schwarz wird …
const BLACK_PERCENTILE: f64 = 0.005;
/// … aber höchstens bis zu diesem Wert: Seiten ohne echtes Schwarz (Bleistift,
/// farbige Grafik) werden nicht künstlich auf Schwarz gezogen.
const BLACK_POINT_MAX: u8 = 110;
/// Mitteltöne nach dem Schwarzpunkt absenken: Schrift wird satter, Weiß bleibt.
const TEXT_GAMMA: f64 = 1.4;
/// Verkleinerungsfaktor der Hintergrundschätzung.
const BG_FACTOR: u32 = 32;

/// Schätzt je Kanal die Papierhelligkeit: stark verkleinern (Blockmittel),
/// Schrift per 3×3-Maximum wegdilatieren, weichzeichnen. Ergebnis in der
/// kleinen Auflösung; `flatten_background` interpoliert es wieder hoch.
fn estimate_background(img: &RgbImage) -> (Vec<[f32; 3]>, u32, u32) {
    let (w, h) = img.dimensions();
    let sw = (w / BG_FACTOR).max(1);
    let sh = (h / BG_FACTOR).max(1);
    // Blockmittel (entspricht Pillows antialiasendem BILINEAR-Verkleinern)
    let small: Vec<[f32; 3]> = (0..sh * sw)
        .into_par_iter()
        .map(|i| {
            let (bx, by) = (i % sw, i / sw);
            let x0 = (bx as u64 * w as u64 / sw as u64) as u32;
            let x1 = (((bx + 1) as u64 * w as u64 / sw as u64) as u32).max(x0 + 1);
            let y0 = (by as u64 * h as u64 / sh as u64) as u32;
            let y1 = (((by + 1) as u64 * h as u64 / sh as u64) as u32).max(y0 + 1);
            let mut acc = [0f64; 3];
            for y in y0..y1.min(h) {
                for x in x0..x1.min(w) {
                    let p = img.get_pixel(x, y);
                    acc[0] += p[0] as f64;
                    acc[1] += p[1] as f64;
                    acc[2] += p[2] as f64;
                }
            }
            let n = ((x1.min(w) - x0) * (y1.min(h) - y0)).max(1) as f64;
            [(acc[0] / n) as f32, (acc[1] / n) as f32, (acc[2] / n) as f32]
        })
        .collect();
    let idx = |x: i64, y: i64| {
        (y.clamp(0, sh as i64 - 1) as u32 * sw + x.clamp(0, sw as i64 - 1) as u32) as usize
    };
    // 3×3-Maximum: dunkle Schrift durch das hellere Papier ringsum ersetzen
    let mut maxed = small.clone();
    for y in 0..sh as i64 {
        for x in 0..sw as i64 {
            let mut m = [0f32; 3];
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let p = small[idx(x + dx, y + dy)];
                    for c in 0..3 {
                        m[c] = m[c].max(p[c]);
                    }
                }
            }
            maxed[idx(x, y)] = m;
        }
    }
    // Gaußscher Weichzeichner (Radius 2) für weiche Beleuchtungsverläufe
    let sigma = 2.0f32;
    let r = 6i64;
    let kernel: Vec<f32> = (-r..=r).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
    let ksum: f32 = kernel.iter().sum();
    let blur_pass = |src: &Vec<[f32; 3]>, horizontal: bool| -> Vec<[f32; 3]> {
        let mut out = src.clone();
        for y in 0..sh as i64 {
            for x in 0..sw as i64 {
                let mut acc = [0f32; 3];
                for (k, wgt) in kernel.iter().enumerate() {
                    let o = k as i64 - r;
                    let p = if horizontal { src[idx(x + o, y)] } else { src[idx(x, y + o)] };
                    for c in 0..3 {
                        acc[c] += p[c] * wgt;
                    }
                }
                out[idx(x, y)] = [acc[0] / ksum, acc[1] / ksum, acc[2] / ksum];
            }
        }
        out
    };
    let blurred = blur_pass(&blur_pass(&maxed, true), false);
    (blurred, sw, sh)
}

/// Teilt jeden Kanal durch seinen eigenen geschätzten Hintergrund: gleicht
/// ungleichmäßige Ausleuchtung aus, entfernt den Farbstich und zieht das
/// Papier auf Weiß – alles in einem Schritt.
pub fn flatten_background(img: &RgbImage) -> RgbImage {
    let (w, h) = img.dimensions();
    let (bg, sw, sh) = estimate_background(img);
    let mut out = RgbImage::new(w, h);
    let src = img.as_raw();
    let fx = sw as f32 / w as f32;
    let fy = sh as f32 / h as f32;
    out.par_chunks_mut(w as usize * 3)
        .enumerate()
        .for_each(|(y, row)| {
            // bilinear hochrechnen (Pixelmitten ausgerichtet)
            let sy = ((y as f32 + 0.5) * fy - 0.5).clamp(0.0, (sh - 1) as f32);
            let y0 = sy.floor() as u32;
            let y1 = (y0 + 1).min(sh - 1);
            let ty = sy - y0 as f32;
            for x in 0..w as usize {
                let sx = ((x as f32 + 0.5) * fx - 0.5).clamp(0.0, (sw - 1) as f32);
                let x0 = sx.floor() as u32;
                let x1 = (x0 + 1).min(sw - 1);
                let tx = sx - x0 as f32;
                let g = |xx: u32, yy: u32| bg[(yy * sw + xx) as usize];
                let (a, b, c, d) = (g(x0, y0), g(x1, y0), g(x0, y1), g(x1, y1));
                for ch in 0..3 {
                    let top = a[ch] * (1.0 - tx) + b[ch] * tx;
                    let bot = c[ch] * (1.0 - tx) + d[ch] * tx;
                    let back = (top * (1.0 - ty) + bot * ty).round();
                    let back = (back * WHITE_POINT).floor().max(1.0);
                    let v = src[y * w as usize * 3 + x * 3 + ch] as f32;
                    row[x * 3 + ch] = (v * 255.0 / (back + 1.0)).min(255.0) as u8;
                }
            }
        });
    out
}

/// Helligkeit, unter der die dunkelsten BLACK_PERCENTILE der Pixel liegen.
fn black_point(img: &RgbImage) -> u8 {
    let mut hist = [0u64; 256];
    for p in img.pixels() {
        hist[luma(p) as usize] += 1;
    }
    let limit = hist.iter().sum::<u64>() as f64 * BLACK_PERCENTILE;
    let mut seen = 0u64;
    for (v, c) in hist.iter().enumerate() {
        seen += c;
        if seen as f64 >= limit {
            return (v as u8).min(BLACK_POINT_MAX);
        }
    }
    0
}

fn apply_lut(img: &mut RgbImage, lut: &[u8; 256]) {
    img.par_chunks_mut(4096).for_each(|chunk| {
        for v in chunk {
            *v = lut[*v as usize];
        }
    });
}

/// Separabler Gauß-Weichzeichner auf einem RGB-Bild.
fn gaussian_blur(img: &RgbImage, sigma: f32) -> RgbImage {
    let r = (sigma * 3.0).ceil() as i64;
    let kernel: Vec<f32> = (-r..=r).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
    let ksum: f32 = kernel.iter().sum();
    let kernel: Vec<f32> = kernel.iter().map(|k| k / ksum).collect();
    let (w, h) = img.dimensions();
    let (wi, hi) = (w as i64, h as i64);
    let stride = w as usize * 3;
    let src = img.as_raw();
    let mut tmp = vec![0u8; src.len()];
    tmp.par_chunks_mut(stride).enumerate().for_each(|(y, row)| {
        let base = y * stride;
        for x in 0..wi {
            for ch in 0..3 {
                let mut acc = 0f32;
                for (k, wgt) in kernel.iter().enumerate() {
                    let xx = (x + k as i64 - r).clamp(0, wi - 1) as usize;
                    acc += src[base + xx * 3 + ch] as f32 * wgt;
                }
                row[x as usize * 3 + ch] = acc.round() as u8;
            }
        }
    });
    let mut out = vec![0u8; src.len()];
    out.par_chunks_mut(stride).enumerate().for_each(|(y, row)| {
        for x in 0..w as usize {
            for ch in 0..3 {
                let mut acc = 0f32;
                for (k, wgt) in kernel.iter().enumerate() {
                    let yy = (y as i64 + k as i64 - r).clamp(0, hi - 1) as usize;
                    acc += tmp[yy * stride + x * 3 + ch] as f32 * wgt;
                }
                row[x * 3 + ch] = acc.round() as u8;
            }
        }
    });
    RgbImage::from_raw(w, h, out).expect("Puffergröße stimmt")
}

/// Pillows `UnsharpMask(radius, percent, threshold)`.
fn unsharp_mask(img: &RgbImage, radius: f32, percent: f32, threshold: i32) -> RgbImage {
    let blurred = gaussian_blur(img, radius);
    let mut out = img.clone();
    out.par_chunks_mut(4096)
        .zip(blurred.par_chunks(4096))
        .for_each(|(o, b)| {
            for (v, bl) in o.iter_mut().zip(b) {
                let diff = *v as i32 - *bl as i32;
                if diff.abs() >= threshold {
                    let nv = *v as f32 + diff as f32 * percent / 100.0;
                    *v = nv.round().clamp(0.0, 255.0) as u8;
                }
            }
        });
    out
}

/// Dokument-Optik: Hintergrund ausgleichen, Papier auf Weiß und Schrift auf
/// Schwarz ziehen, Kanten leicht nachschärfen.
///
/// Der 8800F (wie die meisten Flachbettscanner) liefert Schrift nur als
/// Mittelgrau (~90) auf bläulich-grauem Papier (~235); erst ein echter
/// Schwarzpunkt gibt ihr Druckqualität.
pub fn whiten_document(img: &RgbImage) -> RgbImage {
    let mut out = flatten_background(img);
    let bp = black_point(&out) as f64;
    let span = 255.0 - bp;
    let mut lut = [0u8; 256];
    for (v, slot) in lut.iter_mut().enumerate() {
        let v = v as f64;
        *slot = if v <= bp { 0 } else { (255.0 * ((v - bp) / span).powf(TEXT_GAMMA)).round() as u8 };
    }
    apply_lut(&mut out, &lut);
    // kleiner Radius: scharfe Buchstabenkanten ohne Lichthöfe
    unsharp_mask(&out, 1.0, 60.0, 2)
}

// ---------------------------------------------------------------------------
//  Billige, live veränderbare Schritte
// ---------------------------------------------------------------------------

/// Zuschnitt als Anteile 0..1 (links, oben, rechts, unten).
pub fn crop(img: RgbImage, frac: [f32; 4]) -> RgbImage {
    let (w, h) = img.dimensions();
    let l = (frac[0].clamp(0.0, 1.0) * w as f32) as u32;
    let t = (frac[1].clamp(0.0, 1.0) * h as f32) as u32;
    let r = (frac[2].clamp(0.0, 1.0) * w as f32) as u32;
    let b = (frac[3].clamp(0.0, 1.0) * h as f32) as u32;
    if r <= l || b <= t {
        return img;
    }
    imageops::crop_imm(&img, l, t, r - l, b - t).to_image()
}

/// Helligkeit und Kontrast wie Pillows ImageEnhance, Farbfilter wie
/// `grayscale` bzw. Schwellwert 128 – zusammen in einem Durchlauf.
pub fn adjust(img: &mut RgbImage, brightness: f32, contrast: f32, color: ColorMode) {
    if (brightness - 1.0).abs() > 1e-3 {
        let mut lut = [0u8; 256];
        for (v, slot) in lut.iter_mut().enumerate() {
            *slot = (v as f32 * brightness).round().clamp(0.0, 255.0) as u8;
        }
        apply_lut(img, &lut);
    }
    if (contrast - 1.0).abs() > 1e-3 {
        // Pillow: Mischung mit einer Fläche im mittleren Grauwert des Bildes
        let mut sum = 0u64;
        for p in img.pixels() {
            sum += luma(p) as u64;
        }
        let n = (img.width() as u64 * img.height() as u64).max(1);
        let mean = (sum as f64 / n as f64 + 0.5).floor() as f32;
        let mut lut = [0u8; 256];
        for (v, slot) in lut.iter_mut().enumerate() {
            *slot = (mean + (v as f32 - mean) * contrast).round().clamp(0.0, 255.0) as u8;
        }
        apply_lut(img, &lut);
    }
    match color {
        ColorMode::Color => {}
        ColorMode::Gray | ColorMode::Bw => {
            let bw = color == ColorMode::Bw;
            img.par_chunks_mut(3 * 1024).for_each(|chunk| {
                for p in chunk.chunks_exact_mut(3) {
                    let mut l = luma(&Rgb([p[0], p[1], p[2]]));
                    if bw {
                        l = if l >= 128 { 255 } else { 0 };
                    }
                    p[0] = l;
                    p[1] = l;
                    p[2] = l;
                }
            });
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetische "Textseite": waagerechte dunkle Balken auf grauem Papier.
    fn text_page(angle: f32) -> RgbImage {
        let mut img = RgbImage::from_pixel(600, 800, Rgb([232, 234, 240]));
        for line in 0..20 {
            let y0 = 60 + line * 34;
            for y in y0..y0 + 10 {
                for x in 60..540 {
                    img.put_pixel(x, y, Rgb([90, 90, 95]));
                }
            }
        }
        rotate_expand(&img, angle)
    }

    #[test]
    fn deskew_findet_schraeglage() {
        let skewed = text_page(3.0);
        let a = detect_skew(&skewed);
        assert!((a + 3.0).abs() <= 0.5, "erkannt: {a}");
        assert_eq!(detect_skew(&text_page(0.0)), 0.0);
    }

    #[test]
    fn auto_weiss_macht_papier_weiss_und_schrift_schwarz() {
        let out = whiten_document(&text_page(0.0));
        let paper = out.get_pixel(30, 30);
        let ink = out.get_pixel(300, 65);
        assert!(paper.0.iter().all(|&v| v >= 250), "Papier: {paper:?}");
        assert!(ink.0.iter().all(|&v| v <= 40), "Schrift: {ink:?}");
    }

    #[test]
    fn farbfilter_sw() {
        let mut img = RgbImage::from_pixel(4, 4, Rgb([200, 120, 40]));
        adjust(&mut img, 1.0, 1.0, ColorMode::Bw);
        assert!(img.pixels().all(|p| p.0 == [0, 0, 0] || p.0 == [255, 255, 255]));
    }
}

/// Vergleichslauf auf einem echten Scan:
/// `COPYSCAN_SAMPLE=raw.png cargo test --release sample -- --ignored --nocapture`
#[cfg(test)]
mod sample {
    #[test]
    #[ignore]
    fn sample() {
        let Ok(path) = std::env::var("COPYSCAN_SAMPLE") else { return };
        let img = image::open(&path).unwrap().to_rgb8();
        let t = std::time::Instant::now();
        let a = super::detect_skew(&super::thumbnail(&img, 1600));
        let out = super::whiten_document(&img);
        println!("Schräglage {a:.1}°, Auto-Weiß {:?} für {:?}", t.elapsed(), img.dimensions());
        out.save(format!("{path}.rust.png")).unwrap();
    }
}
