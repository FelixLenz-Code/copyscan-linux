//! Texterkennung und Ausrichtung über Tesseract (CLI, offline).
//!
//! Tesseract ist optional: Fehlt es, bleiben PDFs reine Bild-PDFs und Seiten
//! werden nicht automatisch gedreht.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use anyhow::{bail, Result};
use image::GrayImage;
use serde::Serialize;

/// Ein Wort mit Pixelbox im Ausgabebild.
#[derive(Clone, Debug)]
pub struct Word {
    pub left: f32,
    pub width: f32,
    pub text: String,
}

/// Eine Textzeile: Oberkante und Höhe in Pixeln, Wörter von links nach rechts.
#[derive(Clone, Debug)]
pub struct Line {
    pub top: f32,
    pub height: f32,
    pub words: Vec<Word>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Features {
    /// Texterkennung möglich
    pub ocr: bool,
    /// Sprachen der Texterkennung, z. B. "deu+eng"
    pub ocr_lang: Option<String>,
    /// Deutsch fehlt: Hinweis auf tesseract-ocr-deu
    pub german_missing: bool,
    /// Seiten automatisch drehen möglich (osd)
    pub orient: bool,
}

fn langs() -> &'static Vec<String> {
    static LANGS: OnceLock<Vec<String>> = OnceLock::new();
    LANGS.get_or_init(|| {
        Command::new("tesseract")
            .arg("--list-langs")
            .stderr(Stdio::null())
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .skip(1) // „List of available languages …“
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    })
}

pub fn features() -> Features {
    let l = langs();
    let has = |x: &str| l.iter().any(|v| v == x);
    let ocr_lang = match (has("deu"), has("eng")) {
        (true, true) => Some("deu+eng".to_string()),
        (true, false) => Some("deu".into()),
        (false, true) => Some("eng".into()),
        _ => l.iter().find(|v| *v != "osd").cloned(),
    };
    Features { ocr: ocr_lang.is_some(), german_missing: !has("deu"), orient: has("osd"), ocr_lang }
}

fn temp_file(dir: &Path, ext: &str) -> std::path::PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    dir.join(format!("ocr_{}.{ext}", N.fetch_add(1, Ordering::SeqCst)))
}

fn tesseract(img: &GrayImage, dpi: u32, tmp: &Path, args: &[&str]) -> Result<String> {
    // PGM: ohne Kompression, schnell geschrieben und gelesen
    let path = temp_file(tmp, "pgm");
    img.save(&path)?;
    let out = Command::new("tesseract")
        .arg(&path)
        .arg("stdout")
        .args(["--dpi", &dpi.to_string()])
        .args(args)
        // mehrere Seiten laufen parallel – je Prozess ein Thread
        .env("OMP_THREAD_LIMIT", "1")
        .stdin(Stdio::null())
        .output();
    let _ = std::fs::remove_file(&path);
    let out = out?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Nötige Drehung im Uhrzeigersinn (90/180/270), wenn sich Tesseract sicher
/// ist. Seiten ohne Text liefern `None`.
pub fn orientation(img: &GrayImage, dpi: u32, tmp: &Path) -> Option<u32> {
    let out = tesseract(img, dpi, tmp, &["--psm", "0", "-l", "osd"]).ok()?;
    let rotate: u32 = field(&out, "Rotate:")?.parse().ok()?;
    let conf: f32 = field(&out, "Orientation confidence:")?.parse().ok()?;
    (rotate % 360 != 0 && conf >= 2.0).then_some(rotate % 360)
}

fn field<'a>(out: &'a str, key: &str) -> Option<&'a str> {
    out.lines().find_map(|l| l.trim().strip_prefix(key)).map(str::trim)
}

/// Text mit Positionen erkennen.
pub fn recognize(img: &GrayImage, dpi: u32, lang: &str, tmp: &Path) -> Result<Vec<Line>> {
    let tsv = tesseract(img, dpi, tmp, &["-l", lang, "tsv"])?;
    Ok(parse_tsv(&tsv))
}

/// TSV: level page block par line word left top width height conf text
fn parse_tsv(tsv: &str) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    let mut key = (0, 0, 0);
    for row in tsv.lines().skip(1) {
        let c: Vec<&str> = row.split('\t').collect();
        if c.len() < 12 {
            continue;
        }
        let num = |i: usize| c[i].parse::<f32>().unwrap_or(0.0);
        match c[0] {
            "4" => {
                key = (num(2) as u32, num(3) as u32, num(4) as u32);
                lines.push(Line { top: num(7), height: num(9), words: Vec::new() });
            }
            "5" => {
                let text = c[11].trim();
                let k = (num(2) as u32, num(3) as u32, num(4) as u32);
                if text.is_empty() || num(10) < 0.0 || k != key {
                    continue;
                }
                if let Some(line) = lines.last_mut() {
                    line.words.push(Word { left: num(6), width: num(8), text: text.to_string() });
                }
            }
            _ => {}
        }
    }
    lines.retain(|l| !l.words.is_empty() && l.height > 0.0);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tsv_lesen() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                   1\t1\t0\t0\t0\t0\t0\t0\t100\t100\t-1\t\n\
                   4\t1\t1\t1\t1\t0\t10\t20\t300\t30\t-1\t\n\
                   5\t1\t1\t1\t1\t1\t10\t22\t80\t26\t95.1\tHallo\n\
                   5\t1\t1\t1\t1\t2\t100\t22\t90\t26\t91.0\tWelt\n";
        let l = parse_tsv(tsv);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].words.len(), 2);
        assert_eq!(l[0].words[1].text, "Welt");
        assert_eq!(l[0].top, 20.0);
    }
}
