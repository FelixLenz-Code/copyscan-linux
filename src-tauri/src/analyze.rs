//! Seitenanalyse: Vorlage auf dem Glas finden, leere Seiten erkennen,
//! Ausweiskopie zusammensetzen.

use image::{imageops, Rgb, RgbImage};

use crate::imaging::{luma, thumbnail};

/// Helligkeit des Hintergrunds (Deckel bzw. Papier): 90. Perzentil der Luma.
fn background_level(img: &RgbImage) -> u8 {
    let mut hist = [0u64; 256];
    for p in img.pixels() {
        hist[luma(p) as usize] += 1;
    }
    let total: u64 = hist.iter().sum();
    let mut acc = 0;
    for (v, n) in hist.iter().enumerate() {
        acc += n;
        if acc as f64 >= total as f64 * 0.9 {
            return v as u8;
        }
    }
    255
}

/// Pixel gehört zur Vorlage: deutlich dunkler als der Hintergrund oder farbig.
#[inline]
fn is_content(p: &Rgb<u8>, thr: u8) -> bool {
    let [r, g, b] = p.0;
    let sat = r.max(g).max(b) - r.min(g).min(b);
    luma(p) < thr || sat > 45
}

/// Bereich mit Inhalt als Anteile (l, t, r, b), erweitert um `pad` Pixel.
/// Ein schmaler Rand bleibt unberücksichtigt (Deckelkante, Schatten am
/// Glasrand). `None`, wenn nichts zu finden ist.
pub fn content_bounds(img: &RgbImage, pad: f32) -> Option<[f32; 4]> {
    let (w, h) = img.dimensions();
    if w < 16 || h < 16 {
        return None;
    }
    let thr = (background_level(img) as f32 * 0.82) as u8;
    let mx = (w as f32 * 0.012).ceil() as u32;
    let my = (h as f32 * 0.012).ceil() as u32;
    let mut rows = vec![0u32; h as usize];
    let mut cols = vec![0u32; w as usize];
    for y in my..h - my {
        for x in mx..w - mx {
            if is_content(img.get_pixel(x, y), thr) {
                rows[y as usize] += 1;
                cols[x as usize] += 1;
            }
        }
    }
    // Staub und einzelne Pixel ignorieren: eine Zeile zählt erst ab ein paar
    // Treffern.
    let row_min = ((w as f32 * 0.004) as u32).max(2);
    let col_min = ((h as f32 * 0.004) as u32).max(2);
    let t = rows.iter().position(|&n| n >= row_min)?;
    let b = rows.iter().rposition(|&n| n >= row_min)?;
    let l = cols.iter().position(|&n| n >= col_min)?;
    let r = cols.iter().rposition(|&n| n >= col_min)?;
    if r <= l || b <= t {
        return None;
    }
    let f = |v: f32, n: u32| (v / n as f32).clamp(0.0, 1.0);
    Some([
        f(l as f32 - pad, w),
        f(t as f32 - pad, h),
        f(r as f32 + 1.0 + pad, w),
        f(b as f32 + 1.0 + pad, h),
    ])
}

/// Je Spalte (bzw. je Zeile bei `rows`): wie viele Pixel auf einer Kante
/// liegen – dünne dunkle Linie (Schatten der Blattkante) oder Helligkeits-
/// sprung (Papier heller als der Deckel) – und deren mittlere Helligkeit.
fn edge_profile(gray: &image::GrayImage, rows: bool) -> Vec<(u32, f32)> {
    let (w, h) = gray.dimensions();
    let (n, len) = if rows { (h, w) } else { (w, h) };
    let at = |i: u32, j: u32| -> i32 {
        if rows { gray.get_pixel(j, i)[0] as i32 } else { gray.get_pixel(i, j)[0] as i32 }
    };
    (0..n)
        .map(|i| {
            if i < 3 || i + 3 >= n {
                return (0, 0.0);
            }
            let (mut count, mut sum) = (0u32, 0u64);
            for j in 0..len {
                let (a, c, b) = (at(i - 3, j), at(i, j), at(i + 3, j));
                if (c + 10 < a && c + 10 < b) || (a - b).abs() >= 10 {
                    count += 1;
                    sum += c.min(a).min(b) as u64;
                }
            }
            (count, if count > 0 { sum as f32 / count as f32 } else { 0.0 })
        })
        .collect()
}

/// Inhalt (dunkel oder farbig) je Spalte bzw. Zeile.
fn content_profile(img: &RgbImage, rows: bool) -> Vec<u32> {
    let (w, h) = img.dimensions();
    let thr = (background_level(img) as f32 * 0.82) as u8;
    let mut out = vec![0u32; if rows { h } else { w } as usize];
    for (x, y, p) in img.enumerate_pixels() {
        if is_content(p, thr) {
            out[if rows { y } else { x } as usize] += 1;
        }
    }
    out
}

/// Format „Auto“: Blattkanten innerhalb der Glasfläche finden. Geschnitten
/// wird nur an einer echten Blattkante: einer langen, grauen (nicht
/// schwarz gedruckten) Linie, hinter der nichts mehr kommt. Ein Brief auf A4
/// bleibt so unangetastet. Anteile (l, t, r, b).
pub fn auto_crop(img: &RgbImage, pad: f32) -> Option<[f32; 4]> {
    let gray = crate::imaging::to_gray(img);
    let (w, h) = gray.dimensions();
    if w < 32 || h < 32 {
        return None;
    }
    // Rand des Glases (Deckelkante) auslassen
    let (mx, my) = ((w as f32 * 0.012) as usize + 3, (h as f32 * 0.012) as usize + 3);
    let find = |rows: bool| -> (Option<usize>, Option<usize>) {
        let edges = edge_profile(&gray, rows);
        let content = content_profile(img, rows);
        let (n, len, m) = if rows { (h as usize, w, my) } else { (w as usize, h, mx) };
        let need = (len as f32 * 0.25) as u32;
        let dust = (len as f32 * 0.004) as u32 + 2;
        let is_edge = |i: usize| edges[i].0 >= need && edges[i].1 > 90.0;
        // hinter der Kante (mit 6 px Abstand) kein Inhalt mehr
        let empty = |r: std::ops::Range<usize>| content[r.start.min(n)..r.end.min(n)].iter().all(|&c| c < dust);
        let lo = (m..n / 2).filter(|&i| is_edge(i) && empty(m..i.saturating_sub(6))).max_by_key(|&i| edges[i].0);
        let hi = (n / 2..n - m).filter(|&i| is_edge(i) && empty(i + 6..n - m)).max_by_key(|&i| edges[i].0);
        (lo, hi)
    };
    let (left, right) = find(false);
    let (top, bottom) = find(true);
    if left.is_none() && right.is_none() && top.is_none() && bottom.is_none() {
        return None;
    }
    let fx = |v: f32| (v / w as f32).clamp(0.0, 1.0);
    let fy = |v: f32| (v / h as f32).clamp(0.0, 1.0);
    let crop = [
        left.map(|x| fx(x as f32 - pad)).unwrap_or(0.0),
        top.map(|y| fy(y as f32 - pad)).unwrap_or(0.0),
        right.map(|x| fx(x as f32 + 1.0 + pad)).unwrap_or(1.0),
        bottom.map(|y| fy(y as f32 + 1.0 + pad)).unwrap_or(1.0),
    ];
    let area = (crop[2] - crop[0]) * (crop[3] - crop[1]);
    (area < 0.95).then_some(crop)
}

/// Leere Seite: so gut wie keine dunklen Pixel (Rand ausgenommen – dort
/// sitzen Einzugsschatten und Lochungen).
pub fn is_blank(img: &RgbImage) -> bool {
    let (w, h) = img.dimensions();
    let thr = (background_level(img) as f32 * 0.6).min(150.0) as u8;
    let (mx, my) = (w / 25, h / 25);
    let mut dark = 0u64;
    let mut total = 0u64;
    for y in my..h.saturating_sub(my) {
        for x in mx..w.saturating_sub(mx) {
            total += 1;
            if luma(img.get_pixel(x, y)) < thr {
                dark += 1;
            }
        }
    }
    total > 0 && (dark as f64) < total as f64 * 0.0005
}

/// Karte im Scan finden (auf dem verkleinerten Bild, schnell) und
/// ausschneiden. Ohne Fund bleibt der Scan, wie er ist.
pub fn cut_card(scan: &RgbImage, dpi: u32) -> RgbImage {
    let small = thumbnail(scan, 800);
    let pad = dpi as f32 * small.width() as f32 / scan.width() as f32 * 1.0 / 25.4;
    match content_bounds(&small, pad) {
        Some(c) => crate::imaging::crop(scan.clone(), c),
        None => scan.clone(),
    }
}

/// Vorder- und Rückseite untereinander auf eine A4-Seite, in Originalgröße.
pub fn compose_card(front: &RgbImage, back: &RgbImage, dpi: u32) -> RgbImage {
    let mm = |v: f32| (v / 25.4 * dpi as f32).round() as u32;
    let (pw, ph) = (mm(210.0), mm(297.0));
    let mut page = RgbImage::from_pixel(pw, ph, Rgb([255, 255, 255]));
    let mut y = mm(25.0);
    for card in [front, back] {
        let card = if card.width() > pw || card.height() > ph / 2 {
            // passt nicht (keine Karte erkannt): auf halbe Seite verkleinern
            let s = (pw as f32 / card.width() as f32).min((ph / 2 - mm(30.0)) as f32 / card.height() as f32);
            imageops::resize(card, (card.width() as f32 * s) as u32, (card.height() as f32 * s) as u32, imageops::FilterType::Triangle)
        } else {
            card.clone()
        };
        let x = (pw - card.width()) / 2;
        imageops::replace(&mut page, &card, x as i64, y as i64);
        y += card.height() + mm(15.0);
    }
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glass_with_sheet() -> RgbImage {
        // Deckel hellgrau, darauf ein Blatt mit Schatten und Text
        let mut img = RgbImage::from_pixel(800, 1100, Rgb([238, 238, 236]));
        for y in 0..550 {
            for x in 0..400 {
                img.put_pixel(x, y, Rgb([250, 250, 250]));
            }
        }
        for y in 0..552 {
            img.put_pixel(400, y, Rgb([150, 150, 150]));
            img.put_pixel(401, y, Rgb([170, 170, 170]));
        }
        for x in 0..402 {
            img.put_pixel(x, 550, Rgb([150, 150, 150]));
        }
        for line in 0..10 {
            for y in 60 + line * 40..70 + line * 40 {
                for x in 40..360 {
                    img.put_pixel(x, y, Rgb([30, 30, 30]));
                }
            }
        }
        img
    }

    #[test]
    fn findet_vorlage_auf_dem_glas() {
        let c = auto_crop(&glass_with_sheet(), 4.0).expect("Vorlage erkannt");
        assert!(c[2] > 0.49 && c[2] < 0.52, "rechts {c:?}");
        assert!(c[3] > 0.49 && c[3] < 0.52, "unten {c:?}");
    }

    #[test]
    fn volle_seite_wird_nicht_beschnitten() {
        let mut img = RgbImage::from_pixel(400, 560, Rgb([250, 250, 250]));
        for y in [20, 530] {
            for x in 20..380 {
                img.put_pixel(x, y, Rgb([20, 20, 20]));
                img.put_pixel(x, y + 1, Rgb([20, 20, 20]));
            }
        }
        assert!(auto_crop(&img, 4.0).is_none());
    }

    #[test]
    fn leere_seite() {
        let mut img = RgbImage::from_pixel(400, 560, Rgb([255, 255, 255]));
        img.put_pixel(200, 200, Rgb([0, 0, 0])); // Staubkorn
        assert!(is_blank(&img));
        for x in 50..350 {
            for y in 100..110 {
                img.put_pixel(x, y, Rgb([0, 0, 0]));
            }
        }
        assert!(!is_blank(&img));
    }

    #[test]
    fn ausweis_auf_a4() {
        let mut scan = RgbImage::from_pixel(1417, 1063, Rgb([240, 240, 240])); // 120×90 mm @300
        for y in 30..30 + 638 {
            for x in 40..40 + 1011 {
                scan.put_pixel(x, y, Rgb([120, 160, 200]));
            }
        }
        let card = cut_card(&scan, 300);
        assert!((card.width() as i32 - 1011).abs() < 30, "{}", card.width());
        let page = compose_card(&card, &card, 300);
        assert_eq!(page.dimensions(), (2480, 3508));
    }
}
