<h1 align="center">CopyScan Linux</h1>

<p align="center">
  <a href="https://github.com/FelixLenz-Code/copyscan-linux/releases/latest"><img alt="Neueste Version" src="https://img.shields.io/github/v/release/FelixLenz-Code/copyscan-linux?style=flat-square&color=1d6a50&label=Version"></a>
  <a href="https://github.com/FelixLenz-Code/copyscan-linux/actions/workflows/build-appimage.yml"><img alt="Build" src="https://img.shields.io/github/actions/workflow/status/FelixLenz-Code/copyscan-linux/build-appimage.yml?style=flat-square&label=Build"></a>
  <img alt="Linux" src="https://img.shields.io/badge/Linux-SANE%20%2B%20CUPS-3f9a74?style=flat-square&logo=linux&logoColor=white">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-Tauri%202-b7410e?style=flat-square&logo=rust&logoColor=white">
</p>

<p align="center"><strong>Ein Kopierer aus Scanner und Drucker.</strong></p>

<p align="center">
  <img src="docs/screenshots/start-light.png" width="820" alt="Startseite von CopyScan">
</p>

<p align="center">
  <a href="https://github.com/FelixLenz-Code/copyscan-linux/releases/latest">Herunterladen</a> ·
  <a href="#installieren">Installieren</a> ·
  <a href="#entwickeln">Aus dem Quellcode bauen</a>
</p>

CopyScan macht aus einem beliebigen SANE-Scanner und einem CUPS-Drucker einen
Kopierer: Vorlage auflegen, Enter drücken, die Kopie kommt aus dem Drucker.
Wer mehr braucht, scannt mehrere Seiten, bereitet sie auf und speichert sie
als durchsuchbares PDF. Alles läuft offline auf dem eigenen Rechner.

## Kopieren

| | |
| --- | --- |
| **Kopieren mit einer Taste**<br>Enter scannt und druckt sofort. Exemplare stellst du direkt auf der Kachel ein, Einzug-Scanner kopieren alle Blätter. | <img src="docs/screenshots/start-dark.png" width="300" alt="Startseite, dunkel"> |
| **Ausweiskopie**<br>Vorder- und Rückseite nacheinander scannen. CopyScan schneidet die Karte aus und setzt beide Seiten in Originalgröße untereinander auf ein Blatt. | <img src="docs/screenshots/ausweis.png" width="300" alt="Ausweiskopie"> |
| **Vergrößern, 2 auf 1, beidseitig**<br>100 % oder Blatt füllen (etwa A5 auf A4), zwei Seiten pro Blatt und Duplex, wenn der Drucker es kann. | |
| **Tasten am Scanner**<br>Die Tasten am Gerät starten Kopie, Scan oder PDF, zum Beispiel beim Canon CanoScan 8800F. Unter Einstellungen › Tasten am Scanner drückst du jede Taste, siehst, welche es ist, und legst ihre Funktion fest – je Scanner. Auf Wunsch öffnet eine Taste die App auch, wenn sie geschlossen ist. | |

## Scannen und PDF

| | |
| --- | --- |
| **Seiten prüfen und aufbereiten**<br>Drehen, Zuschneiden, gerade ausrichten. „Dokument aufbereiten“ gleicht die Ausleuchtung aus, macht das Papier weiß und die Schrift schwarz. Alles lässt sich rückgängig machen. | <img src="docs/screenshots/editor-light.png" width="300" alt="Seiten bearbeiten"> |
| **Durchsuchbare PDFs**<br>Texterkennung mit Tesseract, offline: Text lässt sich im PDF suchen und kopieren. Wahlweise volle Qualität oder kompakt für E-Mails, bei einem Farbscan etwa 140 KB statt 1,8 MB je Seite. | <img src="docs/screenshots/pdf.png" width="300" alt="PDF speichern"> |
| **Denkt mit**<br>Seiten werden nach der Textrichtung gedreht, leere Rückseiten aus dem Einzug fallen weg. Das Format „Auto“ erkennt ein kleineres Blatt auf dem Glas und schneidet es zu. | <img src="docs/screenshots/editor-dark.png" width="300" alt="Editor, dunkel"> |

Hell und dunkel folgen dem System. Die Scannersuche fragt alle SANE-Backends
parallel ab: Ein USB-Scanner ist nach etwa einer Sekunde bereit,
Netzwerkgeräte kommen nach und nach dazu.

## Tastenkürzel

| Wo | Taste | Aktion |
| --- | --- | --- |
| Start | `Enter` | Kopieren |
| | `S` | Scannen |
| | `A` | Ausweis kopieren |
| | `↑` `↓` | Exemplare |
| Dokument | `N` | Weitere Seite |
| | `R` / `Umschalt+R` | Drehen |
| | `C` | Zuschneiden |
| | `Strg+Z` / `Strg+Y` | Rückgängig / Wiederholen |
| | `Strg+P` / `Strg+S` | Drucken / PDF speichern |
| | `0` / `1` | Einpassen / Originalgröße |
| überall | `Strg+,` | Einstellungen |

## Installieren

Unter [Releases](../../releases/latest) gibt es ein **AppImage** und ein
**.deb**.

```bash
chmod +x CopyScan-Linux-x86_64.AppImage
./CopyScan-Linux-x86_64.AppImage
```

Auf dem System werden `scanimage` (SANE) und `lp` (CUPS) gebraucht. Für die
Texterkennung und die automatische Drehung kommt Tesseract dazu, mit dem
deutschen Sprachpaket für Umlaute:

```bash
sudo apt install sane-utils cups-client
sudo apt install tesseract-ocr tesseract-ocr-deu   # optional: OCR + Drehen
scanimage -L                                       # listet die Scanner auf
```

### Updates

Das AppImage aktualisiert sich selbst. Beim Start schaut CopyScan still auf
GitHub nach einer neuen Version; in den Einstellungen lässt sich das
abschalten. Gibt es eine, zeigt ein Hinweis oben rechts die Neuerungen. Ein
Klick lädt das Update, prüft die Signatur und startet neu. Manipulierte
Dateien werden abgelehnt. Installationen per .deb zeigen das Update nur an und
verweisen auf die Release-Seite.

## Entwickeln

Voraussetzungen sind Rust (stable) und die WebKitGTK-Entwicklungspakete.

```bash
sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev
cd src-tauri
cargo run              # startet die App (Oberfläche aus ../ui)
cargo test             # Bildverarbeitung, PDF, SANE-Parser, Seitenanalyse
```

| Pfad | Inhalt |
| --- | --- |
| `ui/` | Oberfläche (HTML/CSS/JS, ohne Build-Schritt) |
| `src-tauri/src/imaging.rs` | Bildverarbeitung: Geraderücken, Aufbereiten, Filter |
| `src-tauri/src/analyze.rs` | Blattkanten, leere Seiten, Ausweiskopie |
| `src-tauri/src/ocr.rs` | Tesseract: Texterkennung und Leserichtung |
| `src-tauri/src/page.rs` | Seite mit nicht-destruktiver Bearbeitung und Caches |
| `src-tauri/src/sane.rs` | Scanner und Scannertasten über `scanimage` |
| `src-tauri/src/daemon.rs` | Tasten-Wächter: öffnet die App per Scannertaste |
| `src-tauri/src/printing.rs` | Drucken über `lp` (2 auf 1, Duplex) |
| `src-tauri/src/pdf.rs` | PDF mit Textebene, verlustfrei oder kompakt |
| `src-tauri/src/update.rs` | Updater (GitHub, signierte AppImages) |
| `src-tauri/src/lib.rs` | Tauri-Befehle und Bild-Protokoll `cs://` |

Tests mit echter Hardware und echtem Tesseract sind als `#[ignore]` markiert:

```bash
COPYSCAN_DEVICE=pixma:04A91901 cargo test --release hardware -- --ignored --nocapture
COPYSCAN_OCR_SAMPLE=seite.png  cargo test ocr_live -- --ignored --nocapture
```

<details>
<summary><b>Neue Version veröffentlichen</b></summary>

Die Version in `src-tauri/Cargo.toml` und `src-tauri/tauri.conf.json` anheben
und einen annotierten `v*`-Tag pushen. Die Tag-Nachricht wird zum Release-Text
und erscheint im Update-Dialog:

```bash
git tag -a v2.1.0 -m "Kurze Beschreibung der Neuerungen"
git push origin v2.1.0
```

Der Workflow baut AppImage und .deb, signiert das AppImage, erzeugt
`latest.json` für den Updater und legt das Release an. Dafür braucht das
Repository die Secrets `TAURI_SIGNING_PRIVATE_KEY` und
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD` (aus `tauri signer generate`). **Den
privaten Schlüssel sicher aufbewahren:** Ohne ihn lassen sich installierte
Versionen nicht mehr automatisch aktualisieren. Das AppImage wird mit der
klassischen Runtime gepackt, damit auch AppImageLauncher es registrieren kann.

</details>

---

<p align="center"><sub>Ab Version 2 in Rust mit <a href="https://tauri.app">Tauri</a>. Die frühere Python/Qt-Version liegt in der Git-Historie (bis <code>v1.8.0</code>).</sub></p>
