# BitCubby

A small hub for Windows: it downloads only the modules you want, starts them with Windows and keeps them up to date. No account, no cloud, no ads, no telemetry.

| Module | What it does |
| --- | --- |
| **BitClips** | Press **Ctrl+F12** in a game and the last minute is saved as an MP4 |
| **[BitSmooth](https://github.com/joop0810/BitSmooth)** | A floating glass bar instead of the taskbar and Start menu (Windows 11) |
| **BitDesk** | Sorts desktop icons into areas and shows folders live on the desktop |
| **BitTools** | Display and sound, locked files, disk usage, startup apps, hardware |

**Download:** [`bitcubby.exe` from the latest release](https://github.com/joop0810/bitcubby/releases/latest/download/bitcubby.exe) – put it in a permanent folder and start it. Updates: *About → Check for updates*.

## Aufbau

| Ordner | Inhalt |
| --- | --- |
| `zentrale/` | `bitcubby.exe` |
| `module/` | `bitclips.exe`, `bitdesk.exe`, `bittools.exe` |
| `gemeinsam/` | der Code hinter allen vier Programmen |
| `werkzeuge/` | Signieren, Probelauf, die eingetragene Version von BitSmooth |

BitSmooth steht unter der GPL und ist ein eigenes Programm in einem eigenen Repository. BitCubby lädt und startet es nur, gemeinsamen Code gibt es nicht.

Immer nur ein Programm auf einmal bauen: `cargo build --release -p zentrale` (oder `modul-clips`, `modul-desk`, `modul-tools`).

## Eine neue Version

1. Version in `Cargo.toml` erhöhen und in `NEU.md` beschreiben, dann auf `main` pushen. GitHub baut, prüft, signiert und veröffentlicht sie als **Testversion**. Angeboten bekommt sie nur, wer in BitCubby „Testversionen“ eingeschaltet hat.
2. Ist sie gut, die Version in `STABLE` eintragen und pushen. Dann bekommen alle genau die erprobten Dateien.

Eine neue BitSmooth-Version kommt genauso zu den Nutzern: Version, Größe und SHA-256 in `werkzeuge/bitsmooth.txt` eintragen und dazu eine neue BitCubby-Version.
