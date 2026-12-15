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
    /// Seiten pro Blatt (1 oder 2)
    pub nup: u32,
    /// beidseitig an der langen Kante
    pub duplex: bool,
}

/// Kann der Drucker beidseitig drucken? (PPD-Option Duplex bzw. IPP sides)
pub fn supports_duplex(printer: &str) -> bool {
    Command::new("lpoptions")
        .args(["-p", printer, "-l"])
        .env("LC_ALL", "C")
        .output()
        .map(|o| parse_duplex(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(false)
}

fn parse_duplex(out: &str) -> bool {
    out.lines().any(|l| {
        let (name, values) = l.split_once(':').unwrap_or(("", ""));
        let name = name.to_lowercase();
        (name.starts_with("duplex") || name.starts_with("sides"))
            && values.split_whitespace().any(|v| {
                let v = v.trim_start_matches('*').to_lowercase();
                v.contains("notumble") || v.contains("tumble") || v.contains("two-sided")
            })
    })
}

pub fn print_pdf(pdf: &Path, job: &PrintJob) -> Result<()> {
    let mut cmd = Command::new("lp");
    cmd.env("LC_ALL", "C")
        .args(["-d", job.printer, "-n", &job.copies.max(1).to_string()])
        // fit-to-page: die Seite füllt das Blatt statt verkleinert zu drucken
        .args(["-o", "fit-to-page"])
        .args(["-o", &format!("print-quality={}", job.quality)]);
    if job.nup > 1 {
        cmd.args(["-o", &format!("number-up={}", job.nup)]);
    }
    if job.duplex {
        cmd.args(["-o", "sides=two-sided-long-edge"]);
    }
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

#[cfg(test)]
mod tests {
    #[test]
    fn duplex_erkennen() {
        assert!(super::parse_duplex("Duplex/Duplex: DuplexTumble DuplexNoTumble *None\n"));
        assert!(!super::parse_duplex("Duplex/Duplex: *None\nPageSize/Media Size: A4\n"));
    }
}
