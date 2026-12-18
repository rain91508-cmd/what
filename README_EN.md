# WHAT - Web-based HDL Analysis Toolkit

[中文](README.md) | [English](README_EN.md) | [日本語](README_JA.md) | [Français](README_FR.md) | [Deutsch](README_DE.md) | [Русский](README_RU.md)

WHAT is a web-based HDL (Hardware Description Language) code and waveform analysis tool. It can also compile and simulate Verilog projects entirely in the browser — no server or local toolchain installation required.

## Project Motivation

The original motivation for this project was to test the capabilities of AI-assisted programming. As a hardware engineer, I often need to view both source code and simulation waveforms simultaneously for debugging and analysis. However, there is a lack of open-source tools on the market that can tightly integrate source code and waveforms. Commercial tools are expensive and inflexible, while existing open-source solutions are often fragmented and cannot form a complete workflow.

Therefore, I conceived the idea of using AI to develop an analysis tool that fits my usage habits. Surprisingly, the main code of this project was entirely written by AI—from architectural design to specific implementation, from interface layout to functional logic. The main feature development took about 2 weeks, and subsequent bug fixes and functional architecture optimization took another 2 weeks. Such development efficiency is unimaginable in traditional programming models, fully demonstrating the leap in AI programming efficiency.

Special thanks to:
- **Trae IDE** for providing an excellent development environment and free AI computing power support
- **Doubao-seed-2.0**, **Kimi K2.5**, **GLM-5** and other large models for providing powerful code generation capabilities
- **Muse** (Meta's personal AI agent) for developing the local simulation, project management, shell terminal, and block diagram features, together with their automated regression test suites

## Features

### Local Simulation and Project Management
- **In-browser Compile and Simulate**: Icarus Verilog compiled to WebAssembly (preprocessor, compiler, and the vvp runtime) compiles and simulates Verilog projects entirely on the page; simulation emits FST directly into the waveform view
- **KDB Generation While Compiling**: A custom Icarus target (`tgt-kdb`) produces a KDB with driver information during compilation, so hierarchy browsing, source jumps, driver tracing, and value back-annotation all work on locally compiled designs
- **Project Management**: Create, open, close, import, and export (zip) projects stored in the browser's local storage (OPFS); no server is involved
- **File Explorer**: A true project explorer — full file/folder create, rename, and delete, per-language source tabs, a read-only hex viewer for binary files, and a project manifest (top module, file order) that stays the compile truth
- **Makefile Support**: When a project has a Makefile, the Compile and Simulate buttons delegate to it; otherwise sources are compiled directly in manifest order
- **Demo Projects**: Ready-to-run examples (including a PicoRV32 SoC that compiles C firmware and boots it on the CPU) can be downloaded from the deployed site and imported with one click

### Built-in Shell Terminal
- **Real Shell in the Browser**: A BusyBox `ash` terminal (WASI) working directly on the project files, with persistent storage
- **Toolchain Builtins**: `iverilog` and `vvp` run as shell commands; TCC cross-compilers for RISC-V 32/64 build firmware; an `elf2hex` builtin converts ELF files to `$readmemh` images
- **Make Support**: A `make` driver runs project Makefiles in the shell, the same files the Compile/Simulate buttons use
- **Scripting**: A `js` builtin runs JavaScript in the shell for small automation tasks

### Source Code Analysis
- **Verilog/SystemVerilog Support**: Complete syntax highlighting and code folding
- **Design Hierarchy Browsing**: Visual display of module instantiation hierarchy
- **Smart Code Navigation**: Support for definition jumping, driver tracing, and load tracing
- **Signal Path Tracing**: Trace a signal's complete driver/load paths across module boundaries in the Trace tab, with flop boundaries and loop detection
- **Bookmark Function**: Quickly mark and jump to key code locations
- **Navigation History**: Support for forward/backward browsing of code locations
- **Signal Value Expansion Display**: View signal values at current cursor time directly in source code, supporting multi-radix display

### Waveform Analysis
- **FST Waveform File Support**: High-performance reading of large waveform files
- **Local Waveforms Without a Server**: Open FST files from your computer or by URL; waveform data is served by an in-browser engine, no connection required
- **Multi-signal Display**: Support for signal grouping management and custom column widths
- **Flexible Zoom and Pan**: Mouse wheel zoom, drag pan, full-screen fit
- **Cursor Operation**: Click to set cursor position, precisely view signal values
- **Value Search Function**: Support for binary, hexadecimal, octal and other format pattern searches
- **Search History**: Save search history for quick repeated searches
- **Table View**: View signal values in tabular format for specific time ranges, supporting multi-radix display, metadata filtering, and pagination
- **Fresh Data After Re-simulation**: Re-running a simulation refreshes the open waveform in place — same signals, new data, at every zoom level

### Block Diagram
- **Module Block Diagrams**: Draw a module and its sub-blocks as connected blocks, with bus grouping and one wire per bus-to-bus connection
- **Manual Wire Routing**: Orthogonal routing with draggable turn knobs, segment sliding, crossing hops, and magnetic snap
- **Diagram Editing**: Extend a block's connections from its IOs, hide/show sub-block subtrees, and export the diagram to draw.io or SVG

### RISC-V Debugger
- **Source-level debugging in the browser**: step firmware on any RISC-V design that implements the debug contract (the PicoRV32 SoC is the reference example) — no server, no external GDB/OpenOCD; batch Simulate never loads debug code
- **Breakpoints and watchpoint**: up to 32 enabled hardware breakpoints (define freely; enabling a 33rd is refused naming the limit), one write watchpoint, step and step-over
- **Inspect and modify**: registers, memory, disassembly (tracks the PC by default), and call stack; waveform snapshot on halt is checked by default (single-step pauses do not snapshot), and UART output appears in the Simulate message tab
- **Generic contract**: the debugger is not tied to one CPU core — a design connects through `soc_tb.dbg_*` alias wires at the testbench top level (the register file is the one exception: `soc_tb.cpu.cpuregs[0..31]`); an ELF with DWARF gives source-level, symbols only function-level, neither address-only. See the [debug contract](docs/debug-contract.md) and the [adaptation guide](docs/adapt-a-riscv-core.md)

### Integration Features
- **Source-Waveform Linkage**: Double-click a signal in the code to view its driver source
- **Design Browser**: Quickly add signals to the waveform window from the module hierarchy tree
- **Session Management**: Save and restore complete working states
- **Multi-tab Support**: Open multiple source code, waveform, table, diagram, and shell windows simultaneously
- **Static Deployment**: The web client can be served as plain static files (e.g. GitHub Pages); server-hosted designs and downloadable demo projects are offered from a static index

## System Architecture

```
┌─────────────────────────────────────────────────────────────────┐
│                     User Workflow                               │
├─────────────────────────────────────────────────────────────────┤
│                                                                 │
│   Verilog/SV Source Files                                       │
│        │                                                        │
│        ↓                                                        │
│   ┌─────────────┐                                               │
│   │ Interpreter │  → Generate KDB file (Knowledge Database)     │
│   └─────────────┘                                               │
│        │                                                        │
│        ↓                                                        │
│   ┌─────────────┐     ┌─────────────┐                          │
│   │   Server    │ ←→  │ Web Client  │                          │
│   │  (Backend)  │     │  (Browser)  │                          │
│   └─────────────┘     └─────────────┘                          │
│        │                     │                                  │
│        ↓                     ↓                                  │
│   KDB Files             User Interface                          │
│   Waveform Files (FST)  - Code Viewer                           │
│                         - Waveform Viewer                       │
│                         - Design Browser                        │
│                                                                 │
│   Local mode (no server): the Web Client also hosts the whole   │
│   flow in the browser — projects live in OPFS, Icarus Verilog   │
│   (WebAssembly) compiles them and generates the KDB, vvp runs   │
│   the simulation, and an in-page wave engine serves the FST.    │
│                                                                 │
└─────────────────────────────────────────────────────────────────┘
```

## System Components

| Component | Directory | Function |
|-----------|-----------|----------|
| Interpreter | `interpreter/` | Parse Verilog/SV source code, generate KDB knowledge database |
| Server | `server/` | Provide HTTP API, serve KDB and waveform files |
| Web Client | `web-client/` | Browser frontend interface, code and waveform viewing, local projects and simulation |
| In-browser Toolchain | `web-client/public/` | Icarus Verilog, TCC, and the shell runtime, compiled to WebAssembly |

## Quick Start

### Just Open the Page (no installation)

The fastest way to use WHAT is the deployed web client: **https://what.chenp.eu.org**

Everything runs in your browser:

- **Local projects**: create or import a Verilog project, edit, compile, and simulate it in the page (see 4.3.6) — or download one of the bundled demo projects from the open dialog and run it directly
- **Local waveforms**: open an FST file from your computer (File → Open Local Waveform) and analyze it without any server
- **Server-hosted designs**: optionally connect to a WHAT server (see below) to browse its KDB and waveform files

### Self-hosting

#### Requirements

- **Node.js** 18+ (for Web Client)
- **Rust** (for Server)
- **CMake** + **C++ Compiler** (for Interpreter)
- **Surelog** (for Interpreter, parsing SystemVerilog)

#### Startup Steps

1. **Start Server**
   ```bash
   cd server
   cargo run --release -- --kdb-dir /path/to/kdb --wave-dir /path/to/waves --port 8080
   ```

2. **Start Web Client**
   ```bash
   cd web-client
   npm install
   npm run dev
   ```

3. **Access Interface**
   
   Open browser and visit `http://localhost:3000`

The built web client (`web-client/dist`) is plain static files and can also be hosted on any static file service; in that mode it reads a static index of KDB/waveform files and downloadable projects instead of talking to a server API.

## User Guide

### 4.1 Interpreter

Interpreter is used to parse Verilog/SystemVerilog source code and generate KDB (Knowledge Database) files. KDB files contain:
- Module definitions and instantiation hierarchy
- Signal declarations and connection relationships
- Driver/Load tracing information

#### 4.1.1 Requirements

- **Ubuntu 22.04+** or **WSL2 (Ubuntu)**
- **CMake** 3.20+
- **GCC/G++** 11+ or **Clang** 14+
- **Protocol Buffers** (protobuf)
- **zstd** (optional, for compression)

#### 4.1.2 Install Dependencies

Install compilation dependencies on Ubuntu/WSL:

```bash
# Update package list
sudo apt-get update

# Install basic compilation tools
sudo apt-get install -y build-essential cmake git

# Install Protocol Buffers
sudo apt-get install -y protobuf-compiler libprotobuf-dev

# Install zstd (optional, for compression)
sudo apt-get install -y libzstd-dev

# Install other dependencies
sudo apt-get install -y python3 python3-pip pkg-config
```

#### 4.1.3 Compilation

**Step 1: Clone Repository**
```bash
cd /path/to/your/workspace
git clone <repository-url>
cd webhwd
```

**Step 2: Install Dependencies**
```bash
# Update package list
sudo apt-get update

# Install basic compilation tools
sudo apt-get install -y build-essential cmake git

# Install Protocol Buffers
sudo apt-get install -y protobuf-compiler libprotobuf-dev

# Install zstd (optional, for compression)
sudo apt-get install -y libzstd-dev
```

**Step 3: Compile Project**
```bash
# Run compilation script
./build.sh
```

Compilation notes:
- The compilation script will automatically download and compile Surelog (SystemVerilog parser)
- First compilation may take 10-20 minutes (depending on machine performance)
- Compilation results are cached, subsequent compilations will be faster
- After compilation, executables are located at:
  - `build_new/interpreter/hwda_interpreter`
  - `build_new/interpreter/kdb_viewer`

**Step 4: Verify Installation**
```bash
# Check if interpreter is available
./build_new/interpreter/hwda_interpreter --help

# Check if kdb_viewer is available
./build_new/interpreter/kdb_viewer --help
```

#### 4.1.4 Basic Usage

**Parse Verilog file to generate KDB:**

```bash
# Basic usage
./build_new/interpreter/hwda_interpreter design.v --output design.kdb

# Specify top module
./build_new/interpreter/hwda_interpreter design.v --output design.kdb -top top_module

# Add include path
./build_new/interpreter/hwda_interpreter design.v --output design.kdb +incdir+./include

# Use verbose mode to view detailed logs
./build_new/interpreter/hwda_interpreter design.v --output design.kdb --verbose
```

**Common Options:**

| Option | Description |
|--------|-------------|
| `-o, --output <path>` | Specify output KDB file path (default: design.kdb) |
| `-top <module>` | Specify top module |
| `+incdir+<dir>` | Add include path |
| `-y <path>` | Add library directory |
| `-v <file>` | Add library file |
| `-D<name>=<value>` | Define macro |
| `-z, --compress` | Enable compression (enabled by default) |
| `-Z, --no-compress` | Disable compression |
| `-V, --verbose` | Show detailed debug information |
| `-h, --help` | Show help information |

#### 4.1.5 View KDB Files

Use kdb_viewer tool to view generated KDB file contents:

```bash
# View KDB file information
./build_new/interpreter/kdb_viewer design.kdb

# List all modules
./build_new/interpreter/kdb_viewer design.kdb --modules

# List all signals
./build_new/interpreter/kdb_viewer design.kdb --signals

# View specific signal driver information
./build_new/interpreter/kdb_viewer design.kdb --driver work@top.signal_name

# Output in JSON format
./build_new/interpreter/kdb_viewer design.kdb --json
```

#### 4.1.6 KDB File Format

KDB (Knowledge Database) is a custom binary format containing:

- **Module Information**: Module definitions, instantiation hierarchy, parameters
- **Signal Information**: Signal declarations, bit widths, types (wire/reg/parameter, etc.)
- **Connection Relationships**: Signal driver and load information
- **Source Code Locations**: File names, line numbers for jumping to source code

KDB files use Protocol Buffers serialization and optionally use zstd compression.

#### 4.1.7 Usage Example

```bash
# Parse Verilog file to generate KDB
./build_new/interpreter/hwda_interpreter tests/simple.v --output tests/simple.kdb

# View generated KDB file information
./build_new/interpreter/kdb_viewer tests/simple.kdb

# View specific signal driver information
./build_new/interpreter/kdb_viewer tests/simple.kdb --driver work@top.sum
```

For detailed usage instructions, please refer to `interpreter/README.md`.

### 4.2 Server

Server provides HTTP API for:
- Serving KDB files
- Serving waveform files (FST format)
- Providing signal search and query interfaces
- Supporting two FST reading backends: fstapi (default) and fst-reader

#### 4.2.1 Requirements

**Windows:**
- **Rust** 1.70+ (installed via rustup)
- **LLVM/Clang** (for fst-reader backend bindgen)
- **vcpkg** (for managing C++ dependencies)

**Ubuntu/WSL:**
- **Rust** 1.70+ 
- **LLVM/Clang** 
- **pkg-config**
- **libzstd-dev** (optional, for compression)

#### 4.2.2 Windows Compilation Steps

1. **Install Rust**
   ```powershell
   # Install via rustup
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   # Or download installer from https://rustup.rs/
   ```

2. **Install LLVM/Clang**
   - Download LLVM from https://github.com/llvm/llvm-project/releases
   - Extract to `C:\Users\<username>\Downloads\clang+llvm-<version>-x86_64-pc-windows-msvc`
   - Set environment variable: `LIBCLANG_PATH=C:\path\to\llvm\bin`

3. **Install vcpkg**
   ```powershell
   git clone https://github.com/Microsoft/vcpkg.git C:\path\to\vcpkg
   cd C:\path\to\vcpkg
   .\bootstrap-vcpkg.bat
   ```

4. **Compile Server**
   ```powershell
   cd server
   $env:VCPKG_ROOT="C:\path\to\vcpkg"
   $env:LIBCLANG_PATH="C:\path\to\llvm\bin"
   cargo build --release
   ```
   
   After compilation, the executable is located at: `target\release\hwda-server.exe`

#### 4.2.3 Ubuntu/WSL Compilation Steps

1. **Install Dependencies**
   ```bash
   sudo apt-get update
   sudo apt-get install -y build-essential pkg-config libzstd-dev
   
   # Install Rust
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   source $HOME/.cargo/env
   
   # Install LLVM/Clang
   sudo apt-get install -y llvm libclang-dev
   ```

2. **Compile Server**
   ```bash
   cd server
   cargo build --release
   ```
   
   After compilation, the executable is located at: `target/release/hwda-server`

#### 4.2.4 Basic Usage

**Start Server:**

```bash
# Basic usage (using default fstapi backend)
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --port 8080

# Use fst-reader backend
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --fst-backend fst-reader

# Enable detailed debug logs
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --log-level debug --verbose

# Clear cache on startup
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --clear-cache-on-startup

# Enable Web client static file service
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --web-dir /path/to/web-client/dist
```

**Common Options:**

| Option | Description | Default |
|--------|-------------|---------|
| `--kdb-dir <path>` | KDB file directory | `./kdb` |
| `--wave-dir <path>` | Waveform file directory | `./waves` |
| `--port <port>` | Service port | `8080` |
| `--host <host>` | Bind address | `0.0.0.0` |
| `--fst-backend <backend>` | FST reading backend (`fstapi` or `fst-reader`) | `fstapi` |
| `--log-level <level>` | Log level (`trace`, `debug`, `info`, `warn`, `error`) | `info` |
| `--verbose` | Enable detailed debug output (only effective when `log-level=debug`) | `false` |
| `--web-dir <path>` | Web client static file directory | - |
| `--clear-cache-on-startup` | Clear all caches on startup | `false` |
| `--enable-cors` | Enable CORS | `true` |
| `--cache-capacity-mb <size>` | LRU cache capacity (MB) | `512` |

**View Help:**

```bash
./hwda-server --help
```

#### 4.2.5 FST Backend Selection

Server supports two FST reading backends:

1. **fstapi** (default)
   - Uses GTKWave's libfst C library
   - Good compatibility, supports all FST features
   - Requires C++ compilation environment

2. **fst-reader** (pure Rust)
   - Pure Rust implementation, no C++ dependencies
   - Better performance, lower memory usage
   - Enable with `--fst-backend fst-reader`

**Switch Backend Example:**
```bash
# Use fstapi backend (default)
./hwda-server --wave-dir ./waves

# Use fst-reader backend
./hwda-server --wave-dir ./waves --fst-backend fst-reader
```

#### 4.2.6 API Interfaces

Server provides the following main APIs:

- `GET /api/kdb` - List all KDB files
- `GET /api/kdb/{name}/signals` - Get signal list in KDB
- `GET /api/wave` - List all waveform files
- `GET /api/wave/{name}/signals` - Get signal list in waveform file
- `GET /api/wave/{name}/lod/{lod}/tile/{start}/{span}/{count}/signals/{signal_ids}/data` - Get waveform data

For detailed API documentation, please refer to `server/docs/API.md`.

### 4.3 Web Client

#### 4.3.1 Connect to Server

Connecting to a server is **optional**. Local projects (4.3.6), local KDB files, and local waveform files all work with no connection at all. Connect only when you want to browse KDB and waveform files hosted on a WHAT server:

1. Enter the server address and port in the connection dialog
2. Default address is `localhost:8080`
3. Click "Connect" button
4. After successful connection, available KDB file list will be displayed automatically

#### 4.3.2 Load KDB and Waveform Files

**Load KDB File:**
1. Click menu **File → Open KDB** to pick from a connected server's list, **Open Local KDB** to pick a file from your computer, or **Open KDB URL** to fetch one by address; **Open Cached KDB** reopens a previously cached design
2. After loading, the module hierarchy will be displayed in the left design browser

**Load Waveform File:**
1. Click menu **File → Open Waveform** to pick from a connected server's list, **Open Local Waveform** to pick an FST file from your computer, or **Open Waveform URL** to fetch one by address
2. Or select "Use Mock Data" to use simulated data for testing

Local files are read and served entirely in the browser — nothing is uploaded.

#### 4.3.3 Design Browser

The design browser is located in the left panel, displaying the design hierarchy:

- **Module Tree**: Display top-level modules and submodule instances
- **Signal List**: After selecting a module, display all signals of that module
- **Search Function**: Enter signal name or module name in the search box to filter

**Operation Methods:**
- Click module: Display signals of that module in the signal list
- Double-click module: Open the source code of that module
- Double-click signal: Add signal to current waveform window
- Right-click menu: More operation options

#### 4.3.4 Source Code Window

The source code window is used to view Verilog/SystemVerilog code:

**Basic Functions:**
- Syntax highlighting
- Code folding (module, always, begin-end blocks)
- Line number display

**Driver Tracing:**
1. Click signal name in the code
2. Select "Find Drivers" in the popup menu
3. Tracing results will be displayed in the message window at the bottom
4. Double-click tracing results to jump to corresponding source code location

**Signal Path Tracing:**
- The Trace tab follows a signal's complete driver and load paths across module boundaries, not just the first hop
- Paths stop at flop boundaries, and loops in the path are detected and marked
- In a live project source tab, double-clicking a signal word traces it against the compiled snapshot, even after further edits (line numbers are re-calibrated)

**Bookmark Function:**
- Click menu **Navigate → Add Bookmark** to add bookmark
- Bookmarks are displayed in the bookmark panel on the right
- Double-click bookmark to quickly jump to corresponding code location

**Navigation History:**
- Toolbar ← → buttons for forward/backward navigation
- Support cross-file navigation history

**Signal Value Expansion Display:**
- Click the expand icon (▶) on the left side of the code line to expand and display all signal values on that line at the current cursor time
- After expansion, signal name, current value, bit width, and other information are displayed
- Supports multi-radix display (binary, hexadecimal, etc.), automatically inherits display format settings from the waveform window
- Click the expand icon again to collapse the display
- Expansion state is automatically saved and restored when switching tabs

#### 4.3.5 Waveform Window

The waveform window is used to view simulation waveforms:

**Signal Management:**
- Drag signals from design browser to waveform window
- Double-click signals in design browser to add to waveform
- Use signal grouping function to organize signals
- Right-click signals to delete or move

**View Operations:**
- **Zoom**: Click and drag upward with left mouse button to zoom in, downward to zoom out; or use toolbar +/- buttons
- **Pan**: Drag ruler area
- **Area Zoom**: Click and drag left/right with left mouse button to select area
- **Full Screen**: Click toolbar "Fit" button
- **Cursor Operation**: Click waveform to set cursor position

**Value Search:**
1. Click toolbar "Search" button
2. Enter value to search (supports binary, hexadecimal, etc.)
3. Search results will be highlighted

**Time Display:**
- Toolbar displays current cursor position time
- Can manually enter time value to jump to specified position

**Multi-window Support:**
- Click "+" button to add new waveform window
- Each window can display different signal combinations
- Support multiple source code windows open simultaneously

#### 4.3.6 Local Projects

A project is a self-contained Verilog workspace stored in your browser (OPFS). While a project is open, server KDB/waveform loading is disabled so local and server data never mix.

**Project Operations:**
- **Project → New Project**: Create an empty project
- **Project → Open Project**: Reopen a project stored in the browser; its open tabs and waveform setup are restored as you left them
- **Project → Import Project**: Import a project zip (for example one of the demo projects offered on the deployed site)
- **Project → Export Project**: Download the project as a zip
- **Project → Close Project**: Close the project (you are prompted about unsaved edits); its KDB and waveform are unloaded
- **Project → Project Settings**: Edit the manifest — project name, top module, and the source file list; the file order in the manifest is the compile order

**File Explorer:**
- The Files panel is a full explorer: create, rename, and delete files and folders; changes sync to the manifest automatically
- Text files open in source tabs; binary files (e.g. `.elf`, `.o`) open in a read-only paged hex viewer
- Renaming a source tab's title renames the project file

**Compile and Simulate:**
- Click the toolbar **Compile** button (or Project → Compile): the design is compiled in the browser and a KDB with driver information is generated, so the design browser, source jumps, and driver tracing work immediately
- Click **Simulate**: the simulation runs in the browser and the resulting FST opens in the waveform view; re-simulating after an edit refreshes the open waveform in place with the new data
- If the project has a Makefile, both buttons delegate to its `compile` / `sim` targets (a stale indicator tracks edits since the last build, and Simulate rebuilds only when sources changed)
- Compile and Simulate output streams live into their own message tabs; **Stop** halts a running build or simulation

#### 4.3.7 Shell Terminal

Click the "+" button in the toolbar and select "Shell" to open a terminal tab:

- A BusyBox `ash` shell working directly on the open project's files (changes persist with the project)
- `iverilog` and `vvp` are available as ordinary commands, so you can compile and simulate by hand with exactly the toolchain the buttons use
- `tcc32` / `tcc64` cross-compile C firmware for RISC-V; `elf2hex` converts an ELF file to a `$readmemh` image
- `make` runs the project's Makefile
- `js` evaluates JavaScript for small scripting tasks
- Toolchain programs download in the background shortly after the page loads; a command that needs one waits for its download to finish

#### 4.3.8 Block Diagram

Click the "+" button in the toolbar and select "Diagram" to open a block diagram tab:

- Pick a module to draw it as a block; extending through an IO draws the connected module and the wire between them (or use Draw-all to draw every module a block connects to)
- Bus connections draw as a single bus wire with a bus companion node; wire labels ride the drawn path
- Route wires by hand: double-click a wire segment to add turn knobs, drag segments and knobs to reroute, drag a knob onto another to snap; routes follow their blocks when blocks move
- The sub-block panel lists the selected block's sub-blocks — hide or show a whole subtree and its wires, or draw an undrawn sub-block
- Export the diagram to draw.io or SVG from the right-click menu; diagrams persist with the session

#### 4.3.9 Table View

The table view displays signal values in a tabular format for a specific time range, suitable for viewing and analyzing signal states:

**Creating Table View:**
- Click the "+" button in the toolbar and select "Table" to create a new table view
- When creating a table view while a waveform window is active, it automatically inherits:
  - Current waveform window's time range (View Start / View End)
  - All signals from expanded groups
  - Display format (Radix) for each signal
  - Signal prefix settings

**Signal Management:**
- Drag signals from design browser to table view
- Double-click signals in design browser to add to table
- Click the "×" button in column header to delete signal
- Drag column headers to reorder signals

**Time Range Settings:**
- Set time range in the "Start" and "Span" input boxes in the toolbar
- Click "Apply" button to apply new time range and fetch data
- Supports pagination, use "Previous" and "Next" buttons to navigate
- Click "Continue" button to fetch more data (if available)

**Display Format Settings:**
- Click the dropdown arrow in column header to open format selection menu
- Supports Binary (BIN), Octal (OCT), Decimal (DEC), Hexadecimal (HEX) display
- Each signal column can be set independently

**Metadata Filtering:**
- Filter by signal value characteristics: X state, Z state, mixed state, transition, toggle
- Multiple filter conditions are combined with "OR" logic

**Column Filtering:**
- Enter filter conditions in the input box of column header
- Supports hexadecimal value filtering (e.g., `0x1a`)

#### 4.3.10 Message Window

The message window is located at the bottom panel. Its views are tabs on a strip — when they do not all fit, the rest spill into an overflow menu, and tabs can be dragged to reorder:

- **Messages**: Display operation results and error information
- **Compile / Simulate**: Live-streamed output of the current project's build and simulation runs
- **Drivers / Loads / Trace**: Driver tracing, load tracing, and signal path tracing results
- **Bookmarks**: The bookmark list
- **Download Progress**: Waveform downloads report their progress here
- **Double-click Jump**: Double-click a tracing result or a compile message to jump to the corresponding code — the jump reuses the file's already-open tab

#### 4.3.11 Session Management

**Save Session:**
1. Click menu **File → Save Session**
2. Enter Session name
3. Saved content includes:
   - Server connection information
   - Currently loaded KDB and waveform files
   - All open source code windows
   - All open waveform windows (including signal lists)
   - All open table views (including signal lists and time ranges)
   - Bookmarks

**Restore Session:**
1. Click menu **File → Restore Session**
2. Select saved Session from the list
3. System will automatically:
   - Connect to server
   - Load KDB and waveform files
   - Restore all windows and bookmarks

**Manage Session:**
- Can delete unwanted Sessions in save/restore dialog
- Support searching saved Sessions
- Session data is stored in browser LocalStorage
- Sessions apply to server/local-file work; an open project keeps its own state in the project instead (the session menu items are disabled while a project is open)

#### 4.3.12 Menu Bar

| Menu | Function |
|------|----------|
| **File** | |
| Connect / Disconnect | Connect to or disconnect from a server |
| Open KDB | Open a KDB from the connected server's list |
| Open Cached KDB | Reopen a previously cached KDB |
| Open KDB URL | Open a KDB by URL |
| Open Local KDB | Open a KDB file from your computer |
| Open Waveform | Open a waveform from the connected server's list |
| Open Local Waveform | Open an FST file from your computer |
| Open Waveform URL | Open a waveform by URL |
| Close KDB | Close current KDB |
| Close Waveform | Close current waveform |
| Save Session | Save current working state |
| Restore Session | Restore saved working state |
| **Project** | |
| New Project | Create a new local project |
| Open Project | Open a project stored in the browser |
| Import Project | Import a project from a zip file |
| Compile | Compile the open project in the browser |
| Simulate | Simulate the open project in the browser |
| Stop | Stop the running compile or simulation |
| Project Settings | Edit the project manifest |
| Export Project | Download the project as a zip file |
| Close Project | Close the open project |
| **View** | |
| Zoom In | Zoom in waveform timeline |
| Zoom Out | Zoom out waveform timeline |
| Zoom Full | Fit waveform to window width |
| Language | Switch the interface language |
| **Navigate** | |
| History Back | Navigate to previous code location |
| History Forward | Navigate to next code location |
| Add Bookmark | Add bookmark to current location |
| Find Driver | Find driver source of selected signal (need to select signal in code) |
| Find Definition | Find definition of selected instance (need to select instance in code) |
| **Waveform** | |
| Add Signal | Add signal to waveform window (need to double-click signal in Signal Panel) |
| Remove Signal | Remove signal from waveform window |
| OPFS Cache | Toggle OPFS cache switch |
| Memory Cache | Toggle memory cache switch |
| Prefetch | Toggle tile prefetch (requires OPFS + Memory cache) |
| **Help** | |
| KDB Debug Tool | Open KDB debug tool |
| About | Open project GitHub page |

#### 4.3.13 Toolbar

The toolbar groups its buttons by task (all icons are stroke-style SVG):

| Button | Function |
|--------|----------|
| Connect | Connect to server (shows connection state) |
| Open KDB / Open Waveform | Open a server-hosted KDB or waveform |
| New Project / Open Project / Close Project | Manage the local project |
| Compile / Simulate / Stop | Build and run the open project (Stop is always available while a run is active) |
| Zoom In / Zoom Out / Zoom Full | Adjust the waveform view |
| Display unit + Start / Cursor fields | Show and edit the viewport start and cursor position in the chosen time unit (Enter confirms) |
| Search | Search signal values, forward and backward |
| + (Add Tab) | Add a Source, Waveform, Table, Diagram, or Shell tab |
| Add Bookmark | Add bookmark to current location |
| Refresh Check / Auto Check | Re-check or automatically check for updated files |
| ← / → | Navigate back / forward through code locations |

#### 4.3.14 RISC-V Debugger

For a project implementing the [debug contract](docs/debug-contract.md) (e.g. the PicoRV32 example), click **Compile** first, then start **Debug** and pick the design `.vvp` and firmware ELF (defaults come from the project's compile outputs). The session pauses at entry (the ELF `e_entry`, or reset-halt without a usable ELF); the debug tab shows source and disassembly side by side with Registers / Call Stack / Breakpoints / Memory / Watchpoint tabs below, and the dividers are adjustable.

- **Run / Halt / Resume / Step / Step Over**: run, pause, continue, step one instruction, step over a call; step-over needs a free breakpoint slot and is refused honestly — displacing no user breakpoint — when all 32 slots hold enabled breakpoints
- **Breakpoints**: define them in source or disassembly, freely, but at most 32 enabled; enabling a 33rd is refused naming the limit. The entry breakpoint uses one slot unless an enabled user breakpoint at `e_entry` covers it; with 32 enabled non-entry breakpoints, entry falls back to reset-halt
- **Watchpoint**: one, write-only, word-aligned byte-lane-0 writes only
- **Registers / memory / call stack**: inspect and edit registers and memory while paused; PC writes are refused, never silently ignored, and CSR writes return `cmderr=2`
- **Waveform snapshot**: checked by default — every pause except single-step snapshots the waveform up to the halt; the toggle is live, and enabling it while paused snapshots the current pause immediately
- **UART output**: appears in the Simulate message tab, not in the debug tab

To adapt your own RISC-V core, see the [adaptation guide](docs/adapt-a-riscv-core.md): declare `soc_tb.dbg_*` alias wires at the testbench top level and assign them from your core instance; the single exception is the register file, which must be `soc_tb.cpu.cpuregs[0..31]`. The shipped simulator binaries (`vvp` and `dbg_vpi.wasm`) are GPL-2.0; the web client and debug-host modules are MIT.

## FAQ

### Q: Do I need a server or a local toolchain to simulate my design?

No. Open the web client, create or import a project (Project menu), and use Compile and Simulate — Icarus Verilog runs in the browser as WebAssembly, and the project lives in your browser's local storage. A server is only needed to browse KDB/waveform files that a WHAT server hosts, and the Interpreter only to pre-generate KDB files outside the browser.

### Q: Connection to server failed?

1. Confirm Server is started
2. Check if server address and port are correct
3. Check firewall settings
4. View browser console for error messages
5. Note that local projects and local files keep working without a connection

### Q: Waveform loading is slow?

1. When waveform file is large, first load requires download and decompression
2. System will automatically cache loaded data
3. Subsequent access will be faster

### Q: How to save my working state?

Use **File → Save Session** function to save all current windows and settings, then quickly restore via **Restore Session** next time.

### Q: Which browsers are supported?

- Chrome 90+
- Firefox 90+
- Safari 15+
- Edge 90+

Requires WebGL 2.0 and WebAssembly support.

## Known Issues

### Code Quality Issues
- **Code Structure Chaos**: Since mainly generated by AI, code has repetition and organization issues. Some function implementations are overly complex with high coupling between modules. This is an important issue that current AI programming models and toolchains need to continue solving.

### Performance Issues
- **Interpreter Memory Consumption**: For large designs, Interpreter parsing takes a long time and consumes too much memory, may cause OOM (Out of Memory) errors. Recommend processing large designs in batches or increasing system memory.
- **Web Client Rendering Smoothness**: WebGL2 rendering has not been implemented yet, only using Canvas2D for waveform rendering.

### Function Completeness
- **Insufficient Test Coverage**: Many functions lack sufficient testing, may have improper boundary case handling. Welcome community contributions of test cases and bug reports.

## More Resources

- **Web Client Development Docs**: `web-client/README.md`
- **Server Docs**: `server/README.md`
- **API Docs**: `server/docs/API.md`

## Acknowledgements

WHAT stands on the shoulders of many excellent open-source projects. Special thanks to:

- **[VeriSim](https://github.com/senolgulgonul/verisim)** (by senolgulgonul, GPL-2.0) — WHAT's in-browser simulation descends directly from VeriSim. It first proved that Icarus Verilog can be compiled to WebAssembly and run Verilog simulation entirely in the browser; WHAT's WASM build script is adapted from VeriSim's `build.sh`, its build patch derives from VeriSim's `iverilog-wasm.patch`, and WHAT's Icarus fork starts from VeriSim's tree. Without VeriSim, WHAT's local simulation would not exist.
- **[Icarus Verilog](https://github.com/steveicarus/iverilog)** (Stephen Williams and contributors, GPL-2.0) — the compile and simulation engine at WHAT's core.
- **[Verilator](https://www.veripool.org/verilator/)** (Wilson Snyder and contributors, LGPL-3.0 / Artistic License 2.0) — simulation and waveform generation for the Verilator backend, packaged for the browser by [YoWASP](https://yowasp.org/).
- **[LLVM / Clang](https://llvm.org/)** (Apache License 2.0 with LLVM exception) — the riscv-clang toolchain, packaged by YoWASP, which builds the demo firmware and the Verilator models' C++.
- **[Emscripten](https://emscripten.org/)** (MIT) — the toolchain that brings Icarus and the waveform core to WebAssembly.
- **[TCC](https://bellard.org/tcc/)** (Fabrice Bellard, LGPL) and its RISC-V port [tcc-riscv32](https://github.com/sellicott/tcc-riscv32) — firmware compilation for the demo projects.
- **[zstd](https://github.com/facebook/zstd)** (Meta, BSD-3-Clause) — the compression format of KDB files.
- **[PicoRV32](https://github.com/YosysHQ/picorv32)** (Claire Xenia Wolf, ISC) — the CPU core vendored in the picorv32-hello demo.

## License

MIT License
