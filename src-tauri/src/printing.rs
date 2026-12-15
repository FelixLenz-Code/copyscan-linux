//! Drucken über CUPS (`lpstat`, `lp`).

use std::path::Path;
use std::process::Command;

use anyhow::{bail, Result};
use regex::Regex;
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Printers {
    pub printers: Vec<String>,
    /// CUPS-Standarddrucker, falls gesetzt
    pub system_default: Option<String>,
}

fn lpstat(arg: &str) -> String {
    Command::new("lpstat")
        .arg(arg)
        // englische Ausgabe erzwingen, damit das Parsen sprachunabhängig ist
        .env("LC_ALL", "C")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

pub fn list_printers() -> Printers {
    let re = Regex::new(r"(?m)^printer\s+(\S+)").unwrap();
    let out = lpstat("-p");
    let printers = re.captures_iter(&out).map(|c| c[1].to_string()).collect();
    let def = Regex::new(r"system default destination:\s*(\S+)")
        .unwrap()
        .captures(&lpstat("-d"))
        .map(|c| c[1].to_string());
    Printers { printers, system_default: def }
}

pub struct PrintJob<'a> {
    pub printer: &'a str,
    pub copies: u32,
    /// CUPS-Medienname (A4, A5, Letter), wenn alle Seiten dasselbe Format haben
    pub media: Option<&'a str>,
    /// IPP print-quality: 3 Entwurf, 4 Normal, 5 Hoch
    pub quality: u8,
}

pub fn print_pdf(pdf: &Path, job: &PrintJob) -> Result<()> {
    let mut cmd = Command::new("lp");
    cmd.env("LC_ALL", "C")
        .args(["-d", job.printer, "-n", &job.copies.max(1).to_string()])
        // fit-to-page: die Seite füllt das Blatt statt verkleinert zu drucken
        .args(["-o", "fit-to-page"])
        .args(["-o", &format!("print-quality={}", job.quality)]);
    if let Some(m) = job.media {
        cmd.args(["-o", &format!("media={m}")]);
    }
    cmd.arg(pdf);
    let out = cmd.output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!("{}", if err.is_empty() { "Der Druckauftrag wurde abgelehnt.".into() } else { err });
    }
    Ok(())
}
