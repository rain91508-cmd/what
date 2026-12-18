# WHAT - Web-basiertes HDL-Analyse-Toolkit

[中文](README.md) | [English](README_EN.md) | [日本語](README_JA.md) | [Français](README_FR.md) | [Deutsch](README_DE.md) | [Русский](README_RU.md)

WHAT ist ein webbasiertes HDL (Hardware Description Language) Code- und Wellenformanalyse-Tool. Es kann Verilog-Projekte auch vollständig im Browser kompilieren und simulieren — kein Server und keine lokale Toolchain-Installation erforderlich.

## Projektmotivation

Die ursprüngliche Motivation für dieses Projekt war es, die Fähigkeiten der KI-gestützten Programmierung zu testen. Als Hardware-Ingenieur muss ich oft sowohl Quellcode als auch Simulationswellenformen gleichzeitig für Debugging und Analyse anzeigen. Auf dem Markt fehlen jedoch Open-Source-Tools, die Quellcode und Wellenformen eng integrieren können. Kommerzielle Tools sind teuer und unflexibel, während bestehende Open-Source-Lösungen oft fragmentiert sind und keinen vollständigen Workflow bilden können.

Daher kam mir die Idee, mit Hilfe von KI ein Analyse-Tool zu entwickeln, das meinen Nutzungsgewohnheiten entspricht. Überraschenderweise wurde der Hauptcode dieses Projekts vollständig von KI geschrieben - von der Architekturplanung bis zur spezifischen Implementierung, vom Interface-Layout bis zur Funktionslogik. Die Entwicklung der Hauptfunktionen dauerte etwa 2 Wochen, und die anschließende Fehlerbehebung und Funktionsarchitekturoptimierung dauerte weitere etwa 2 Wochen. Eine solche Entwicklungseffizienz ist in traditionellen Programmiermodellen unvorstellbar und zeigt eindrucksvoll den sprunghaften Anstieg der KI-Programmierungseffizienz.

Besonderer Dank an:
- **Trae IDE** für die Bereitstellung einer ausgezeichneten Entwicklungsumgebung und kostenloser KI-Rechenleistung
- **Doubao-seed-2.0**, **Kimi K2.5**, **GLM-5** und andere große Modelle für die Bereitstellung leistungsstarker Code-Generierungsfähigkeiten
- **Muse** (Metas persönlicher KI-Agent) für die Entwicklung der lokalen Simulation, der Projektverwaltung, des Shell-Terminals und der Blockdiagramm-Funktionen samt ihrer automatisierten Regressionstest-Suiten

## Funktionsmerkmale

### Lokale Simulation und Projektverwaltung
- **Kompilieren und Simulieren im Browser**: Icarus Verilog, zu WebAssembly kompiliert (Präprozessor, Compiler und die vvp-Laufzeitumgebung), kompiliert und simuliert Verilog-Projekte vollständig auf der Seite; die Simulation gibt FST direkt in die Wellenformansicht aus
- **KDB-Generierung beim Kompilieren**: Ein benutzerdefiniertes Icarus-Target (`tgt-kdb`) erzeugt während der Kompilierung eine KDB mit Driver-Informationen, sodass Hierarchie-Browsing, Quellcode-Sprünge, Driver-Tracing und Wert-Rückannotation auch bei lokal kompilierten Designs funktionieren
- **Projektverwaltung**: Projekte im lokalen Speicher des Browsers (OPFS) erstellen, öffnen, schließen, importieren und exportieren (zip); kein Server beteiligt
- **Datei-Explorer**: Ein echter Projekt-Explorer — vollständiges Erstellen, Umbenennen und Löschen von Dateien/Ordnern, Quellcode-Tabs je Sprache, ein schreibgeschützter Hex-Viewer für Binärdateien und ein Projekt-Manifest (Top-Modul, Dateireihenfolge), das die Kompilier-Wahrheit bleibt
- **Makefile-Unterstützung**: Hat ein Projekt ein Makefile, delegieren die Buttons Compile und Simulate an dieses; andernfalls werden die Quellen direkt in Manifest-Reihenfolge kompiliert
- **Demo-Projekte**: Sofort lauffähige Beispiele (darunter ein PicoRV32-SoC, das C-Firmware kompiliert und auf der CPU bootet) können von der bereitgestellten Website heruntergeladen und mit einem Klick importiert werden

### Integriertes Shell-Terminal
- **Echte Shell im Browser**: Ein BusyBox-`ash`-Terminal (WASI), das direkt mit den Projektdateien arbeitet, mit persistentem Speicher
- **Toolchain-Builtins**: `iverilog` und `vvp` laufen als Shell-Befehle; TCC-Cross-Compiler für RISC-V 32/64 bauen Firmware; ein `elf2hex`-Builtin wandelt ELF-Dateien in `$readmemh`-Images um
- **Make-Unterstützung**: Ein `make`-Treiber führt Projekt-Makefiles in der Shell aus — dieselben Dateien, die auch die Buttons Compile/Simulate verwenden
- **Skripting**: Ein `js`-Builtin führt JavaScript in der Shell für kleine Automatisierungsaufgaben aus

### Quellcode-Analyse
- **Verilog/SystemVerilog-Unterstützung**: Vollständige Syntax-Hervorhebung und Code-Faltung
- **Design-Hierarchie-Browsing**: Visuelle Darstellung der Modul-Instanziierungshierarchie
- **Intelligente Code-Navigation**: Unterstützung für Definitions-Sprung, Driver-Tracing und Load-Tracing
- **Signalpfad-Verfolgung**: Die vollständigen Driver-/Load-Pfade eines Signals über Modulgrenzen hinweg im Trace-Tab verfolgen, mit Flop-Grenzen und Schleifenerkennung
- **Lesezeichen-Funktion**: Schnelles Markieren und Springen zu wichtigen Code-Positionen
- **Navigationsverlauf**: Unterstützung für Vorwärts-/Rückwärts-Browsing von Code-Positionen
- **Erweiterte Signalauswertung**: Anzeigen von Signalwerten zur aktuellen Cursor-Zeit direkt im Quellcode, Unterstützung mehrerer Zahlensysteme

### Wellenformanalyse
- **FST-Wellenformdatei-Unterstützung**: Hochleistungslesen großer Wellenformdateien
- **Lokale Wellenformen ohne Server**: FST-Dateien vom eigenen Computer oder per URL öffnen; die Wellenformdaten liefert eine Engine im Browser, keine Verbindung erforderlich
- **Multi-Signal-Anzeige**: Unterstützung für Signalgruppenverwaltung und benutzerdefinierte Spaltenbreiten
- **Flexible Zoom- und Pan-Funktionen**: Mausrad-Zoom, Drag-Pan, Vollbild-Anpassung
- **Cursor-Operation**: Klicken, um Cursor-Position festzulegen und Signalwerte präzise anzuzeigen
- **Wertesuchfunktion**: Unterstützung für Mustersuchen in verschiedenen Formaten (Binär, Hexadezimal, Oktal)
- **Suchverlauf**: Speichern des Suchverlaufs für schnelle wiederholte Suchen
- **Tabellenansicht**: Anzeigen von Signalwerten in Tabellenform für bestimmte Zeitbereiche, Unterstützung von Multi-Radix-Anzeige, Metadatenfilterung und Seitennummerierung
- **Frische Daten nach erneuter Simulation**: Ein erneuter Simulationslauf aktualisiert die geöffnete Wellenform an Ort und Stelle — gleiche Signale, neue Daten, auf jeder Zoomstufe

### Blockdiagramm
- **Modul-Blockdiagramme**: Ein Modul und seine Unterblöcke als verbundene Blöcke zeichnen, mit Bus-Gruppierung und einer Leitung pro Bus-zu-Bus-Verbindung
- **Manuelles Verdrahtungs-Routing**: Orthogonales Routing mit ziehbaren Abbiege-Knöpfen, Segmentverschiebung, Kreuzungssprüngen und magnetischem Einrasten
- **Diagramm-Bearbeitung**: Die Verbindungen eines Blocks von seinen IOs aus erweitern, Unterblock-Teilbäume ein-/ausblenden und das Diagramm nach draw.io oder SVG exportieren

### RISC-V-Debugger
- **Quellcode-Debugging im Browser**: Firmware auf jedem RISC-V-Design schrittweise ausführen, das den Debug-Vertrag implementiert (das PicoRV32-SoC ist das Referenzbeispiel) — kein Server, kein externes GDB/OpenOCD; Batch-Simulate lädt niemals Debug-Code
- **Breakpoints und Watchpoint**: bis zu 32 aktivierte Hardware-Breakpoints (frei definierbar; ein 33. wird mit Nennung des Limits abgelehnt), ein Schreib-Watchpoint, Step und Step-Over
- **Prüfen und ändern**: Register, Speicher, Disassembly (folgt standardmäßig dem PC) und Call Stack; der Wellenform-Snapshot beim Anhalten ist standardmäßig aktiviert (Single-Step-Pausen erstellen keinen Snapshot), UART-Ausgabe erscheint im Simulate-Nachrichten-Tab
- **Generischer Vertrag**: Der Debugger ist an keinen CPU-Kern gebunden — ein Design wird über `soc_tb.dbg_*`-Aliasleitungen auf der obersten Testbench-Ebene angeschlossen (einzige Ausnahme: die Registerdatei `soc_tb.cpu.cpuregs[0..31]`); eine ELF mit DWARF ergibt Quellcode-Ebene, nur Symbole Funktionsebene, keines von beiden nur Adressen. Siehe [Debug-Vertrag](docs/debug-contract.md) und [Anpassungsanleitung](docs/adapt-a-riscv-core.md)

### Integrationsfunktionen
- **Quellcode-Wellenform-Verknüpfung**: Doppelklick auf ein Signal im Code, um seine Driver-Quelle anzuzeigen
- **Design-Browser**: Schnelles Hinzufügen von Signalen zum Wellenformfenster aus dem Modulhierarchie-Baum
- **Sitzungsverwaltung**: Speichern und Wiederherstellen des vollständigen Arbeitszustands
- **Multi-Tab-Unterstützung**: Gleichzeitiges Öffnen mehrerer Quellcode-, Wellenform-, Tabellen-, Diagramm- und Shell-Fenster
- **Statische Bereitstellung**: Der Web-Client kann als einfache statische Dateien bereitgestellt werden (z. B. GitHub Pages); servergehostete Designs und herunterladbare Demo-Projekte werden aus einem statischen Index angeboten

## Systemarchitektur

```
┌─────────────────────────────────────────────────────────────────┐
│                     Benutzer-Workflow                            │
├─────────────────────────────────────────────────────────────────┤
│                                                                 │
│   Verilog/SV-Quelldateien                                       │
│        │                                                        │
│        ↓                                                        │
│   ┌─────────────┐                                               │
│   │ Interpreter │  → KDB-Datei (Wissensdatenbank) generieren    │
│   └─────────────┘                                               │
│        │                                                        │
│        ↓                                                        │
│   ┌─────────────┐     ┌─────────────┐                          │
│   │   Server    │ ←→  │ Web-Client  │                          │
│   │  (Backend)  │     │  (Browser)  │                          │
│   └─────────────┘     └─────────────┘                          │
│        │                     │                                  │
│        ↓                     ↓                                  │
│   KDB-Dateien           Benutzeroberfläche                      │
│   Wellenformdateien     - Code-Viewer                           │
│   (FST)                 - Wellenform-Viewer                     │
│                         - Design-Browser                        │
│                                                                 │
│   Lokaler Modus (ohne Server): Der Web-Client hostet den        │
│   gesamten Ablauf im Browser — Projekte liegen in OPFS,         │
│   Icarus Verilog (WebAssembly) kompiliert sie und generiert     │
│   die KDB, vvp führt die Simulation aus, und eine In-Page-      │
│   Wave-Engine liefert die FST.                                  │
│                                                                 │
└─────────────────────────────────────────────────────────────────┘
```

## Systemkomponenten

| Komponente | Verzeichnis | Funktion |
|-----------|-------------|----------|
| Interpreter | `interpreter/` | Verilog/SV-Quellcode analysieren, KDB-Wissensdatenbank generieren |
| Server | `server/` | HTTP-API bereitstellen, KDB- und Wellenformdateien bedienen |
| Web-Client | `web-client/` | Browser-Frontend-Oberfläche, Code- und Wellenformanzeige, lokale Projekte und Simulation |
| Im Browser laufende Toolchain | `web-client/public/` | Icarus Verilog, TCC und die Shell-Laufzeitumgebung, zu WebAssembly kompiliert |

## Schnellstart

### Einfach die Seite öffnen (keine Installation)

Der schnellste Weg, WHAT zu nutzen, ist der bereitgestellte Web-Client: **https://what.chenp.eu.org**

Alles läuft in Ihrem Browser:

- **Lokale Projekte**: Ein Verilog-Projekt erstellen oder importieren, es auf der Seite bearbeiten, kompilieren und simulieren (siehe 4.3.6) — oder eines der mitgelieferten Demo-Projekte aus dem Öffnen-Dialog herunterladen und direkt ausführen
- **Lokale Wellenformen**: Eine FST-Datei vom eigenen Computer öffnen (File → Open Local Waveform) und ohne jeden Server analysieren
- **Servergehostete Designs**: Optional mit einem WHAT-Server verbinden (siehe unten), um dessen KDB- und Wellenformdateien zu durchsuchen

### Selbst hosten

#### Voraussetzungen

- **Node.js** 18+ (für Web-Client)
- **Rust** (für Server)
- **CMake** + **C++-Compiler** (für Interpreter)
- **Surelog** (für Interpreter, SystemVerilog-Parsing)

#### Startschritte

1. **Server starten**
   ```bash
   cd server
   cargo run --release -- --kdb-dir /path/to/kdb --wave-dir /path/to/waves --port 8080
   ```

2. **Web-Client starten**
   ```bash
   cd web-client
   npm install
   npm run dev
   ```

3. **Auf die Oberfläche zugreifen**
   
   Browser öffnen und `http://localhost:3000` besuchen

Der gebaute Web-Client (`web-client/dist`) besteht aus einfachen statischen Dateien und kann auch auf jedem statischen Dateidienst gehostet werden; in diesem Modus liest er einen statischen Index von KDB-/Wellenformdateien und herunterladbaren Projekten, statt mit einer Server-API zu kommunizieren.

## Benutzerhandbuch

### 4.1 Interpreter

Der Interpreter wird verwendet, um Verilog/SystemVerilog-Quellcode zu analysieren und KDB (Wissensdatenbank)-Dateien zu generieren. KDB-Dateien enthalten:
- Moduldefinitionen und Instanziierungshierarchie
- Signaldeklarationen und Verbindungsbeziehungen
- Driver/Load-Tracing-Informationen

#### 4.1.1 Voraussetzungen

- **Ubuntu 22.04+** oder **WSL2 (Ubuntu)**
- **CMake** 3.20+
- **GCC/G++** 11+ oder **Clang** 14+
- **Protocol Buffers** (protobuf)
- **zstd** (optional, für Komprimierung)

#### 4.1.2 Abhängigkeiten installieren

Kompilierungsabhängigkeiten auf Ubuntu/WSL installieren:

```bash
# Paketliste aktualisieren
sudo apt-get update

# Grundlegende Kompilierungstools installieren
sudo apt-get install -y build-essential cmake git

# Protocol Buffers installieren
sudo apt-get install -y protobuf-compiler libprotobuf-dev

# zstd installieren (optional, für Komprimierung)
sudo apt-get install -y libzstd-dev

# Weitere Abhängigkeiten installieren
sudo apt-get install -y python3 python3-pip pkg-config
```

#### 4.1.3 Kompilierung

**Schritt 1: Repository klonen**
```bash
cd /path/to/your/workspace
git clone <repository-url>
cd webhwd
```

**Schritt 2: Abhängigkeiten installieren**
```bash
# Paketliste aktualisieren
sudo apt-get update

# Grundlegende Kompilierungstools installieren
sudo apt-get install -y build-essential cmake git

# Protocol Buffers installieren
sudo apt-get install -y protobuf-compiler libprotobuf-dev

# zstd installieren (optional, für Komprimierung)
sudo apt-get install -y libzstd-dev
```

**Schritt 3: Projekt kompilieren**
```bash
# Kompilierungsskript ausführen
./build.sh
```

Kompilierungshinweise:
- Das Kompilierungsskript lädt und kompiliert automatisch Surelog (SystemVerilog-Parser)
- Die erste Kompilierung kann 10-20 Minuten dauern (abhängig von der Maschinenleistung)
- Kompilierungsergebnisse werden zwischengespeichert, nachfolgende Kompilierungen sind schneller
- Nach der Kompilierung befinden sich die ausführbaren Dateien unter:
  - `build_new/interpreter/hwda_interpreter`
  - `build_new/interpreter/kdb_viewer`

**Schritt 4: Installation überprüfen**
```bash
# Überprüfen, ob Interpreter verfügbar ist
./build_new/interpreter/hwda_interpreter --help

# Überprüfen, ob kdb_viewer verfügbar ist
./build_new/interpreter/kdb_viewer --help
```

#### 4.1.4 Grundlegende Verwendung

**Verilog-Datei analysieren, um KDB zu generieren:**

```bash
# Grundlegende Verwendung
./build_new/interpreter/hwda_interpreter design.v --output design.kdb

# Top-Modul angeben
./build_new/interpreter/hwda_interpreter design.v --output design.kdb -top top_module

# Include-Pfad hinzufügen
./build_new/interpreter/hwda_interpreter design.v --output design.kdb +incdir+./include

# Ausführlichen Modus verwenden, um detaillierte Logs anzuzeigen
./build_new/interpreter/hwda_interpreter design.v --output design.kdb --verbose
```

**Häufige Optionen:**

| Option | Beschreibung |
|--------|--------------|
| `-o, --output <path>` | Ausgabepfad der KDB-Datei angeben (Standard: design.kdb) |
| `-top <module>` | Top-Modul angeben |
| `+incdir+<dir>` | Include-Pfad hinzufügen |
| `-y <path>` | Bibliotheksverzeichnis hinzufügen |
| `-v <file>` | Bibliotheksdatei hinzufügen |
| `-D<name>=<value>` | Makro definieren |
| `-z, --compress` | Komprimierung aktivieren (standardmäßig aktiviert) |
| `-Z, --no-compress` | Komprimierung deaktivieren |
| `-V, --verbose` | Detaillierte Debug-Informationen anzeigen |
| `-h, --help` | Hilfeinformationen anzeigen |

#### 4.1.5 KDB-Dateien anzeigen

Verwenden Sie das kdb_viewer-Tool, um den Inhalt der generierten KDB-Datei anzuzeigen:

```bash
# KDB-Dateiinformationen anzeigen
./build_new/interpreter/kdb_viewer design.kdb

# Alle Module auflisten
./build_new/interpreter/kdb_viewer design.kdb --modules

# Alle Signale auflisten
./build_new/interpreter/kdb_viewer design.kdb --signals

# Driver-Informationen eines bestimmten Signals anzeigen
./build_new/interpreter/kdb_viewer design.kdb --driver work@top.signal_name

# Im JSON-Format ausgeben
./build_new/interpreter/kdb_viewer design.kdb --json
```

#### 4.1.6 KDB-Dateiformat

KDB (Wissensdatenbank) ist ein benutzerdefiniertes Binärformat, das Folgendes enthält:

- **Modulinformationen**: Moduldefinitionen, Instanziierungshierarchie, Parameter
- **Signalinformationen**: Signaldeklarationen, Bitbreiten, Typen (wire/reg/parameter usw.)
- **Verbindungsbeziehungen**: Driver- und Load-Informationen von Signalen
- **Quellcode-Positionen**: Dateinamen, Zeilennummern zum Springen zum Quellcode

KDB-Dateien verwenden Protocol Buffers-Serialisierung und optional zstd-Komprimierung.

#### 4.1.7 Verwendungsbeispiel

```bash
# Verilog-Datei analysieren, um KDB zu generieren
./build_new/interpreter/hwda_interpreter tests/simple.v --output tests/simple.kdb

# Generierte KDB-Dateiinformationen anzeigen
./build_new/interpreter/kdb_viewer tests/simple.kdb

# Driver-Informationen eines bestimmten Signals anzeigen
./build_new/interpreter/kdb_viewer tests/simple.kdb --driver work@top.sum
```

Detaillierte Verwendungsanweisungen finden Sie in `interpreter/README.md`.

### 4.2 Server

Der Server bietet HTTP-API für:
- Bereitstellung von KDB-Dateien
- Bereitstellung von Wellenformdateien (FST-Format)
- Bereitstellung von Signalsuch- und Abfrageschnittstellen
- Unterstützung von zwei FST-Lese-Backends: fstapi (Standard) und fst-reader

#### 4.2.1 Voraussetzungen

**Windows:**
- **Rust** 1.70+ (installiert über rustup)
- **LLVM/Clang** (für fst-reader-Backend-Bindgen)
- **vcpkg** (zur Verwaltung von C++-Abhängigkeiten)

**Ubuntu/WSL:**
- **Rust** 1.70+ 
- **LLVM/Clang** 
- **pkg-config**
- **libzstd-dev** (optional, für Komprimierung)

#### 4.2.2 Windows-Kompilierungsschritte

1. **Rust installieren**
   ```powershell
   # Über rustup installieren
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   # Oder Installer von https://rustup.rs/ herunterladen
   ```

2. **LLVM/Clang installieren**
   - LLVM von https://github.com/llvm/llvm-project/releases herunterladen
   - Nach `C:\Users\<username>\Downloads\clang+llvm-<version>-x86_64-pc-windows-msvc` extrahieren
   - Umgebungsvariable setzen: `LIBCLANG_PATH=C:\path\to\llvm\bin`

3. **vcpkg installieren**
   ```powershell
   git clone https://github.com/Microsoft/vcpkg.git C:\path\to\vcpkg
   cd C:\path\to\vcpkg
   .\bootstrap-vcpkg.bat
   ```

4. **Server kompilieren**
   ```powershell
   cd server
   $env:VCPKG_ROOT="C:\path\to\vcpkg"
   $env:LIBCLANG_PATH="C:\path\to\llvm\bin"
   cargo build --release
   ```
   
   Nach der Kompilierung befindet sich die ausführbare Datei unter: `target\release\hwda-server.exe`

#### 4.2.3 Ubuntu/WSL-Kompilierungsschritte

1. **Abhängigkeiten installieren**
   ```bash
   sudo apt-get update
   sudo apt-get install -y build-essential pkg-config libzstd-dev
   
   # Rust installieren
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   source $HOME/.cargo/env
   
   # LLVM/Clang installieren
   sudo apt-get install -y llvm libclang-dev
   ```

2. **Server kompilieren**
   ```bash
   cd server
   cargo build --release
   ```
   
   Nach der Kompilierung befindet sich die ausführbare Datei unter: `target/release/hwda-server`

#### 4.2.4 Grundlegende Verwendung

**Server starten:**

```bash
# Grundlegende Verwendung (Standard-fstapi-Backend verwenden)
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --port 8080

# fst-reader-Backend verwenden
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --fst-backend fst-reader

# Detaillierte Debug-Logs aktivieren
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --log-level debug --verbose

# Cache beim Start löschen
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --clear-cache-on-startup

# Web-Client-Statische-Dateien-Service aktivieren
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --web-dir /path/to/web-client/dist
```

**Häufige Optionen:**

| Option | Beschreibung | Standard |
|--------|--------------|----------|
| `--kdb-dir <path>` | KDB-Dateiverzeichnis | `./kdb` |
| `--wave-dir <path>` | Wellenformdateiverzeichnis | `./waves` |
| `--port <port>` | Service-Port | `8080` |
| `--host <host>` | Bindungsadresse | `0.0.0.0` |
| `--fst-backend <backend>` | FST-Lese-Backend (`fstapi` oder `fst-reader`) | `fstapi` |
| `--log-level <level>` | Log-Level (`trace`, `debug`, `info`, `warn`, `error`) | `info` |
| `--verbose` | Detaillierte Debug-Ausgabe aktivieren (nur wirksam bei `log-level=debug`) | `false` |
| `--web-dir <path>` | Web-Client-Statische-Dateien-Verzeichnis | - |
| `--clear-cache-on-startup` | Alle Caches beim Start löschen | `false` |
| `--enable-cors` | CORS aktivieren | `true` |
| `--cache-capacity-mb <size>` | LRU-Cache-Kapazität (MB) | `512` |

**Hilfe anzeigen:**

```bash
./hwda-server --help
```

#### 4.2.5 FST-Backend-Auswahl

Der Server unterstützt zwei FST-Lese-Backends:

1. **fstapi** (Standard)
   - Verwendet GTKWaves libfst C-Bibliothek
   - Gute Kompatibilität, unterstützt alle FST-Funktionen
   - Erfordert C++-Kompilierungsumgebung

2. **fst-reader** (Reines Rust)
   - Reine Rust-Implementierung, keine C++-Abhängigkeiten
   - Bessere Leistung, geringerer Speicherverbrauch
   - Mit `--fst-backend fst-reader` aktivieren

**Backend-Wechsel-Beispiel:**
```bash
# fstapi-Backend verwenden (Standard)
./hwda-server --wave-dir ./waves

# fst-reader-Backend verwenden
./hwda-server --wave-dir ./waves --fst-backend fst-reader
```

#### 4.2.6 API-Schnittstellen

Der Server bietet die folgenden Haupt-APIs:

- `GET /api/kdb` - Alle KDB-Dateien auflisten
- `GET /api/kdb/{name}/signals` - Signalliste in KDB abrufen
- `GET /api/wave` - Alle Wellenformdateien auflisten
- `GET /api/wave/{name}/signals` - Signalliste in Wellenformdatei abrufen
- `GET /api/wave/{name}/lod/{lod}/tile/{start}/{span}/{count}/signals/{signal_ids}/data` - Wellenformdaten abrufen

Detaillierte API-Dokumentation finden Sie in `server/docs/API.md`.

### 4.3 Web-Client

#### 4.3.1 Mit Server verbinden

Die Verbindung zu einem Server ist **optional**. Lokale Projekte (4.3.6), lokale KDB-Dateien und lokale Wellenformdateien funktionieren ganz ohne Verbindung. Verbinden Sie sich nur, wenn Sie auf einem WHAT-Server gehostete KDB- und Wellenformdateien durchsuchen möchten:

1. Serveradresse und Port im Verbindungsdialog eingeben
2. Standardadresse ist `localhost:8080`
3. Auf die Schaltfläche "Connect" klicken
4. Nach erfolgreicher Verbindung wird die Liste der verfügbaren KDB-Dateien automatisch angezeigt

#### 4.3.2 KDB- und Wellenformdateien laden

**KDB-Datei laden:**
1. Auf Menü **File → Open KDB** klicken, um aus der Liste eines verbundenen Servers zu wählen, **Open Local KDB**, um eine Datei vom eigenen Computer zu wählen, oder **Open KDB URL**, um eine Datei per Adresse abzurufen; **Open Cached KDB** öffnet ein zuvor zwischengespeichertes Design erneut
2. Nach dem Laden wird die Modulhierarchie im linken Design-Browser angezeigt

**Wellenformdatei laden:**
1. Auf Menü **File → Open Waveform** klicken, um aus der Liste eines verbundenen Servers zu wählen, **Open Local Waveform**, um eine FST-Datei vom eigenen Computer zu wählen, oder **Open Waveform URL**, um eine Datei per Adresse abzurufen
2. Oder "Use Mock Data" auswählen, um simulierte Daten für Tests zu verwenden

Lokale Dateien werden vollständig im Browser gelesen und bereitgestellt — es wird nichts hochgeladen.

#### 4.3.3 Design-Browser

Der Design-Browser befindet sich im linken Panel und zeigt die Design-Hierarchie:

- **Modulbaum**: Top-Level-Module und Submodul-Instanzen anzeigen
- **Signalliste**: Nach Auswahl eines Moduls alle Signale dieses Moduls anzeigen
- **Suchfunktion**: Signalnamen oder Modulnamen in das Suchfeld eingeben, um zu filtern

**Bedienungsmethoden:**
- Auf Modul klicken: Signale dieses Moduls in der Signalliste anzeigen
- Auf Modul doppelklicken: Quellcode dieses Moduls öffnen
- Auf Signal doppelklicken: Signal zum aktuellen Wellenformfenster hinzufügen
- Kontextmenü: Weitere Bedienungsoptionen

#### 4.3.4 Quellcode-Fenster

Das Quellcode-Fenster wird verwendet, um Verilog/SystemVerilog-Code anzuzeigen:

**Grundfunktionen:**
- Syntax-Hervorhebung
- Code-Faltung (module, always, begin-end-Blöcke)
- Zeilennummernanzeige

**Driver-Tracing:**
1. Auf Signalnamen im Code klicken
2. "Find Drivers" im Popup-Menü auswählen
3. Tracing-Ergebnisse werden im Nachrichtenfenster unten angezeigt
4. Auf Tracing-Ergebnisse doppelklicken, um zur entsprechenden Quellcode-Position zu springen

**Signalpfad-Verfolgung:**
- Der Trace-Tab folgt den vollständigen Driver- und Load-Pfaden eines Signals über Modulgrenzen hinweg, nicht nur dem ersten Hop
- Pfade enden an Flop-Grenzen, und Schleifen im Pfad werden erkannt und markiert
- In einem Live-Projekt-Quellcode-Tab verfolgt ein Doppelklick auf ein Signalwort dieses anhand des kompilierten Snapshots, auch nach weiteren Bearbeitungen (Zeilennummern werden neu kalibriert)

**Lesezeichen-Funktion:**
- Auf Menü **Navigate → Add Bookmark** klicken, um Lesezeichen hinzuzufügen
- Lesezeichen werden im Lesezeichen-Panel auf der rechten Seite angezeigt
- Auf Lesezeichen doppelklicken, um schnell zur entsprechenden Code-Position zu springen

**Navigationsverlauf:**
- Toolbar-Buttons ← → für Vorwärts-/Rückwärts-Navigation
- Unterstützung für Cross-File-Navigationsverlauf

**Erweiterte Signalauswertung:**
- Klicken Sie auf das Erweiterungssymbol (▶) links neben der Codezeile, um alle Signalwerte in dieser Zeile zur aktuellen Cursor-Zeit anzuzeigen
- Nach dem Erweitern werden Signalname, aktueller Wert, Bitbreite und weitere Informationen angezeigt
- Unterstützt mehrere Zahlensysteme (Binär, Hexadezimal, etc.) und erbt automatisch die Anzeigeformateinstellungen des Wellenformfensters
- Klicken Sie erneut auf das Erweiterungssymbol, um die Anzeige zu reduzieren
- Der Erweiterungszustand wird beim Wechseln von Tabs automatisch gespeichert und wiederhergestellt

#### 4.3.5 Wellenformfenster

Das Wellenformfenster wird verwendet, um Simulationswellenformen anzuzeigen:

**Signalverwaltung:**
- Signale vom Design-Browser in das Wellenformfenster ziehen
- Signale im Design-Browser doppelklicken, um sie zur Wellenform hinzuzufügen
- Signalgruppierungsfunktion verwenden, um Signale zu organisieren
- Rechtsklick auf Signale, um sie zu löschen oder zu verschieben

**Ansichtsoperationen:**
- **Zoom**: Mit linker Maustaste nach oben ziehen zum Vergrößern, nach unten ziehen zum Verkleinern; oder Toolbar-Buttons +/- verwenden
- **Pan**: Linealbereich ziehen
- **Bereichszoom**: Mit linker Maustaste nach links/rechts ziehen, um Bereich auszuwählen
- **Vollbild**: Auf Toolbar-Button "Fit" klicken
- **Cursor-Operation**: Auf Wellenform klicken, um Cursor-Position festzulegen

**Wertesuche:**
1. Auf Toolbar-Button "Search" klicken
2. Zu suchenden Wert eingeben (unterstützt Binär, Hexadezimal usw.)
3. Suchergebnisse werden hervorgehoben

**Zeitanzeige:**
- Toolbar zeigt die Zeit der aktuellen Cursor-Position an
- Möglichkeit, Zeitwert manuell einzugeben, um zu einer bestimmten Position zu springen

**Multi-Fenster-Unterstützung:**
- Auf Button "+" klicken, um neues Wellenformfenster hinzuzufügen
- Jedes Fenster kann verschiedene Signalkombinationen anzeigen
- Unterstützung für gleichzeitiges Öffnen mehrerer Quellcode-Fenster

#### 4.3.6 Lokale Projekte

Ein Projekt ist ein eigenständiger Verilog-Arbeitsbereich, der in Ihrem Browser gespeichert wird (OPFS). Solange ein Projekt geöffnet ist, ist das Laden von Server-KDB/Wellenformen deaktiviert, damit sich lokale und Server-Daten nie vermischen.

**Projektoperationen:**
- **Project → New Project**: Ein leeres Projekt erstellen
- **Project → Open Project**: Ein im Browser gespeichertes Projekt erneut öffnen; seine geöffneten Tabs und die Wellenform-Einrichtung werden so wiederhergestellt, wie Sie sie verlassen haben
- **Project → Import Project**: Eine Projekt-Zip importieren (zum Beispiel eines der Demo-Projekte, die auf der bereitgestellten Website angeboten werden)
- **Project → Export Project**: Das Projekt als Zip herunterladen
- **Project → Close Project**: Das Projekt schließen (Sie werden auf ungespeicherte Bearbeitungen hingewiesen); seine KDB und Wellenform werden entladen
- **Project → Project Settings**: Das Manifest bearbeiten — Projektname, Top-Modul und die Liste der Quelldateien; die Dateireihenfolge im Manifest ist die Kompilierreihenfolge

**Datei-Explorer:**
- Das Files-Panel ist ein vollständiger Explorer: Dateien und Ordner erstellen, umbenennen und löschen; Änderungen werden automatisch mit dem Manifest synchronisiert
- Textdateien öffnen sich in Quellcode-Tabs; Binärdateien (z. B. `.elf`, `.o`) öffnen sich in einem schreibgeschützten, seitenweisen Hex-Viewer
- Das Umbenennen des Titels eines Quellcode-Tabs benennt die Projektdatei um

**Kompilieren und Simulieren:**
- Auf den Toolbar-Button **Compile** klicken (oder Project → Compile): Das Design wird im Browser kompiliert und eine KDB mit Driver-Informationen generiert, sodass Design-Browser, Quellcode-Sprünge und Driver-Tracing sofort funktionieren
- Auf **Simulate** klicken: Die Simulation läuft im Browser und die resultierende FST öffnet sich in der Wellenformansicht; ein erneutes Simulieren nach einer Bearbeitung aktualisiert die geöffnete Wellenform mit den neuen Daten an Ort und Stelle
- Hat das Projekt ein Makefile, delegieren beide Buttons an dessen `compile`- / `sim`-Targets (eine Veraltet-Anzeige verfolgt Bearbeitungen seit dem letzten Build, und Simulate baut nur neu, wenn sich die Quellen geändert haben)
- Die Ausgabe von Compile und Simulate wird live in ihre eigenen Nachrichten-Tabs gestreamt; **Stop** hält einen laufenden Build oder eine laufende Simulation an

#### 4.3.7 Shell-Terminal

Auf den Button "+" in der Toolbar klicken und "Shell" auswählen, um einen Terminal-Tab zu öffnen:

- Eine BusyBox-`ash`-Shell, die direkt mit den Dateien des geöffneten Projekts arbeitet (Änderungen bleiben mit dem Projekt erhalten)
- `iverilog` und `vvp` sind als gewöhnliche Befehle verfügbar, sodass Sie von Hand mit genau der Toolchain kompilieren und simulieren können, die auch die Buttons verwenden
- `tcc32` / `tcc64` cross-kompilieren C-Firmware für RISC-V; `elf2hex` wandelt eine ELF-Datei in ein `$readmemh`-Image um
- `make` führt das Makefile des Projekts aus
- `js` wertet JavaScript für kleine Skripting-Aufgaben aus
- Toolchain-Programme werden kurz nach dem Laden der Seite im Hintergrund heruntergeladen; ein Befehl, der eines benötigt, wartet, bis sein Download abgeschlossen ist

#### 4.3.8 Blockdiagramm

Auf den Button "+" in der Toolbar klicken und "Diagram" auswählen, um einen Blockdiagramm-Tab zu öffnen:

- Ein Modul auswählen, um es als Block zu zeichnen; das Erweitern über ein IO zeichnet das verbundene Modul und die Leitung dazwischen (oder Draw-all verwenden, um jedes Modul zu zeichnen, mit dem ein Block verbunden ist)
- Bus-Verbindungen werden als eine einzige Bus-Leitung mit einem Bus-Begleitknoten gezeichnet; Leitungsbeschriftungen folgen dem gezeichneten Pfad
- Leitungen von Hand routen: Auf ein Leitungssegment doppelklicken, um Abbiege-Knöpfe hinzuzufügen, Segmente und Knöpfe ziehen, um umzurouten, einen Knopf auf einen anderen ziehen, um einzurasten; Routen folgen ihren Blöcken, wenn Blöcke bewegt werden
- Das Unterblock-Panel listet die Unterblöcke des ausgewählten Blocks — einen ganzen Teilbaum und seine Leitungen ein- oder ausblenden oder einen noch nicht gezeichneten Unterblock zeichnen
- Das Diagramm aus dem Kontextmenü nach draw.io oder SVG exportieren; Diagramme bleiben mit der Sitzung erhalten

#### 4.3.9 Tabellenansicht

Die Tabellenansicht zeigt Signalwerte in Tabellenform für einen bestimmten Zeitbereich an und ist geeignet für die Anzeige und Analyse von Signalzuständen:

**Tabellenansicht erstellen:**
- Auf Button "+" in der Symbolleiste klicken und "Table" auswählen, um eine neue Tabellenansicht zu erstellen
- Beim Erstellen einer Tabellenansicht, während ein Wellenformfenster aktiv ist, wird automatisch geerbt:
  - Aktueller Zeitbereich des Wellenformfensters (View Start / View End)
  - Alle Signale aus expandierten Gruppen
  - Anzeigeformat (Radix) für jedes Signal
  - Signalpräfix-Einstellungen

**Signalmanagement:**
- Signale vom Design-Browser in die Tabellenansicht ziehen
- Signale im Design-Browser doppelklicken, um sie zur Tabelle hinzuzufügen
- Auf Button "×" in der Spaltenüberschrift klicken, um Signal zu löschen
- Spaltenüberschriften ziehen, um Signale neu anzuordnen

**Zeitbereichseinstellungen:**
- Zeitbereich in den Eingabefeldern "Start" und "Span" in der Symbolleiste festlegen
- Auf Button "Apply" klicken, um neuen Zeitbereich anzuwenden und Daten abzurufen
- Unterstützung für Seitennummerierung, Buttons "Previous" und "Next" zum Navigieren verwenden
- Auf Button "Continue" klicken, um mehr Daten abzurufen (falls verfügbar)

**Anzeigeformateinstellungen:**
- Auf Dropdown-Pfeil in der Spaltenüberschrift klicken, um Formatwahlmenü zu öffnen
- Unterstützung für Binär (BIN), Oktal (OCT), Dezimal (DEC), Hexadezimal (HEX) Anzeige
- Jede Signalspalte kann unabhängig konfiguriert werden

**Metadatenfilterung:**
- Filtern nach Signalwertmerkmalen: X-Zustand, Z-Zustand, gemischter Zustand, Übergang, Toggle
- Mehrere Filterbedingungen werden mit "ODER"-Logik kombiniert

**Spaltenfilterung:**
- Filterbedingungen in das Eingabefeld der Spaltenüberschrift eingeben
- Unterstützung für Hexadezimalwertfilterung (z.B. `0x1a`)

#### 4.3.10 Nachrichtenfenster

Das Nachrichtenfenster befindet sich im unteren Panel. Seine Ansichten sind Tabs auf einer Leiste — wenn sie nicht alle passen, laufen die übrigen in ein Überlaufmenü über, und Tabs können per Ziehen neu angeordnet werden:

- **Messages**: Betriebsergebnisse und Fehlerinformationen anzeigen
- **Compile / Simulate**: Live gestreamte Ausgabe der Build- und Simulationsläufe des aktuellen Projekts
- **Drivers / Loads / Trace**: Ergebnisse von Driver-Tracing, Load-Tracing und Signalpfad-Verfolgung
- **Bookmarks**: Die Lesezeichenliste
- **Download-Fortschritt**: Wellenform-Downloads melden hier ihren Fortschritt
- **Doppelklick-Sprung**: Auf ein Tracing-Ergebnis oder eine Compile-Nachricht doppelklicken, um zum entsprechenden Code zu springen — der Sprung verwendet den bereits geöffneten Tab der Datei erneut

#### 4.3.11 Sitzungsverwaltung

**Sitzung speichern:**
1. Auf Menü **File → Save Session** klicken
2. Sitzungsnamen eingeben
3. Gespeicherter Inhalt umfasst:
   - Serververbindungsinformationen
   - Aktuell geladene KDB- und Wellenformdateien
   - Alle geöffneten Quellcode-Fenster
   - Alle geöffneten Wellenformfenster (einschließlich Signallisten)
   - Alle geöffneten Tabellenansichten (einschließlich Signallisten und Zeitbereichen)
   - Lesezeichen

**Sitzung wiederherstellen:**
1. Auf Menü **File → Restore Session** klicken
2. Gespeicherte Sitzung aus der Liste auswählen
3. Das System führt automatisch folgende Aktionen durch:
   - Mit Server verbinden
   - KDB- und Wellenformdateien laden
   - Alle Fenster und Lesezeichen wiederherstellen

**Sitzungen verwalten:**
- Möglichkeit, unerwünschte Sitzungen im Speichern/Wiederherstellen-Dialog zu löschen
- Unterstützung für die Suche nach gespeicherten Sitzungen
- Sitzungsdaten werden im Browser-LocalStorage gespeichert
- Sitzungen gelten für die Arbeit mit Server-/lokalen Dateien; ein geöffnetes Projekt hält seinen eigenen Zustand stattdessen im Projekt (die Sitzungs-Menüpunkte sind deaktiviert, solange ein Projekt geöffnet ist)

#### 4.3.12 Menüleiste

| Menü | Funktion |
|------|----------|
| **File** | |
| Connect / Disconnect | Mit einem Server verbinden oder die Verbindung trennen |
| Open KDB | Eine KDB aus der Liste des verbundenen Servers öffnen |
| Open Cached KDB | Eine zuvor zwischengespeicherte KDB erneut öffnen |
| Open KDB URL | Eine KDB per URL öffnen |
| Open Local KDB | Eine KDB-Datei vom eigenen Computer öffnen |
| Open Waveform | Eine Wellenform aus der Liste des verbundenen Servers öffnen |
| Open Local Waveform | Eine FST-Datei vom eigenen Computer öffnen |
| Open Waveform URL | Eine Wellenform per URL öffnen |
| Close KDB | Aktuelle KDB schließen |
| Close Waveform | Aktuelle Wellenform schließen |
| Save Session | Aktuellen Arbeitszustand speichern |
| Restore Session | Gespeicherten Arbeitszustand wiederherstellen |
| **Project** | |
| New Project | Ein neues lokales Projekt erstellen |
| Open Project | Ein im Browser gespeichertes Projekt öffnen |
| Import Project | Ein Projekt aus einer Zip-Datei importieren |
| Compile | Das geöffnete Projekt im Browser kompilieren |
| Simulate | Das geöffnete Projekt im Browser simulieren |
| Stop | Die laufende Kompilierung oder Simulation stoppen |
| Project Settings | Das Projekt-Manifest bearbeiten |
| Export Project | Das Projekt als Zip-Datei herunterladen |
| Close Project | Das geöffnete Projekt schließen |
| **View** | |
| Zoom In | In Wellenform-Zeitleiste zoomen |
| Zoom Out | Aus Wellenform-Zeitleiste zoomen |
| Zoom Full | Wellenform an Fensterbreite anpassen |
| Language | Die Sprache der Oberfläche wechseln |
| **Navigate** | |
| History Back | Zur vorherigen Code-Position navigieren |
| History Forward | Zur nächsten Code-Position navigieren |
| Add Bookmark | Lesezeichen zur aktuellen Position hinzufügen |
| Find Driver | Driver-Quelle des ausgewählten Signals finden (Signal muss im Code ausgewählt werden) |
| Find Definition | Definition der ausgewählten Instanz finden (Instanz muss im Code ausgewählt werden) |
| **Waveform** | |
| Add Signal | Signal zum Wellenformfenster hinzufügen (Signal muss im Signal-Panel doppelgeklickt werden) |
| Remove Signal | Signal aus Wellenformfenster entfernen |
| OPFS Cache | OPFS-Cache-Schalter umschalten |
| Memory Cache | Speicher-Cache-Schalter umschalten |
| Prefetch | Tile-Prefetch umschalten (erfordert OPFS- + Memory-Cache) |
| **Help** | |
| KDB Debug Tool | KDB-Debug-Tool öffnen |
| About | Projekt-GitHub-Seite öffnen |

#### 4.3.13 Toolbar

Die Toolbar gruppiert ihre Buttons nach Aufgabe (alle Icons sind SVG im Strichstil):

| Button | Funktion |
|--------|----------|
| Connect | Mit Server verbinden (zeigt den Verbindungszustand) |
| Open KDB / Open Waveform | Eine servergehostete KDB oder Wellenform öffnen |
| New Project / Open Project / Close Project | Das lokale Projekt verwalten |
| Compile / Simulate / Stop | Das geöffnete Projekt bauen und ausführen (Stop ist immer verfügbar, solange ein Lauf aktiv ist) |
| Zoom In / Zoom Out / Zoom Full | Die Wellenformansicht anpassen |
| Display unit + Start / Cursor fields | Start des sichtbaren Bereichs und Cursor-Position in der gewählten Zeiteinheit anzeigen und bearbeiten (Enter bestätigt) |
| Search | Signalwerte suchen, vorwärts und rückwärts |
| + (Add Tab) | Einen Source-, Waveform-, Table-, Diagram- oder Shell-Tab hinzufügen |
| Add Bookmark | Lesezeichen zur aktuellen Position hinzufügen |
| Refresh Check / Auto Check | Erneut auf aktualisierte Dateien prüfen oder automatisch prüfen |
| ← / → | Durch Code-Positionen rückwärts / vorwärts navigieren |

#### 4.3.14 RISC-V-Debugger

Bei einem Projekt, das den [Debug-Vertrag](docs/debug-contract.md) implementiert (z. B. das PicoRV32-Beispiel), zuerst **Compile** klicken, dann **Debug** starten und Design-`.vvp` sowie Firmware-ELF wählen (Standardwerte aus den Kompilierungsergebnissen des Projekts). Die Sitzung pausiert am Einsprung (`e_entry` der ELF, ohne brauchbare ELF per Reset-Halt); der Debug-Tab zeigt Quellcode und Disassembly nebeneinander, darunter die Tabs Registers / Call Stack / Breakpoints / Memory / Watchpoint, mit verstellbaren Trennlinien.

- **Run / Halt / Resume / Step / Step Over**: ausführen, anhalten, fortsetzen, eine Instruktion schreiten, einen Aufruf überspringen; Step-Over braucht einen freien Breakpoint-Slot und wird ehrlich abgelehnt — ohne einen Benutzer-Breakpoint zu verdrängen — wenn alle 32 Slots aktivierte Breakpoints halten
- **Breakpoints**: im Quellcode oder Disassembly frei definierbar, aber höchstens 32 aktiviert; ein 33. wird mit Nennung des Limits abgelehnt. Der Einsprung-Breakpoint nutzt einen Slot, sofern kein aktivierter Benutzer-Breakpoint bei `e_entry` ihn abdeckt; mit 32 aktivierten Breakpoints außerhalb des Einsprungs fällt der Einsprung auf Reset-Halt zurück
- **Watchpoint**: einer, nur Schreiben, nur wortausgerichtete Byte-Lane-0-Schreibzugriffe
- **Register / Speicher / Call Stack**: Register und Speicher in der Pause prüfen und ändern; PC-Schreibzugriffe werden abgelehnt, nie still ignoriert, CSR-Schreibzugriffe liefern `cmderr=2`
- **Wellenform-Snapshot**: standardmäßig aktiviert — jede Pause außer Single-Step erstellt einen Snapshot bis zum Anhalten; der Schalter wirkt sofort, Aktivieren in der Pause erstellt sofort einen Snapshot der aktuellen Pause
- **UART-Ausgabe**: erscheint im Simulate-Nachrichten-Tab, nicht im Debug-Tab

Um einen eigenen RISC-V-Kern anzupassen, siehe die [Anpassungsanleitung](docs/adapt-a-riscv-core.md): `soc_tb.dbg_*`-Aliasleitungen auf der obersten Testbench-Ebene deklarieren und aus der Kerninstanz zuweisen; einzige Ausnahme ist die Registerdatei, die `soc_tb.cpu.cpuregs[0..31]` sein muss. Die mitgelieferten Simulator-Binärdateien (`vvp` und `dbg_vpi.wasm`) stehen unter GPL-2.0; Web-Client und Debug-Host-Module unter MIT.

## FAQ

### F: Brauche ich einen Server oder eine lokale Toolchain, um mein Design zu simulieren?

Nein. Öffnen Sie den Web-Client, erstellen oder importieren Sie ein Projekt (Project-Menü) und verwenden Sie Compile und Simulate — Icarus Verilog läuft als WebAssembly im Browser, und das Projekt liegt im lokalen Speicher Ihres Browsers. Ein Server wird nur benötigt, um KDB-/Wellenformdateien zu durchsuchen, die ein WHAT-Server hostet, und der Interpreter nur, um KDB-Dateien außerhalb des Browsers vorab zu generieren.

### F: Verbindung zum Server fehlgeschlagen?

1. Bestätigen, dass der Server gestartet ist
2. Überprüfen, ob Serveradresse und Port korrekt sind
3. Firewall-Einstellungen überprüfen
4. Browser-Konsole auf Fehlermeldungen überprüfen
5. Beachten Sie, dass lokale Projekte und lokale Dateien auch ohne Verbindung weiter funktionieren

### F: Wellenform-Laden ist langsam?

1. Bei großen Wellenformdateien erfordert der erste Ladevorgang Download und Dekomprimierung
2. Das System speichert geladene Daten automatisch zwischen
3. Nachfolgende Zugriffe sind schneller

### F: Wie speichere ich meinen Arbeitszustand?

Verwenden Sie die Funktion **File → Save Session**, um alle aktuellen Fenster und Einstellungen zu speichern, und stellen Sie sie beim nächsten Mal über **Restore Session** schnell wieder her.

### F: Welche Browser werden unterstützt?

- Chrome 90+
- Firefox 90+
- Safari 15+
- Edge 90+

Erfordert Unterstützung für WebGL 2.0 und WebAssembly.

## Bekannte Probleme

### Code-Qualitätsprobleme
- **Code-Struktur-Chaos**: Da hauptsächlich von KI generiert, weist der Code Wiederholungs- und Organisationsprobleme auf. Einige Funktionsimplementierungen sind übermäßig komplex mit hoher Kopplung zwischen Modulen. Dies ist ein wichtiges Problem, das aktuelle KI-Programmiermodelle und Toolchains weiterhin lösen müssen.

### Leistungsprobleme
- **Interpreter-Speicherverbrauch**: Bei großen Designs dauert das Parsing durch den Interpreter lange und verbraucht zu viel Speicher, was zu OOM-Fehlern (Out of Memory) führen kann. Es wird empfohlen, große Designs stapelweise zu verarbeiten oder den Systemspeicher zu erhöhen.
- **Web-Client-Rendering-Flüssigkeit**: WebGL2-Rendering wurde noch nicht implementiert, es wird nur Canvas2D für Wellenform-Rendering verwendet.

### Funktionsvollständigkeit
- **Unzureichende Testabdeckung**: Viele Funktionen verfügen nicht über ausreichende Tests und können eine unangemessene Behandlung von Grenzfällen aufweisen. Community-Beiträge von Testfällen und Fehlerberichten sind willkommen.

## Weitere Ressourcen

- **Web-Client-Entwicklungsdokumentation**: `web-client/README.md`
- **Server-Dokumentation**: `server/README.md`
- **API-Dokumentation**: `server/docs/API.md`

## Danksagungen

WHAT steht auf den Schultern vieler hervorragender Open-Source-Projekte. Besonderer Dank gilt:

- **[VeriSim](https://github.com/senolgulgonul/verisim)** (von senolgulgonul, GPL-2.0) — Die Simulation im Browser in WHAT geht direkt auf VeriSim zurück. Es hat als Erstes gezeigt, dass Icarus Verilog nach WebAssembly kompiliert werden und Verilog-Simulation vollständig im Browser laufen kann; WHATs WASM-Build-Skript ist von VeriSims `build.sh` adaptiert, sein Build-Patch leitet sich von VeriSims `iverilog-wasm.patch` ab, und WHATs Icarus-Fork geht von VeriSims Codebaum aus. Ohne VeriSim gäbe es die lokale Simulation von WHAT nicht.
- **[Icarus Verilog](https://github.com/steveicarus/iverilog)** (Stephen Williams und Mitwirkende, GPL-2.0) — die Kompilier- und Simulations-Engine im Kern von WHAT.
- **[Verilator](https://www.veripool.org/verilator/)** (Wilson Snyder und Mitwirkende, LGPL-3.0 / Artistic License 2.0) — Simulation und Wellenform-Erzeugung für das Verilator-Backend, von [YoWASP](https://yowasp.org/) für den Browser paketiert.
- **[LLVM / Clang](https://llvm.org/)** (Apache License 2.0 with LLVM exception) — die von YoWASP paketierte riscv-clang-Toolchain, die die Demo-Firmware und den C++-Code der Verilator-Modelle baut.
- **[Emscripten](https://emscripten.org/)** (MIT) — die Toolchain, die Icarus und den Wellenform-Kern nach WebAssembly bringt.
- **[TCC](https://bellard.org/tcc/)** (Fabrice Bellard, LGPL) und sein RISC-V-Port [tcc-riscv32](https://github.com/sellicott/tcc-riscv32) — Firmware-Kompilierung für die Demo-Projekte.
- **[zstd](https://github.com/facebook/zstd)** (Meta, BSD-3-Clause) — das Kompressionsformat der KDB-Dateien.
- **[PicoRV32](https://github.com/YosysHQ/picorv32)** (Claire Xenia Wolf, ISC) — der in der picorv32-hello-Demo mitgelieferte CPU-Kern.

## Lizenz

MIT License
