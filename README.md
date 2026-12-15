# CopyScan Linux

Macht aus einem SANE-Scanner und einem CUPS-Drucker einen Kopierer: Mit einem
Klick wird kopiert, also gescannt und gedruckt. Wer mehr braucht, scannt
mehrere Seiten, bereitet sie auf und speichert sie als PDF.

Ab Version 2 ist CopyScan in Rust geschrieben ([Tauri](https://tauri.app)).
Die frühere Python/Qt-Version liegt in der Git-Historie (bis `v1.8.0`).

## Bedienung

**Startseite**

- **Kopieren** (Enter): Scannt die aufgelegte Seite und druckt sie sofort.
  Die Zahl der Exemplare wird direkt auf der Kachel eingestellt (↑/↓). Bei
  Scannern mit Einzug werden alle eingelegten Blätter kopiert.
- **Scannen** (S): Erfasst Seiten und öffnet sie zum Prüfen und Bearbeiten.
- Rechts die Einstellungen, nach Gerät gegliedert: **Scanner** (Gerät,
  Vorlage Glas/Einzug, Format, Farbe, Auflösung) und **Drucker** (Gerät,
  Qualität). Angeboten wird nur, was der Scanner tatsächlich kann; die Auswahl
  bleibt gespeichert.
- Die Scannersuche fragt jedes SANE-Backend parallel ab: Ein USB-Scanner ist
  nach etwa einer Sekunde bereit, Netzwerkgeräte kommen nach und nach dazu.

**Dokument**

- Links die Seiten: Klicken wählt eine Seite aus, Ziehen sortiert um.
- In der Mitte die Seite in voller Scan-Auflösung. Mausrad zoomt, Ziehen
  verschiebt, `0` passt ein, `1` zeigt die Originalgröße.
- Rechts die Bearbeitung der gewählten Seite:
  - **Drehen** (R, Umschalt+R) und **Zuschneiden** (C),
  - **Gerade ausrichten**: erkennt schräg aufgelegte Seiten an den
    Textzeilen und dreht sie gerade,
  - **Dokument aufbereiten** (Standard bei Farbe/Graustufen): gleicht die
    Ausleuchtung aus, entfernt den Farbstich, zieht das Papier auf Weiß und
    die Schrift auf Schwarz,
  - **Farbe / Graustufen / Schwarzweiß**, **Helligkeit**, **Kontrast**
    (Doppelklick auf einen Regler setzt ihn zurück).

  Alle Bearbeitungen sind nicht-destruktiv und lassen sich mit Strg+Z
  rückgängig machen.
- Oben: **Weitere Seite** (N), **Drucken** (Strg+P) und **PDF speichern**
  (Strg+S).

Das PDF ist verlustfrei. Haben alle Seiten dasselbe Format, wird die
PDF-Seite exakt A4, A5 oder Letter, quer gedrehte Seiten werden quer
ausgegeben. Graustufen- und Schwarzweiß-Seiten werden platzsparend als 8-
bzw. 1-Bit-Bild gespeichert.

## Updates

Das AppImage aktualisiert sich selbst: Beim Start schaut CopyScan still auf
GitHub nach einer neuen Version (abschaltbar in den Einstellungen). Ist eine
da, erscheint oben rechts ein Hinweis; ein Klick zeigt die Neuerungen, lädt
das Update, prüft die Signatur und startet neu. Updates sind mit einem
eigenen Schlüssel signiert – manipulierte Dateien werden abgelehnt.
Installationen per .deb zeigen das Update an und verweisen auf die
Release-Seite.

## Installieren

Unter [Releases](../../releases) gibt es zu jeder Version ein **AppImage**
und ein **.deb**.

```bash
chmod +x CopyScan-Linux-x86_64.AppImage
./CopyScan-Linux-x86_64.AppImage
```

Auf dem System müssen nur `scanimage` (SANE) und `lp` (CUPS) vorhanden sein:

```bash
sudo apt install sane-utils cups-client
scanimage -L      # listet die Scanner auf
```

## Entwickeln

Voraussetzungen: Rust (stable) und die WebKitGTK-Entwicklungspakete.

```bash
sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev
cd src-tauri
cargo run              # startet die App (Oberfläche aus ../ui)
cargo test             # Bildverarbeitung, PDF, SANE-Parser
```

Aufbau:

| Pfad | Inhalt |
| --- | --- |
| `ui/` | Oberfläche (HTML/CSS/JS, ohne Build-Schritt) |
| `src-tauri/src/imaging.rs` | Bildverarbeitung: Geraderücken, Aufbereiten, Filter |
| `src-tauri/src/page.rs` | Seite mit nicht-destruktiver Bearbeitung und Caches |
| `src-tauri/src/sane.rs` | Scanner über `scanimage` |
| `src-tauri/src/printing.rs` | Drucken über `lp` |
| `src-tauri/src/pdf.rs` | verlustfreier PDF-Export |
| `src-tauri/src/update.rs` | Updater (GitHub, signierte AppImages) |
| `src-tauri/src/lib.rs` | Tauri-Befehle und Bild-Protokoll `cs://` |

**Neue Version veröffentlichen:** Version in `src-tauri/Cargo.toml` und
`src-tauri/tauri.conf.json` anheben, dann einen annotierten `v*`-Tag pushen.
Die Tag-Nachricht wird zum Release-Text und erscheint im Update-Dialog:

```bash
git tag -a v2.1.0 -m "Kurze Beschreibung der Neuerungen"
git push origin v2.1.0
```

Der Workflow baut AppImage und .deb, signiert das AppImage, erzeugt
`latest.json` für den Updater und legt das Release an. Dafür braucht das
Repository die Secrets `TAURI_SIGNING_PRIVATE_KEY` und
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD` (Schlüssel aus
`tauri signer generate`). **Den privaten Schlüssel sicher aufbewahren:** Ohne
ihn lassen sich installierte Versionen nicht mehr automatisch aktualisieren.
Das AppImage wird mit der klassischen Runtime gepackt, damit auch
AppImageLauncher es registrieren kann.
