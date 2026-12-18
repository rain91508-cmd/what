# WHAT - Web-based HDL Analysis Toolkit

[中文](README.md) | [English](README_EN.md) | [日本語](README_JA.md) | [Français](README_FR.md) | [Deutsch](README_DE.md) | [Русский](README_RU.md)

WHAT 是一款基于 Web 的 HDL（硬件描述语言）代码和波形分析工具。它还能完全在浏览器中编译和仿真 Verilog 项目——无需服务器，也无需安装本地工具链。

## 项目动机

本项目最初的动机是测试 AI 辅助编程的能力。作为一名硬件工程师，在日常工作中经常需要同时查看源代码和仿真波形来进行调试分析，但市面上缺乏一款开源的、能够将源码和波形紧密结合的分析工具。商业工具价格昂贵且不够灵活，而现有的开源方案往往功能分散，无法形成完整的工作流。

因此，我萌生了利用 AI 开发一款符合自己使用习惯的分析工具的想法。令人惊讶的是，这个项目的主要代码全部由 AI 编写完成——从主体架构设计到具体实现，从界面布局到功能逻辑。主要功能开发耗时约 2 周，后续的 bug 修复和功能架构优化又花费了约 2 周时间。这样的开发效率在传统编程模式下是难以想象的，充分展示了 AI 编程效率的飞跃式提升。

在此特别感谢：
- **Trae IDE** 提供优秀的开发环境和免费的 AI 算力支持
- **Doubao-seed-2.0**、**Kimi K2.5**、**GLM-5** 等大模型提供强大的代码生成能力
- **Muse**（Meta 的个人 AI 智能体）开发了本地仿真、项目管理、Shell 终端和框图功能，以及配套的自动化回归测试套件

## 功能特点

### 本地仿真与项目管理
- **浏览器内编译与仿真**：Icarus Verilog 被编译为 WebAssembly（预处理器、编译器和 vvp 运行时），完全在页面中编译和仿真 Verilog 项目；仿真直接生成 FST 并载入波形视图
- **编译时生成 KDB**：定制的 Icarus 目标（`tgt-kdb`）在编译过程中生成带驱动信息的 KDB，因此层次浏览、源码跳转、驱动追踪和信号值回标都能用于本地编译的设计
- **项目管理**：创建、打开、关闭、导入和导出（zip）存储在浏览器本地存储（OPFS）中的项目；全程不涉及服务器
- **文件浏览器**：真正的项目文件管理器——完整的文件/文件夹新建、重命名和删除，按语言分开的源码标签页，二进制文件只读十六进制查看器，以及作为编译依据的项目清单（顶层模块、文件顺序）
- **Makefile 支持**：项目带有 Makefile 时，Compile 和 Simulate 按钮会委托给它执行；否则按清单顺序直接编译源文件
- **示例项目**：可直接运行的示例（包括一个 PicoRV32 SoC：编译 C 固件并在 CPU 上启动）可从部署站点下载，一键导入

### 内置 Shell 终端
- **浏览器中的真实 Shell**：BusyBox `ash` 终端（WASI），直接操作项目文件，存储持久化
- **工具链内置命令**：`iverilog` 和 `vvp` 作为 shell 命令运行；面向 RISC-V 32/64 的 TCC 交叉编译器可构建固件；`elf2hex` 内置命令把 ELF 文件转换为 `$readmemh` 镜像
- **Make 支持**：`make` 驱动在 shell 中运行项目 Makefile，与 Compile/Simulate 按钮使用同一批文件
- **脚本能力**：`js` 内置命令在 shell 中运行 JavaScript，适合小型自动化任务

### 源代码分析
- **Verilog/SystemVerilog 支持**：完整的语法高亮和代码折叠
- **设计层次浏览**：可视化展示模块实例化层次结构
- **智能代码导航**：支持定义跳转、驱动追踪、负载追踪
- **信号路径追踪**：在 Trace 标签页中跨模块边界追踪信号的完整驱动/负载路径，带触发器边界和环路检测
- **书签功能**：快速标记和跳转到关键代码位置
- **导航历史**：支持前进/后退浏览代码位置
- **信号值展开显示**：在源代码中直接查看信号在当前光标时间的值，支持多进制显示

### 波形分析
- **FST 波形文件支持**：高性能读取大型波形文件
- **无需服务器的本地波形**：从本机或 URL 打开 FST 文件；波形数据由浏览器内引擎提供，无需任何连接
- **多信号同时显示**：支持信号分组管理和自定义列宽
- **灵活的缩放和平移**：鼠标滚轮缩放、拖拽平移、全屏适配
- **光标操作**：点击设置光标位置，精确查看信号值
- **值搜索功能**：支持二进制、十六进制、八进制等多种格式的模式搜索
- **历史搜索**：保存搜索历史，快速重复搜索
- **表格视图 (TableView)**：以表格形式查看特定时间范围内信号的值，支持多进制显示、元数据过滤和分页浏览
- **重新仿真后数据自动刷新**：再次运行仿真会原地刷新已打开的波形——信号不变，数据更新，覆盖所有缩放级别

### 框图
- **模块框图**：将模块及其子模块绘制为相连的框，带总线分组，总线到总线的连接只画一根总线
- **手动连线布线**：正交布线，带可拖动的拐点旋钮、线段滑动、交叉跳线和磁吸对齐
- **框图编辑**：从模块的 IO 扩展其连接，隐藏/显示子模块子树，并导出为 draw.io 或 SVG

### RISC-V 调试器
- **浏览器内源码级调试**：对实现调试契约的 RISC-V 设计（参考示例为 PicoRV32 SoC），可在浏览器中单步执行固件——无需服务器，也无需外部 GDB/OpenOCD；批处理 Simulate 从不加载调试代码
- **断点与观察点**：最多 32 个启用的硬件断点（可自由定义，启用第 33 个会被拒绝并说明上限）、1 个写观察点、单步与单步跳过（step-over）
- **检查与修改**：寄存器、内存、反汇编（默认跟随 PC）和调用栈；暂停时默认勾选波形快照（单步暂停不快照），UART 输出显示在 Simulate 消息标签页
- **通用契约**：调试器不绑定某个 CPU 核——设计通过 testbench 顶层的 `soc_tb.dbg_*` 别名线接入（寄存器堆例外，须为 `soc_tb.cpu.cpuregs[0..31]`）；ELF 含 DWARF 时为源码级、只有符号表时为函数级、都没有时为地址级。见[调试契约](docs/debug-contract.md)与[适配指南](docs/adapt-a-riscv-core.md)

### 集成特性
- **源码-波形联动**：在代码中双击信号可查看其驱动源
- **设计浏览器**：从模块层次树快速添加信号到波形窗口
- **Session 管理**：保存和恢复完整的工作状态
- **多标签页支持**：同时打开多个源代码、波形、表格、框图和 Shell 窗口
- **静态部署**：Web 客户端可作为纯静态文件部署（例如 GitHub Pages）；服务器托管的设计和可下载的示例项目通过静态索引提供

## 系统架构

```
┌─────────────────────────────────────────────────────────────────┐
│                        用户工作流程                              │
├─────────────────────────────────────────────────────────────────┤
│                                                                 │
│   Verilog/SV 源文件                                             │
│        │                                                        │
│        ↓                                                        │
│   ┌─────────────┐                                               │
│   │ Interpreter │  → 生成 KDB 文件（知识数据库）                  │
│   └─────────────┘                                               │
│        │                                                        │
│        ↓                                                        │
│   ┌─────────────┐     ┌─────────────┐                          │
│   │   Server    │ ←→  │ Web Client  │                          │
│   │   (后端)    │     │  (浏览器)    │                          │
│   └─────────────┘     └─────────────┘                          │
│        │                     │                                  │
│        ↓                     ↓                                  │
│   KDB 文件              用户界面                                 │
│   波形文件 (FST)        - 代码查看器                             │
│                        - 波形查看器                              │
│                        - 设计浏览器                              │
│                                                                 │
│   本地模式（无服务器）：Web Client 还可在浏览器内独立完成整个流程 │
│   ——项目存储在 OPFS 中，Icarus Verilog（WebAssembly）负责编译并   │
│   生成 KDB，vvp 运行仿真，页面内波形引擎提供 FST 数据。           │
│                                                                 │
└─────────────────────────────────────────────────────────────────┘
```

## 系统组成

| 组件 | 目录 | 功能 |
|------|------|------|
| Interpreter | `interpreter/` | 解析 Verilog/SV 源码，生成 KDB 知识数据库 |
| Server | `server/` | 提供 HTTP API，服务 KDB 和波形文件 |
| Web Client | `web-client/` | 浏览器前端界面，代码和波形查看，本地项目与仿真 |
| 浏览器内工具链 | `web-client/public/` | 编译为 WebAssembly 的 Icarus Verilog、TCC 和 Shell 运行时 |

## 快速开始

### 直接打开页面（无需安装）

使用 WHAT 最快的方式是已部署的 Web 客户端：**https://what.chenp.eu.org**

一切都在你的浏览器中运行：

- **本地项目**：创建或导入 Verilog 项目，在页面中编辑、编译和仿真（见 4.3.6）——也可以从打开对话框下载内置的示例项目直接运行
- **本地波形**：从本机打开 FST 文件（文件 → 打开本地波形），无需任何服务器即可分析
- **服务器托管的设计**：也可以连接 WHAT 服务器（见下文）浏览其 KDB 和波形文件

### 自行部署

#### 环境要求

- **Node.js** 18+ (用于 Web Client)
- **Rust** (用于 Server)
- **CMake** + **C++ 编译器** (用于 Interpreter)
- **Surelog** (用于 Interpreter，解析 SystemVerilog)

#### 启动步骤

1. **启动 Server**
   ```bash
   cd server
   cargo run --release -- --kdb-dir /path/to/kdb --wave-dir /path/to/waves --port 8080
   ```

2. **启动 Web Client**
   ```bash
   cd web-client
   npm install
   npm run dev
   ```

3. **访问界面**
   
   打开浏览器访问 `http://localhost:3000`

构建后的 Web 客户端（`web-client/dist`）是纯静态文件，也可以托管在任何静态文件服务上；在该模式下，它读取一份 KDB/波形文件与可下载项目的静态索引，而不与服务器 API 通信。

## 使用指南

### 4.1 Interpreter（解释器）

Interpreter 用于解析 Verilog/SystemVerilog 源代码，生成 KDB（Knowledge Database）文件。KDB 文件包含：
- 模块定义和实例化层次
- 信号声明和连接关系
- Driver/Load 追踪信息

#### 4.1.1 环境要求

- **Ubuntu 22.04+** 或 **WSL2 (Ubuntu)**
- **CMake** 3.20+
- **GCC/G++** 11+ 或 **Clang** 14+
- **Protocol Buffers** (protobuf)
- **zstd** (可选，用于压缩)

#### 4.1.2 安装依赖

在 Ubuntu/WSL 下安装编译依赖：

```bash
# 更新包列表
sudo apt-get update

# 安装基础编译工具
sudo apt-get install -y build-essential cmake git

# 安装 Protocol Buffers
sudo apt-get install -y protobuf-compiler libprotobuf-dev

# 安装 zstd（可选，用于压缩）
sudo apt-get install -y libzstd-dev

# 安装其他依赖
sudo apt-get install -y python3 python3-pip pkg-config
```

#### 4.1.3 编译

**步骤1：克隆仓库**
```bash
cd /path/to/your/workspace
git clone <repository-url>
cd webhwd
```

**步骤2：安装依赖**
```bash
# 更新包列表
sudo apt-get update

# 安装基础编译工具
sudo apt-get install -y build-essential cmake git

# 安装 Protocol Buffers
sudo apt-get install -y protobuf-compiler libprotobuf-dev

# 安装 zstd（可选，用于压缩）
sudo apt-get install -y libzstd-dev
```

**步骤3：编译项目**
```bash
# 运行编译脚本
./build.sh
```

编译过程说明：
- 编译脚本会自动下载和编译 Surelog（SystemVerilog 解析器）
- 首次编译可能需要 10-20 分钟（取决于机器性能）
- 编译结果会缓存，后续编译会更快
- 编译完成后，可执行文件位于：
  - `build_new/interpreter/hwda_interpreter`
  - `build_new/interpreter/kdb_viewer`

**步骤4：验证安装**
```bash
# 检查 interpreter 是否可用
./build_new/interpreter/hwda_interpreter --help

# 检查 kdb_viewer 是否可用
./build_new/interpreter/kdb_viewer --help
```

#### 4.1.4 基本使用

**解析 Verilog 文件生成 KDB：**

```bash
# 基本用法
./build_new/interpreter/hwda_interpreter design.v --output design.kdb

# 指定顶层模块
./build_new/interpreter/hwda_interpreter design.v --output design.kdb -top top_module

# 添加包含路径
./build_new/interpreter/hwda_interpreter design.v --output design.kdb +incdir+./include

# 使用 verbose 模式查看详细日志
./build_new/interpreter/hwda_interpreter design.v --output design.kdb --verbose
```

**常用选项：**

| 选项 | 说明 |
|------|------|
| `-o, --output <path>` | 指定输出 KDB 文件路径（默认：design.kdb） |
| `-top <module>` | 指定顶层模块 |
| `+incdir+<dir>` | 添加包含路径 |
| `-y <path>` | 添加库目录 |
| `-v <file>` | 添加库文件 |
| `-D<name>=<value>` | 定义宏 |
| `-z, --compress` | 启用压缩（默认启用） |
| `-Z, --no-compress` | 禁用压缩 |
| `-V, --verbose` | 显示详细调试信息 |
| `-h, --help` | 显示帮助信息 |

#### 4.1.5 查看 KDB 文件

使用 kdb_viewer 工具查看生成的 KDB 文件内容：

```bash
# 查看 KDB 文件信息
./build_new/interpreter/kdb_viewer design.kdb

# 列出所有模块
./build_new/interpreter/kdb_viewer design.kdb --modules

# 列出所有信号
./build_new/interpreter/kdb_viewer design.kdb --signals

# 查看特定信号的 driver 信息
./build_new/interpreter/kdb_viewer design.kdb --driver work@top.signal_name

# 以 JSON 格式输出
./build_new/interpreter/kdb_viewer design.kdb --json
```

#### 4.1.6 KDB 文件格式

KDB（Knowledge Database）是自定义的二进制格式，包含：

- **模块信息**：模块定义、实例化层次、参数
- **信号信息**：信号声明、位宽、类型（wire/reg/parameter等）
- **连接关系**：信号的 driver 和 load 信息
- **源代码位置**：文件名、行号，用于跳转到源代码

KDB 文件使用 Protocol Buffers 序列化，可选择使用 zstd 压缩。

#### 4.1.7 使用示例

```bash
# 解析 Verilog 文件生成 KDB
./build_new/interpreter/hwda_interpreter tests/simple.v --output tests/simple.kdb

# 查看生成的 KDB 文件信息
./build_new/interpreter/kdb_viewer tests/simple.kdb

# 查看特定信号的 driver 信息
./build_new/interpreter/kdb_viewer tests/simple.kdb --driver work@top.sum
```

详细使用说明请参考 `interpreter/README.md`。

### 4.2 Server（服务器）

Server 提供 HTTP API，用于：
- 服务 KDB 文件
- 服务波形文件（FST 格式）
- 提供信号搜索和查询接口
- 支持两种 FST 读取后端：fstapi（默认）和 fst-reader

#### 4.2.1 环境要求

**Windows:**
- **Rust** 1.70+ (使用 rustup 安装)
- **LLVM/Clang** (用于 fst-reader 后端的 bindgen)
- **vcpkg** (用于管理 C++ 依赖)

**Ubuntu/WSL:**
- **Rust** 1.70+ 
- **LLVM/Clang** 
- **pkg-config**
- **libzstd-dev** (可选，用于压缩)

#### 4.2.2 Windows 编译步骤

1. **安装 Rust**
   ```powershell
   # 使用 rustup 安装
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   # 或从 https://rustup.rs/ 下载安装程序
   ```

2. **安装 LLVM/Clang**
   - 从 https://github.com/llvm/llvm-project/releases 下载 LLVM
   - 解压到 `C:\Users\<username>\Downloads\clang+llvm-<version>-x86_64-pc-windows-msvc`
   - 设置环境变量：`LIBCLANG_PATH=C:\path\to\llvm\bin`

3. **安装 vcpkg**
   ```powershell
   git clone https://github.com/Microsoft/vcpkg.git C:\path\to\vcpkg
   cd C:\path\to\vcpkg
   .\bootstrap-vcpkg.bat
   ```

4. **编译 Server**
   ```powershell
   cd server
   $env:VCPKG_ROOT="C:\path\to\vcpkg"
   $env:LIBCLANG_PATH="C:\path\to\llvm\bin"
   cargo build --release
   ```
   
   编译完成后，可执行文件位于：`target\release\hwda-server.exe`

#### 4.2.3 Ubuntu/WSL 编译步骤

1. **安装依赖**
   ```bash
   sudo apt-get update
   sudo apt-get install -y build-essential pkg-config libzstd-dev
   
   # 安装 Rust
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   source $HOME/.cargo/env
   
   # 安装 LLVM/Clang
   sudo apt-get install -y llvm libclang-dev
   ```

2. **编译 Server**
   ```bash
   cd server
   cargo build --release
   ```
   
   编译完成后，可执行文件位于：`target/release/hwda-server`

#### 4.2.4 基本使用

**启动 Server：**

```bash
# 基本用法（使用默认 fstapi 后端）
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --port 8080

# 使用 fst-reader 后端
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --fst-backend fst-reader

# 启用详细调试日志
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --log-level debug --verbose

# 启动时清除缓存
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --clear-cache-on-startup

# 启用 Web 客户端静态文件服务
./hwda-server --kdb-dir /path/to/kdb --wave-dir /path/to/waves --web-dir /path/to/web-client/dist
```

**常用选项：**

| 选项 | 说明 | 默认值 |
|------|------|--------|
| `--kdb-dir <path>` | KDB 文件目录 | `./kdb` |
| `--wave-dir <path>` | 波形文件目录 | `./waves` |
| `--port <port>` | 服务端口 | `8080` |
| `--host <host>` | 绑定地址 | `0.0.0.0` |
| `--fst-backend <backend>` | FST 读取后端 (`fstapi` 或 `fst-reader`) | `fstapi` |
| `--log-level <level>` | 日志级别 (`trace`, `debug`, `info`, `warn`, `error`) | `info` |
| `--verbose` | 启用详细调试输出（仅在 `log-level=debug` 时生效） | `false` |
| `--web-dir <path>` | Web 客户端静态文件目录 | - |
| `--clear-cache-on-startup` | 启动时清除所有缓存 | `false` |
| `--enable-cors` | 启用 CORS | `true` |
| `--cache-capacity-mb <size>` | LRU 缓存容量 (MB) | `512` |

**查看帮助：**

```bash
./hwda-server --help
```

#### 4.2.5 FST 后端选择

Server 支持两种 FST 读取后端：

1. **fstapi** (默认)
   - 使用 GTKWave 的 libfst C 库
   - 兼容性好，支持所有 FST 特性
   - 需要 C++ 编译环境

2. **fst-reader** (纯 Rust)
   - 纯 Rust 实现，无需 C++ 依赖
   - 性能更好，内存占用更低
   - 使用 `--fst-backend fst-reader` 启用

**切换后端示例：**
```bash
# 使用 fstapi 后端（默认）
./hwda-server --wave-dir ./waves

# 使用 fst-reader 后端
./hwda-server --wave-dir ./waves --fst-backend fst-reader
```

#### 4.2.6 API 接口

Server 提供以下主要 API：

- `GET /api/kdb` - 列出所有 KDB 文件
- `GET /api/kdb/{name}/signals` - 获取 KDB 中的信号列表
- `GET /api/wave` - 列出所有波形文件
- `GET /api/wave/{name}/signals` - 获取波形文件中的信号列表
- `GET /api/wave/{name}/lod/{lod}/tile/{start}/{span}/{count}/signals/{signal_ids}/data` - 获取波形数据

详细 API 文档请参考 `server/docs/API.md`。

### 4.3 Web Client（Web 客户端）

#### 4.3.1 连接服务器

连接服务器是**可选的**。本地项目（4.3.6）、本地 KDB 文件和本地波形文件都完全不需要连接。只有当你想浏览 WHAT 服务器托管的 KDB 和波形文件时才需要连接：

1. 在弹出的连接对话框中输入服务器地址和端口
2. 默认地址为 `localhost:8080`
3. 点击 "Connect" 按钮
4. 连接成功后，会自动显示可用的 KDB 文件列表

#### 4.3.2 加载 KDB 和波形文件

**加载 KDB 文件：**
1. 点击菜单 **File → Open KDB** 从已连接服务器的列表中选择，**Open Local KDB** 从本机选择文件，或 **Open KDB URL** 按地址获取；**Open Cached KDB** 重新打开之前缓存的设计
2. 加载完成后，左侧设计浏览器会显示模块层次

**加载波形文件：**
1. 点击菜单 **File → Open Waveform** 从已连接服务器的列表中选择，**Open Local Waveform** 从本机选择 FST 文件，或 **Open Waveform URL** 按地址获取
2. 或者选择 "Use Mock Data" 使用模拟数据进行测试

本地文件完全在浏览器中读取和提供——不会上传任何内容。

#### 4.3.3 设计浏览器

设计浏览器位于左侧面板，显示设计的层次结构：

- **模块树**：显示顶层模块和子模块实例
- **信号列表**：选中模块后，显示该模块的所有信号
- **搜索功能**：在搜索框中输入信号名或模块名进行过滤

**操作方式：**
- 单击模块：在信号列表中显示该模块的信号
- 双击模块：打开该模块的源代码
- 双击信号：将信号添加到当前波形窗口
- 右键菜单：更多操作选项

#### 4.3.4 源代码窗口

源代码窗口用于查看 Verilog/SystemVerilog 代码：

**基本功能：**
- 语法高亮显示
- 代码折叠（module、always、begin-end 块）
- 行号显示

**Driver 追踪：**
1. 点击代码中的信号名
2. 在弹出的菜单中选择 "Find Drivers"
3. 追踪结果会显示在底部的消息窗口
4. 双击追踪结果可跳转到对应的源代码位置

**信号路径追踪：**
- Trace 标签页跨模块边界追踪信号的完整驱动和负载路径，而不只是第一跳
- 路径在触发器边界处停止，路径中的环路会被检测并标记
- 在实时项目源码标签页中，双击信号词即可基于编译快照追踪它，即使之后又做了编辑（行号会重新校准）

**书签功能：**
- 点击菜单 **Navigate → Add Bookmark** 添加书签
- 书签显示在右侧书签面板
- 双击书签可快速跳转到对应代码位置

**导航历史：**
- 工具栏的 ← → 按钮用于前进/后退导航
- 支持跨文件的导航历史

**信号值展开显示：**
- 点击代码行左侧的展开图标（▶）可展开显示该行所有信号在当前光标时间的值
- 展开后显示信号名称、当前值、位宽等信息
- 支持多进制显示（二进制、十六进制等），自动继承波形窗口的显示格式设置
- 再次点击展开图标可收起显示
- 展开状态会在切换 Tab 时自动保存和恢复

#### 4.3.5 波形窗口

波形窗口用于查看仿真波形：

**信号管理：**
- 从设计浏览器拖拽信号到波形窗口
- 双击设计浏览器中的信号添加到波形
- 使用信号分组功能组织信号
- 右键信号可删除或移动

**视图操作：**
- **缩放**：点击鼠标左键向上拖拽放大，向下拖拽缩小；或使用工具栏 +/- 按钮
- **平移**：拖拽标尺区域
- **区域放大**：点击鼠标左键向左右拖拽选择区域
- **全屏显示**：点击工具栏 "Fit" 按钮
- **Cursor 操作**：点击波形设置 Cursor 位置

**值搜索：**
1. 点击工具栏 "Search" 按钮
2. 输入要搜索的值（支持二进制、十六进制等格式）
3. 搜索结果会高亮显示

**时间显示：**
- 工具栏显示当前 Cursor 位置的时间
- 可手动输入时间值跳转到指定位置

**多窗口支持：**
- 点击 "+" 按钮添加新的波形窗口
- 每个窗口可显示不同的信号组合
- 支持多个源代码窗口同时打开

#### 4.3.6 本地项目

项目是存储在浏览器中（OPFS）的自包含 Verilog 工作区。项目打开期间，服务器 KDB/波形加载被禁用，本地与服务器数据不会混杂。

**项目操作：**
- **Project → New Project**：创建空项目
- **Project → Open Project**：重新打开存储在浏览器中的项目；其打开的标签页和波形设置会按离开时的状态恢复
- **Project → Import Project**：导入项目 zip（例如部署站点提供的示例项目）
- **Project → Export Project**：将项目下载为 zip
- **Project → Close Project**：关闭项目（有未保存编辑时会提示）；其 KDB 和波形会被卸载
- **Project → Project Settings**：编辑项目清单——项目名、顶层模块和源文件列表；清单中的文件顺序即编译顺序

**文件浏览器：**
- Files 面板是完整的文件管理器：新建、重命名、删除文件和文件夹；变更会自动同步到清单
- 文本文件在源码标签页中打开；二进制文件（如 `.elf`、`.o`）在只读的分页十六进制查看器中打开
- 重命名源码标签页的标题即重命名对应的项目文件

**编译与仿真：**
- 点击工具栏 **Compile** 按钮（或 Project → Compile）：设计在浏览器中编译并生成带驱动信息的 KDB，设计浏览器、源码跳转和驱动追踪立即可用
- 点击 **Simulate**：仿真在浏览器中运行，生成的 FST 在波形视图中打开；编辑后重新仿真会原地刷新已打开的波形，换上新数据
- 如果项目带有 Makefile，两个按钮都会委托给它的 `compile` / `sim` 目标（过期标记跟踪上次构建后的编辑，Simulate 仅在源码有变化时才重新构建）
- Compile 和 Simulate 的输出实时流入各自的消息标签页；**Stop** 停止正在运行的构建或仿真

#### 4.3.7 Shell 终端

点击工具栏 "+" 按钮并选择 "Shell" 打开终端标签页：

- BusyBox `ash` shell，直接操作打开的项目文件（变更随项目持久化）
- `iverilog` 和 `vvp` 是普通命令，你可以用按钮所用的同一套工具链手动编译和仿真
- `tcc32` / `tcc64` 为 RISC-V 交叉编译 C 固件；`elf2hex` 把 ELF 文件转换为 `$readmemh` 镜像
- `make` 运行项目的 Makefile
- `js` 求值 JavaScript，适合小型脚本任务
- 工具链程序在页面加载后不久在后台下载；需要它的命令会等待下载完成

#### 4.3.8 框图

点击工具栏 "+" 按钮并选择 "Diagram" 打开框图标签页：

- 选取一个模块将其绘制为一个框；从某个 IO 扩展会绘制相连的模块及两者之间的连线（或用 Draw-all 绘制该框连接的全部模块）
- 总线连接绘制为一根总线，带总线伴随节点；连线标签沿绘制路径显示
- 手动布线：双击线段添加拐点旋钮，拖动线段和旋钮重新布线，将旋钮拖到另一个旋钮上可磁吸对齐；移动框时连线随之跟随
- 子模块面板列出所选框的子模块——隐藏或显示整个子树及其连线，或绘制尚未绘制的子模块
- 从右键菜单导出为 draw.io 或 SVG；框图随 Session 持久化

#### 4.3.9 表格视图 (TableView)

表格视图以表格形式显示信号在特定时间范围内的值，适合查看和分析信号状态：

**创建表格视图：**
- 点击工具栏 "+" 按钮，选择 "Table" 创建新的表格视图
- 当波形窗口处于激活状态时创建表格视图，会自动继承：
  - 当前波形窗口的时间范围（View Start / View End）
  - 所有展开分组中的信号
  - 每个信号的显示格式（Radix）
  - 信号前缀设置

**信号管理：**
- 从设计浏览器拖拽信号到表格视图
- 双击设计浏览器中的信号添加到表格
- 点击列头的 "×" 按钮删除信号
- 拖拽列头可调整信号顺序

**时间范围设置：**
- 在工具栏的 "Start" 和 "Span" 输入框中设置时间范围
- 点击 "Apply" 按钮应用新的时间范围并获取数据
- 支持分页显示，使用 "Previous" 和 "Next" 按钮翻页
- 点击 "Continue" 按钮可继续获取更多数据（如果存在）

**显示格式设置：**
- 点击列头的下拉箭头打开格式选择菜单
- 支持二进制 (BIN)、八进制 (OCT)、十进制 (DEC)、十六进制 (HEX) 显示
- 每个信号列可独立设置显示格式

**元数据过滤：**
- 支持按信号值特征过滤：X 态、Z 态、混合态、跳变、翻转
- 多个过滤条件为 "或" 关系

**列过滤：**
- 在列头的输入框中输入过滤条件
- 支持十六进制值过滤（如 `0x1a`）

#### 4.3.10 消息窗口

消息窗口位于底部面板。它的各个视图是标签条上的标签页——放不下时其余的会收进溢出菜单，标签页可以拖动重排：

- **Messages**：显示操作结果和错误信息
- **Compile / Simulate**：当前项目构建与仿真运行的实时流式输出
- **Drivers / Loads / Trace**：驱动追踪、负载追踪和信号路径追踪的结果
- **Bookmarks**：书签列表
- **下载进度**：波形下载在此报告进度
- **双击跳转**：双击追踪结果或编译消息可跳转到对应代码——跳转会复用该文件已打开的标签页

#### 4.3.11 Session 管理

**保存 Session：**
1. 点击菜单 **File → Save Session**
2. 输入 Session 名称
3. 保存内容包括：
   - 服务器连接信息
   - 当前加载的 KDB 和波形文件
   - 所有打开的源代码窗口
   - 所有打开的波形窗口（包含信号列表）
   - 所有打开的表格视图（包含信号列表和时间范围）
   - 书签

**恢复 Session：**
1. 点击菜单 **File → Restore Session**
2. 从列表中选择已保存的 Session
3. 系统会自动：
   - 连接服务器
   - 加载 KDB 和波形文件
   - 恢复所有窗口和书签

**管理 Session：**
- 在保存/恢复对话框中可删除不需要的 Session
- 支持搜索已保存的 Session
- Session 数据存储在浏览器 LocalStorage 中
- Session 适用于服务器/本地文件工作方式；打开的项目在项目内保存自己的状态（项目打开时 Session 菜单项被禁用）

#### 4.3.12 菜单栏

| 菜单 | 功能 |
|------|------|
| **File** | |
| Connect / Disconnect | 连接或断开服务器 |
| Open KDB | 从已连接服务器的列表打开 KDB |
| Open Cached KDB | 重新打开之前缓存的 KDB |
| Open KDB URL | 按 URL 打开 KDB |
| Open Local KDB | 从本机打开 KDB 文件 |
| Open Waveform | 从已连接服务器的列表打开波形 |
| Open Local Waveform | 从本机打开 FST 文件 |
| Open Waveform URL | 按 URL 打开波形 |
| Close KDB | 关闭当前 KDB |
| Close Waveform | 关闭当前波形 |
| Save Session | 保存当前工作状态 |
| Restore Session | 恢复已保存的工作状态 |
| **Project** | |
| New Project | 创建新的本地项目 |
| Open Project | 打开存储在浏览器中的项目 |
| Import Project | 从 zip 文件导入项目 |
| Compile | 在浏览器中编译打开的项目 |
| Simulate | 在浏览器中仿真打开的项目 |
| Stop | 停止正在运行的编译或仿真 |
| Project Settings | 编辑项目清单 |
| Export Project | 将项目下载为 zip 文件 |
| Close Project | 关闭打开的项目 |
| **View** | |
| Zoom In | 放大波形时间轴 |
| Zoom Out | 缩小波形时间轴 |
| Zoom Full | 波形适应窗口宽度 |
| Language | 切换界面语言 |
| **Navigate** | |
| History Back | 导航到上一个代码位置 |
| History Forward | 导航到下一个代码位置 |
| Add Bookmark | 添加书签到当前位置 |
| Find Driver | 查找选中信号的驱动源（需在代码中选中信号） |
| Find Definition | 查找选中实例的定义（需在代码中选中实例） |
| **Waveform** | |
| Add Signal | 添加信号到波形窗口（需在 Signal Panel 双击信号） |
| Remove Signal | 从波形窗口移除信号 |
| OPFS Cache | 切换 OPFS 缓存开关 |
| Memory Cache | 切换内存缓存开关 |
| Prefetch | 切换瓦片预取（需要 OPFS + 内存缓存） |
| **Help** | |
| KDB Debug Tool | 打开 KDB 调试工具 |
| About | 打开项目 GitHub 页面 |

#### 4.3.13 工具栏

工具栏按任务分组（所有图标均为描边风格 SVG）：

| 按钮 | 功能 |
|------|------|
| Connect | 连接服务器（显示连接状态） |
| Open KDB / Open Waveform | 打开服务器托管的 KDB 或波形 |
| New Project / Open Project / Close Project | 管理本地项目 |
| Compile / Simulate / Stop | 构建并运行打开的项目（运行期间 Stop 始终可用） |
| Zoom In / Zoom Out / Zoom Full | 调整波形视图 |
| 显示单位 + Start / Cursor 输入框 | 以所选时间单位显示和编辑视口起始与光标位置（回车确认） |
| Search | 向前/向后搜索信号值 |
| +（添加标签页） | 添加源码、波形、表格、框图或 Shell 标签页 |
| Add Bookmark | 添加书签到当前位置 |
| Refresh Check / Auto Check | 重新检查或自动检查文件更新 |
| ← / → | 在代码位置之间后退/前进导航 |

#### 4.3.14 RISC-V 调试器

对实现[调试契约](docs/debug-contract.md)的项目（例如 PicoRV32 示例），先点击 **Compile**，再启动 **Debug** 并选择设计 `.vvp` 与固件 ELF（默认取项目编译产物）。会话在入口处暂停（ELF 的 `e_entry`，无可用 ELF 时为 reset-halt），调试标签页左侧为源码、右侧为反汇编，下方有 Registers / Call Stack / Breakpoints / Memory / Watchpoint 标签页，分隔条可拖动调整。

- **Run / Halt / Resume / Step / Step Over**：运行、暂停、继续、单步一条指令、单步跳过函数调用；Step Over 需要一个空闲断点槽，32 个槽全被启用断点占满时会被明确拒绝，不会顶掉任何用户断点
- **断点**：在源码或反汇编中定义，可自由定义但最多启用 32 个；启用第 33 个会被拒绝并说明上限。入口断点占用一个槽（除非已有启用的用户断点位于 `e_entry`）；32 个启用断点都不在入口时，入口回退为 reset-halt
- **观察点**：1 个，仅写触发，且仅字对齐的 byte-lane-0 写
- **寄存器 / 内存 / 调用栈**：暂停时查看与修改寄存器和内存，查看调用栈；PC 写会被拒绝（不会被静默忽略），CSR 写返回 `cmderr=2`
- **波形快照**：默认勾选——除单步外每次暂停都把波形快照到暂停时刻；开关实时生效，暂停时勾选会立即快照当前暂停
- **UART 输出**：显示在 Simulate 消息标签页，不在调试标签页内

把自己的 RISC-V 核接入调试器见[适配指南](docs/adapt-a-riscv-core.md)：testbench 顶层声明 `soc_tb.dbg_*` 别名线并从核实例赋值，唯一例外是寄存器堆须为 `soc_tb.cpu.cpuregs[0..31]`。随附仿真器二进制（`vvp` 与 `dbg_vpi.wasm`）为 GPL-2.0，Web 客户端与 debug-host 模块为 MIT。

## 常见问题

### Q: 仿真我的设计需要服务器或本地工具链吗？

不需要。打开 Web 客户端，通过 Project 菜单创建或导入项目，使用 Compile 和 Simulate 即可——Icarus Verilog 以 WebAssembly 形式在浏览器中运行，项目存储在浏览器的本地存储中。只有浏览 WHAT 服务器托管的 KDB/波形文件时才需要服务器，只有在浏览器之外预生成 KDB 文件时才需要 Interpreter。

### Q: 连接服务器失败怎么办？

1. 确认 Server 已启动
2. 检查服务器地址和端口是否正确
3. 检查防火墙设置
4. 查看浏览器控制台是否有错误信息
5. 注意：本地项目和本地文件在无连接时仍可正常工作

### Q: 波形加载很慢？

1. 波形文件较大时，首次加载需要下载和解压
2. 系统会自动缓存已加载的数据
3. 后续访问会更快

### Q: 如何保存我的工作状态？

使用 **File → Save Session** 功能，可以保存当前所有窗口和设置，下次通过 **Restore Session** 快速恢复。

### Q: 支持哪些浏览器？

- Chrome 90+
- Firefox 90+
- Safari 15+
- Edge 90+

需要支持 WebGL 2.0 和 WebAssembly。

## 已知问题

### 代码质量问题
- **代码结构混乱**：由于主要由 AI 生成，代码存在重复、缺乏组织的问题。部分功能实现过于复杂，模块间耦合度较高，这是目前 AI 编程模型和工具链需要继续解决的重要问题。

### 性能问题
- **Interpreter 内存消耗**：对于大型设计，Interpreter 解析时耗时较长，内存消耗过大，可能出现 OOM（Out of Memory）错误。建议分批处理大型设计或增加系统内存。
- **web-client 渲染流畅度不够**：目前还未实现webGL2的渲染，只是使用的Canvas2D进行波形渲染。

### 功能完善度
- **测试覆盖不足**：很多功能缺乏充分的测试，可能存在边界情况处理不当的问题。欢迎社区贡献测试用例和 bug 报告。

## 更多资源

- **Web Client 开发文档**: `web-client/README.md`
- **Server 文档**: `server/README.md`
- **API 文档**: `server/docs/API.md`

## 致谢

WHAT 站在许多优秀开源项目的肩膀上，在此特别感谢：

- **[VeriSim](https://github.com/senolgulgonul/verisim)**（senolgulgonul，GPL-2.0）——WHAT 的浏览器端仿真直接源于 VeriSim。它首先证明了把 Icarus Verilog 编译到 WebAssembly、完全在浏览器里运行 Verilog 仿真是可行的；WHAT 的 WASM 构建脚本改编自 VeriSim 的 `build.sh`，构建补丁源于 VeriSim 的 `iverilog-wasm.patch`，WHAT 的 Icarus 分支也以 VeriSim 的代码树为起点。没有 VeriSim，就没有 WHAT 的本地仿真。
- **[Icarus Verilog](https://github.com/steveicarus/iverilog)**（Stephen Williams 及贡献者，GPL-2.0）——WHAT 编译与仿真的核心引擎。
- **[Verilator](https://www.veripool.org/verilator/)**（Wilson Snyder 及贡献者，LGPL-3.0 / Artistic License 2.0）——Verilator 后端的仿真与波形生成，经 [YoWASP](https://yowasp.org/) 打包后在浏览器中运行。
- **[LLVM / Clang](https://llvm.org/)**（Apache License 2.0 with LLVM exception）——经 YoWASP 打包的 riscv-clang 工具链，负责示例固件的编译与 Verilator 模型的 C++ 构建。
- **[Emscripten](https://emscripten.org/)**（MIT）——把 Icarus 和波形核心带到 WebAssembly 的工具链。
- **[TCC](https://bellard.org/tcc/)**（Fabrice Bellard，LGPL）及其 RISC-V 移植 [tcc-riscv32](https://github.com/sellicott/tcc-riscv32)——示例工程的固件编译。
- **[zstd](https://github.com/facebook/zstd)**（Meta，BSD-3-Clause）——KDB 文件的压缩格式。
- **[PicoRV32](https://github.com/YosysHQ/picorv32)**（Claire Xenia Wolf，ISC）——picorv32-hello 示例内置的 CPU 核心。

## 许可证

MIT License。例外：随附的 Icarus Verilog 仿真器二进制（`web-client/public/icarus/` 与 `web-client/public/debug/dbg_vpi.wasm`）及 `wasm-build/` 中的 GPL-2.0 文件按 GPL-2.0 授权，见 `wasm-build/GPL-2.0-NOTICE.txt`。
