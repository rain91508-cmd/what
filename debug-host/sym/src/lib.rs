//! Phase 4 item 4.1 — symbol layer core.
//!
//! This module deliberately uses a tiny raw WASM ABI rather than
//! wasm-bindgen: JS writes bytes into a Rust-owned input buffer, calls an
//! operation, then immediately copies a JSON document out of a Rust-owned
//! output buffer.  The JSON is an interchange format for this item, not a
//! promise that the Phase 5 client must parse JSON internally forever; the
//! exported names, argument meanings, status codes, and JSON fields below
//! are nevertheless the recorded interface for this item.
//!
//! Input buffer contract:
//! * `sym_input_reserve(capacity)` returns a pointer, or 0 if capacity is
//!   negative or greater than 16 MiB.  Reserving may move the buffer, so JS
//!   must obtain the pointer after every reserve and must not retain it
//!   across another reserve/load/query.
//! * JS writes exactly `len` bytes at that pointer and calls
//!   `sym_load_elf(len)` or `sym_lookup_line(len, line)`.
//! * A load copies/extracts everything it needs.  The input buffer may be
//!   reused immediately after the call.
//!
//! Output buffer contract:
//! * Every operation that produces a document writes UTF-8 JSON to the
//!   output buffer and returns its byte length.  JS reads
//!   `sym_output_ptr()` and copies that many bytes before the next symbol
//!   call.  The pointer/length are invalidated by the next symbol call.
//! * `sym_load_elf` returns 0 on success and a negative status on failure;
//!   both cases leave a JSON document in the output buffer.
//! * Query exports return the JSON length (>= 0), including honest
//!   no-location/not-found documents.  They do not encode absence as a
//!   fabricated address or line.
//!
//! Path rule: a DWARF path beginning with `/work/` is returned with that
//! prefix stripped (`/work/hello.c` -> `hello.c`,
//! `/work/src/hello.c` -> `src/hello.c`).  Any other path is returned
//! unchanged.  For breakpoint lookup, the requested path is compared after
//! applying the same normalization to both sides, and a bare basename also
//! matches a project-relative path with that basename.  Thus `hello.c`,
//! `/work/hello.c`, and a DWARF `/work/hello.c` all identify the same file,
//! while an unrelated absolute path is not silently rewritten.
//!
//! Duplicate-address line rule: tcc emits the previous function's closing
//! line and the next function's opening line at the same entry address
//! (for example hello.c:41 and hello.c:44 both at fib's 0x112f8).
//! Address lookup reports the earliest line for the governing row address
//! as `line`, so the required entry mappings round-trip
//! (0x112f8 -> hello.c:41 and 0x1136c -> hello.c:46), and reports every
//! distinct line at that address in `alternateLines`.  No line is hidden:
//! the UI can see that 44/49 are also attributed to those PCs.
//!
//! Blank/comment-line rule: choose the first DWARF line row in the same
//! file whose line is >= the requested line; if several rows share that
//! line, choose the lowest address.  The result reports both
//! `requestedLine` and `actualLine`.  If no such row exists, the result is
//! an honest not-found error rather than wrapping to an earlier line.
//!
//! Instruction-length rule: for the RV32I+M+RVC subset emitted for this
//! target, bits [1:0] != 0b11 denote a 16-bit compressed instruction and
//! bits [1:0] == 0b11 denote a 32-bit instruction.  Encodings longer than
//! 32 bits do not occur in this ISA subset; if one were supplied, this
//! function would still return 4, so callers must not use it as a general
//! RISC-V length decoder outside the recorded subset.
//!
//! Disassembly (Phase 5): `sym_disassemble(address, word)` decodes one
//! instruction with the vendored rv-isa crate (MIT, from
//! github.com/juanmmm21/rvscope `crates/rv-isa` @
//! 169ea6dd0f247bd2c5741529aefad3815cfa06b1; see
//! `vendor/rv-isa/VENDORED.md`).  Coverage is RV32I + RV64I with M and
//! C from rv-isa, supplemented by host_sym's own `ext_disasm` module
//! for the families rv-isa does not carry — the A extension, Zicsr,
//! Zifencei, and the privileged no-operand system instructions
//! (`mret`/`sret`/`wfi`/`dret`) — which the bare-metal demo
//! firmwares use (the ditdah-a1 console lock is an `amoswap`, its
//! startup reads CSRs).  The vendored sources stay unmodified, per
//! VENDORED.md; rv-isa is consulted first, so its renderings never
//! change.  The decode base comes from the loaded ELF class (ELF32 ->
//! Rv32, ELF64 -> Rv64) so an RV64 design disassembles correctly
//! later; with no ELF loaded the base defaults to Rv32, matching the
//! current DM/shim path.  The JSON result carries the mnemonic and
//! the formatted mnemonic+operands text (ABI register names, branch
//! targets as absolute addresses); rv-isa's Spanish description
//! strings are never surfaced.  Illegal encodings are honest:
//! `mnemonic`/`text` are null and `error` is "illegal".  An encoding
//! that is legal only on the other base reports `error` as
//! "needs-rv64" or "only-rv32" with the other base's mnemonic/text,
//! so the UI can name it without claiming it executes here.
//!
//! Wide addresses (phase 4): tables are u64 internally and
//! `sym_lookup_address64(lo, hi)` looks up a full 64-bit PC
//! (DWARF/addr2line already take u64). But a defined text symbol,
//! DWARF line row, or entry point at or above 2^32 is a NAMED
//! REFUSAL at load (status -7, `symbol-address-too-wide`, naming
//! the symbols): downstream consumers (BP slots, SBA, UI
//! addresses) are 32-bit-addressed for the current designs
//! (CVA6 RAM at 0x8000_0000), and silently dropping or truncating
//! such a symbol would fabricate locations. Nothing is truncated.

use std::cell::RefCell;
use std::collections::BTreeMap;

mod ext_disasm;

use addr2line::Context;
use gimli::{AttributeValue, DwarfSections, EndianSlice, LittleEndian, Reader};
use object::{Architecture, Object, ObjectSection, ObjectSymbol, SymbolKind};

const MAX_INPUT_BYTES: i32 = 16 * 1024 * 1024;
const WORK_PREFIX: &str = "/work/";

#[derive(Clone, Debug)]
struct FunctionSymbol {
    name: String,
    address: u64,
    size: u64,
    global: bool,
}

#[derive(Clone, Debug)]
struct LineRow {
    address: u64,
    file: String,
    line: u32,
    column: Option<u32>,
    end_sequence: bool,
}

#[derive(Default)]
struct SymbolState {
    loaded: bool,
    entry: u64,
    architecture: String,
    is_64: bool,
    little_endian: bool,
    has_debug_info: bool,
    has_line_info: bool,
    compilation_units: usize,
    dwarf_versions: Vec<u16>,
    unit_names: Vec<String>,
    location_expression_count: usize,
    frame_base_expression_count: usize,
    functions: Vec<FunctionSymbol>,
    lines: Vec<LineRow>,
    // Kept so addr2line, not merely our extracted line rows, is the
    // authority for address -> function/file/line.  The context owns the
    // parsed DWARF sections; no borrowed ELF bytes escape the load call.
    context: Option<Context<EndianSlice<'static, LittleEndian>>>,
    // The section bytes backing `context`.  They are intentionally leaked
    // for the lifetime of a loaded ELF because addr2line::Context stores
    // EndianSlice readers.  Replacing an ELF leaks the previous section
    // bytes (bounded by the ELF size) rather than risking a self-referential
    // struct in this raw ABI.  This is acceptable for a debugger session
    // that loads one firmware ELF, and is recorded here rather than hidden.
    _section_bytes: Option<&'static [Vec<u8>]>,
}

thread_local! {
    static INPUT: RefCell<Vec<u8>> = RefCell::new(Vec::new());
    static OUTPUT: RefCell<Vec<u8>> = RefCell::new(Vec::new());
    static STATE: RefCell<SymbolState> = RefCell::new(SymbolState::default());
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn opt_string_json(value: Option<&str>) -> String {
    match value {
        Some(v) => json_escape(v),
        None => "null".to_string(),
    }
}

fn opt_u32_json(value: Option<u32>) -> String {
    match value {
        Some(v) => v.to_string(),
        None => "null".to_string(),
    }
}

fn set_output(json: String) -> i32 {
    OUTPUT.with(|output| {
        let mut output = output.borrow_mut();
        *output = json.into_bytes();
        output.len() as i32
    })
}

fn normalize_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    if let Some(rest) = path.strip_prefix(WORK_PREFIX) {
        rest.to_string()
    } else {
        path
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn paths_match(requested: &str, dwarf_path: &str) -> bool {
    let requested = normalize_path(requested);
    let dwarf_path = normalize_path(dwarf_path);
    requested == dwarf_path || (!requested.contains('/') && basename(&dwarf_path) == requested)
}

fn reader_to_string<R: Reader>(reader: R) -> Option<String> {
    let bytes = reader.to_slice().ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn attr_to_string<R: Reader>(
    dwarf: &gimli::Dwarf<R>,
    unit: &gimli::Unit<R>,
    value: AttributeValue<R>,
) -> Option<String> {
    dwarf
        .attr_string(unit, value)
        .ok()
        .and_then(reader_to_string)
}

fn join_dwarf_path(directory: Option<String>, file: String) -> String {
    if file.starts_with('/') {
        return file;
    }
    match directory {
        Some(dir) if !dir.is_empty() && dir != "." => {
            if dir.ends_with('/') {
                format!("{dir}{file}")
            } else {
                format!("{dir}/{file}")
            }
        }
        _ => file,
    }
}

fn load_error(status: i32, kind: &str, message: &str) -> i32 {
    set_output(format!(
        "{{\"ok\":false,\"status\":{},\"error\":{},\"message\":{}}}",
        status,
        json_escape(kind),
        json_escape(message)
    ));
    status
}

fn parse_elf(bytes: &[u8]) -> Result<SymbolState, (i32, &'static str, String)> {
    if bytes.len() < 4 || &bytes[..4] != b"\x7fELF" {
        return Err((
            -2,
            "not-elf",
            "input does not start with the ELF magic".to_string(),
        ));
    }
    if bytes.len() < 16 {
        return Err((
            -3,
            "truncated-elf",
            "ELF identification is truncated".to_string(),
        ));
    }

    let file = object::File::parse(bytes).map_err(|e| {
        (
            -3,
            "invalid-or-truncated-elf",
            format!("object could not parse the ELF: {e}"),
        )
    })?;

    if file.architecture() != Architecture::Riscv32 && file.architecture() != Architecture::Riscv64
    {
        return Err((
            -4,
            "unsupported-architecture",
            format!("expected a RISC-V ELF, found {:?}", file.architecture()),
        ));
    }

    let mut functions = Vec::new();
    // Prefer .symtab.  Only fall back to .dynsym if there is no symtab;
    // hello-nog.elf's dynsym contains just the null entry, so this remains
    // an honest empty function list for that file.
    let symbol_iter: Box<dyn Iterator<Item = _>> = if file.symbol_table().is_some() {
        Box::new(file.symbols())
    } else {
        Box::new(file.dynamic_symbols())
    };
    let mut wide_symbols: Vec<String> = Vec::new();
    for symbol in symbol_iter {
        if symbol.kind() != SymbolKind::Text || symbol.is_undefined() {
            continue;
        }
        let Ok(name) = symbol.name() else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let address = symbol.address();
        if address >= 1u64 << 32 {
            // Named refusal, never a silent drop/truncate (see
            // module docs). Collected so the message can name
            // more than the first offender.
            if wide_symbols.len() < 8 {
                wide_symbols.push(format!("{name}@0x{address:x}"));
            } else if wide_symbols.len() == 8 {
                wide_symbols.push("...".to_string());
            }
            continue;
        }
        functions.push(FunctionSymbol {
            name: name.to_string(),
            address,
            size: symbol.size(),
            global: symbol.is_global(),
        });
    }
    if !wide_symbols.is_empty() {
        return Err((
            -7,
            "symbol-address-too-wide",
            format!(
                "refusing ELF: text symbol(s) at or above 2^32 are not supported                  (would be truncated by 32-bit-addressed consumers): {}",
                wide_symbols.join(", ")
            ),
        ));
    }
    if file.entry() >= 1u64 << 32 {
        return Err((
            -7,
            "symbol-address-too-wide",
            format!(
                "refusing ELF: entry point 0x{:x} is at or above 2^32",
                file.entry()
            ),
        ));
    }
    functions.sort_by(|a, b| a.address.cmp(&b.address).then_with(|| a.name.cmp(&b.name)));
    functions.dedup_by(|a, b| a.name == b.name && a.address == b.address && a.size == b.size);

    // Copy every DWARF section addr2line/gimli may need.  Missing sections
    // are empty slices, which is exactly how a no-debug-info ELF should be
    // represented: load succeeds, line lookup honestly finds nothing.
    let mut section_bytes: Vec<Vec<u8>> = Vec::new();
    let mut section_index: BTreeMap<&'static str, usize> = BTreeMap::new();
    let dwarf_sections = DwarfSections::load(|id| -> Result<usize, String> {
        let name = id.name();
        let data = match file.section_by_name(name) {
            Some(section) => section
                .uncompressed_data()
                .map_err(|e| format!("could not read {name}: {e}"))?
                .into_owned(),
            None => Vec::new(),
        };
        let idx = section_bytes.len();
        section_bytes.push(data);
        section_index.insert(name, idx);
        Ok(idx)
    })
    .map_err(|e| (-5, "dwarf-section-error", e))?;

    let has_debug_info = section_index
        .get(".debug_info")
        .map(|&idx| !section_bytes[idx].is_empty())
        .unwrap_or(false);
    let has_line_info = section_index
        .get(".debug_line")
        .map(|&idx| !section_bytes[idx].is_empty())
        .unwrap_or(false);

    // Leak the section storage for the loaded ELF's lifetime; see the
    // SymbolState comment.  The slices handed to gimli/addr2line are then
    // genuinely 'static and cannot dangle when JS reuses its input buffer.
    let leaked_sections: &'static [Vec<u8>] = Box::leak(section_bytes.into_boxed_slice());
    let dwarf =
        dwarf_sections.borrow(|idx: &usize| EndianSlice::new(&leaked_sections[*idx], LittleEndian));

    let mut compilation_units = 0usize;
    let mut dwarf_versions = Vec::new();
    let mut unit_names = Vec::new();
    let mut location_expression_count = 0usize;
    let mut frame_base_expression_count = 0usize;
    let mut lines = Vec::new();
    let mut wide_line_rows = 0usize;

    if has_debug_info {
        let mut units = dwarf.units();
        while let Some(header) = units.next().map_err(|e| {
            (
                -6,
                "dwarf-parse-error",
                format!("bad DWARF unit header: {e}"),
            )
        })? {
            compilation_units += 1;
            dwarf_versions.push(header.version());
            let unit = dwarf
                .unit(header)
                .map_err(|e| (-6, "dwarf-parse-error", format!("bad DWARF unit: {e}")))?;
            if let Some(name) = unit.name.clone().and_then(reader_to_string) {
                unit_names.push(normalize_path(&name));
            }

            // Count location expressions without evaluating them.  Item
            // 4.1 explicitly leaves variable-location evaluation for later;
            // the count proves whether this ELF carries such expressions.
            let mut entries = unit.entries();
            while let Some((_depth, entry)) = entries
                .next_dfs()
                .map_err(|e| (-6, "dwarf-parse-error", format!("bad DWARF DIE: {e}")))?
            {
                let mut attrs = entry.attrs();
                while let Some(attr) = attrs
                    .next()
                    .map_err(|e| (-6, "dwarf-parse-error", format!("bad DWARF attribute: {e}")))?
                {
                    match attr.name() {
                        gimli::constants::DW_AT_location => {
                            location_expression_count += 1;
                        }
                        gimli::constants::DW_AT_frame_base => {
                            frame_base_expression_count += 1;
                        }
                        _ => {}
                    }
                }
            }

            if let Some(program) = unit.line_program.clone() {
                let header = program.header().clone();
                let mut rows = program.rows();
                while let Some((_header, row)) = rows
                    .next_row()
                    .map_err(|e| (-6, "dwarf-parse-error", format!("bad DWARF line row: {e}")))?
                {
                    if row.end_sequence() {
                        if row.address() >= 1u64 << 32 {
                            wide_line_rows += 1;
                            continue;
                        }
                        lines.push(LineRow {
                            address: row.address(),
                            file: String::new(),
                            line: 0,
                            column: None,
                            end_sequence: true,
                        });
                        continue;
                    }
                    let Some(line) = row.line() else {
                        continue;
                    };
                    let Some(file_entry) = row.file(&header) else {
                        continue;
                    };
                    let Some(file_name) = attr_to_string(&dwarf, &unit, file_entry.path_name())
                    else {
                        continue;
                    };
                    let directory = file_entry
                        .directory(&header)
                        .and_then(|value| attr_to_string(&dwarf, &unit, value));
                    let path = normalize_path(&join_dwarf_path(directory, file_name));
                    if row.address() >= 1u64 << 32 {
                        wide_line_rows += 1;
                        continue;
                    }
                    let address = row.address();
                    let Ok(line) = u32::try_from(line.get()) else {
                        continue;
                    };
                    let column = match row.column() {
                        gimli::ColumnType::Column(c) => u32::try_from(c.get()).ok(),
                        gimli::ColumnType::LeftEdge => None,
                    };
                    lines.push(LineRow {
                        address,
                        file: path,
                        line,
                        column,
                        end_sequence: false,
                    });
                }
            }
        }
    }

    if wide_line_rows > 0 {
        return Err((
            -7,
            "symbol-address-too-wide",
            format!(
                "refusing ELF: {wide_line_rows} DWARF line row(s) at or above 2^32                  are not supported (would be truncated by 32-bit-addressed consumers)"
            ),
        ));
    }
    lines.sort_by(|a, b| {
        a.address
            .cmp(&b.address)
            .then_with(|| a.end_sequence.cmp(&b.end_sequence))
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });

    let context = if has_debug_info {
        Some(Context::from_dwarf(dwarf).map_err(|e| {
            (
                -6,
                "dwarf-parse-error",
                format!("addr2line could not build a context: {e}"),
            )
        })?)
    } else {
        None
    };

    Ok(SymbolState {
        loaded: true,
        entry: file.entry(),
        architecture: format!("{:?}", file.architecture()),
        is_64: file.is_64(),
        little_endian: file.is_little_endian(),
        has_debug_info,
        has_line_info,
        compilation_units,
        dwarf_versions,
        unit_names,
        location_expression_count,
        frame_base_expression_count,
        functions,
        lines,
        context,
        _section_bytes: Some(leaked_sections),
    })
}

fn function_at(state: &SymbolState, address: u64) -> Option<&FunctionSymbol> {
    state.functions.iter().find(|f| {
        address >= f.address && (f.size == 0 || address < f.address.saturating_add(f.size))
    })
}

/// Reserve the JS-writable input buffer.  Returns its pointer, or 0 for a
/// negative/oversized capacity.  The pointer is only valid until the next
/// symbol-layer call.
#[no_mangle]
pub extern "C" fn sym_input_reserve(capacity: i32) -> i32 {
    if !(0..=MAX_INPUT_BYTES).contains(&capacity) {
        return 0;
    }
    INPUT.with(|input| {
        let mut input = input.borrow_mut();
        input.clear();
        input.resize(capacity as usize, 0);
        input.as_mut_ptr() as i32
    })
}

/// Pointer to the current JSON output document.  Copy it before the next
/// symbol-layer call.
#[no_mangle]
pub extern "C" fn sym_output_ptr() -> i32 {
    OUTPUT.with(|output| output.borrow().as_ptr() as i32)
}

/// Byte length of the current JSON output document.  This is needed after
/// `sym_load_elf`, whose return value is a status rather than a length;
/// query exports also return this same length directly.
#[no_mangle]
pub extern "C" fn sym_output_len() -> i32 {
    OUTPUT.with(|output| output.borrow().len() as i32)
}

/// Load the ELF whose `len` bytes JS wrote into the input buffer.
/// Returns 0 on success; negative on failure.  Either way the output
/// buffer contains a JSON status document.  A failed load clears any
/// previously loaded symbols, so stale locations are never served for a
/// file that failed to load.
#[no_mangle]
pub extern "C" fn sym_load_elf(len: i32) -> i32 {
    if len < 0 || len > MAX_INPUT_BYTES {
        STATE.with(|state| *state.borrow_mut() = SymbolState::default());
        return load_error(
            -1,
            "bad-length",
            "ELF length is outside the supported range",
        );
    }
    let bytes = INPUT.with(|input| {
        let input = input.borrow();
        if (len as usize) > input.len() {
            None
        } else {
            Some(input[..len as usize].to_vec())
        }
    });
    let Some(bytes) = bytes else {
        STATE.with(|state| *state.borrow_mut() = SymbolState::default());
        return load_error(
            -1,
            "bad-length",
            "ELF length exceeds the reserved input buffer",
        );
    };

    match parse_elf(&bytes) {
        Ok(parsed) => {
            let json = format!(
                "{{\"ok\":true,\"status\":0,\"entry\":{},\"architecture\":{},\"is64\":{},\"littleEndian\":{},\"hasDebugInfo\":{},\"hasLineInfo\":{},\"compilationUnits\":{},\"dwarfVersions\":[{}],\"unitNames\":[{}],\"functionCount\":{},\"lineRowCount\":{},\"locationExpressionCount\":{},\"frameBaseExpressionCount\":{}}}",
                parsed.entry,
                json_escape(&parsed.architecture),
                parsed.is_64,
                parsed.little_endian,
                parsed.has_debug_info,
                parsed.has_line_info,
                parsed.compilation_units,
                parsed
                    .dwarf_versions
                    .iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
                parsed
                    .unit_names
                    .iter()
                    .map(|n| json_escape(n))
                    .collect::<Vec<_>>()
                    .join(","),
                parsed.functions.len(),
                parsed.lines.iter().filter(|r| !r.end_sequence).count(),
                parsed.location_expression_count,
                parsed.frame_base_expression_count,
            );
            STATE.with(|state| *state.borrow_mut() = parsed);
            set_output(json);
            0
        }
        Err((status, kind, message)) => {
            STATE.with(|state| *state.borrow_mut() = SymbolState::default());
            load_error(status, kind, &message)
        }
    }
}

/// Address -> location.  Returns the JSON byte length.  `found` is true
/// only when addr2line/DWARF supplied a file and line; a containing
/// function symbol may still be reported with `file`/`line` null.
#[no_mangle]
pub extern "C" fn sym_lookup_address(address: i32) -> i32 {
    lookup_address_inner(address as u32 as u64)
}

/// Address -> location for a full 64-bit PC (phase 4 ring v2):
/// `address_lo`/`address_hi` are the PC halves. Same JSON as
/// `sym_lookup_address`; `address` is the full value (exact in a
/// JS number below 2^53, the stated bound for PCs). Loaded
/// symbols/line rows are all below 2^32 (load refuses wider), so
/// a PC at or above 2^32 honestly finds no function/line unless
/// DWARF itself resolves it.
#[no_mangle]
pub extern "C" fn sym_lookup_address64(address_lo: i32, address_hi: i32) -> i32 {
    let address = (address_lo as u32 as u64) | ((address_hi as u32 as u64) << 32);
    lookup_address_inner(address)
}

fn lookup_address_inner(address: u64) -> i32 {
    let json = STATE.with(|state| {
        let state = state.borrow();
        if !state.loaded {
            return "{\"ok\":false,\"found\":false,\"error\":\"no-elf-loaded\",\"function\":null,\"file\":null,\"line\":null,\"column\":null}".to_string();
        }

        let symbol_function = function_at(&state, address).map(|f| f.name.clone());
        let mut dwarf_function: Option<String> = None;
        let mut file: Option<String> = None;
        let mut line: Option<u32> = None;
        let mut column: Option<u32> = None;

        if let Some(context) = &state.context {
            if let Ok(mut frames) = context.find_frames(address).skip_all_loads() {
                if let Ok(Some(frame)) = frames.next() {
                    if let Some(function) = frame.function {
                        dwarf_function = Some(
                            function
                                .demangle()
                                .map(|s| s.into_owned())
                                .unwrap_or_else(|_| function.raw_name().map(|s| s.into_owned()).unwrap_or_default()),
                        );
                    }
                    if let Some(location) = frame.location {
                        file = location.file.map(normalize_path);
                        line = location.line;
                        column = location.column;
                    }
                }
            }
            if file.is_none() || line.is_none() {
                if let Ok(Some(location)) = context.find_location(address) {
                    if file.is_none() {
                        file = location.file.map(normalize_path);
                    }
                    if line.is_none() {
                        line = location.line;
                    }
                    if column.is_none() {
                        column = location.column;
                    }
                }
            }
        }

        // addr2line chooses the last of tcc's duplicate-address rows
        // (hello.c:44 at fib entry).  The recorded symbol-layer rule is
        // the earliest line at the governing row address, with all
        // distinct lines exposed as alternates.  Extracted rows also make
        // the honest sequence boundary explicit: after an end-sequence
        // row there is no source location.  The function symbol, if any,
        // remains separate from the line result.
        let mut alternate_lines: Vec<u32> = Vec::new();
        let governing = state
            .lines
            .iter()
            .filter(|row| row.address <= address)
            .max_by_key(|row| row.address);
        match governing {
            Some(row) if !row.end_sequence => {
                let row_address = row.address;
                let mut same_address: Vec<&LineRow> = state
                    .lines
                    .iter()
                    .filter(|r| !r.end_sequence && r.address == row_address)
                    .collect();
                same_address.sort_by(|a, b| {
                    a.line
                        .cmp(&b.line)
                        .then_with(|| a.file.cmp(&b.file))
                });
                if let Some(first) = same_address.first().copied() {
                    file = Some(first.file.clone());
                    line = Some(first.line);
                    column = first.column;
                    for r in same_address {
                        if r.file == first.file && !alternate_lines.contains(&r.line) {
                            alternate_lines.push(r.line);
                        }
                    }
                }
            }
            _ => {
                file = None;
                line = None;
                column = None;
            }
        }

        let function = dwarf_function.or(symbol_function);
        let found = file.is_some() && line.is_some();
        format!(
            "{{\"ok\":true,\"found\":{},\"address\":{},\"function\":{},\"file\":{},\"line\":{},\"column\":{},\"alternateLines\":[{}]}}",
            found,
            address,
            opt_string_json(function.as_deref()),
            opt_string_json(file.as_deref()),
            opt_u32_json(line),
            opt_u32_json(column),
            alternate_lines
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(","),
        )
    });
    set_output(json)
}

/// File:line -> address.  JS writes the UTF-8 file path into the input
/// buffer and passes its byte length plus the 1-based requested line.
/// Returns the JSON byte length.  See the module docs for the
/// blank/comment-line and path rules.
#[no_mangle]
pub extern "C" fn sym_lookup_line(path_len: i32, requested_line: i32) -> i32 {
    if path_len < 0 || path_len > MAX_INPUT_BYTES || requested_line <= 0 {
        return set_output(
            "{\"ok\":false,\"found\":false,\"error\":\"bad-argument\",\"address\":null,\"actualLine\":null}"
                .to_string(),
        );
    }
    let requested_path = INPUT.with(|input| {
        let input = input.borrow();
        if (path_len as usize) > input.len() {
            None
        } else {
            Some(String::from_utf8_lossy(&input[..path_len as usize]).into_owned())
        }
    });
    let Some(requested_path) = requested_path else {
        return set_output(
            "{\"ok\":false,\"found\":false,\"error\":\"bad-argument\",\"address\":null,\"actualLine\":null}"
                .to_string(),
        );
    };

    let json = STATE.with(|state| {
        let state = state.borrow();
        if !state.loaded {
            return "{\"ok\":false,\"found\":false,\"error\":\"no-elf-loaded\",\"address\":null,\"actualLine\":null}".to_string();
        }
        let requested_line = requested_line as u32;
        let mut candidates: Vec<&LineRow> = state
            .lines
            .iter()
            .filter(|row| {
                !row.end_sequence
                    && row.line >= requested_line
                    && paths_match(&requested_path, &row.file)
            })
            .collect();
        candidates.sort_by(|a, b| {
            a.line
                .cmp(&b.line)
                .then_with(|| a.address.cmp(&b.address))
                .then_with(|| a.file.cmp(&b.file))
        });
        match candidates.first() {
            Some(row) => format!(
                "{{\"ok\":true,\"found\":true,\"requestedFile\":{},\"file\":{},\"requestedLine\":{},\"actualLine\":{},\"address\":{},\"column\":{}}}",
                json_escape(&normalize_path(&requested_path)),
                json_escape(&row.file),
                requested_line,
                row.line,
                row.address,
                opt_u32_json(row.column),
            ),
            None => format!(
                "{{\"ok\":false,\"found\":false,\"error\":\"line-not-found\",\"requestedFile\":{},\"requestedLine\":{},\"address\":null,\"actualLine\":null}}",
                json_escape(&normalize_path(&requested_path)),
                requested_line,
            ),
        }
    });
    set_output(json)
}

/// List all defined text/function symbols, sorted by address then name.
/// Returns the JSON byte length.
#[no_mangle]
pub extern "C" fn sym_list_functions() -> i32 {
    let json = STATE.with(|state| {
        let state = state.borrow();
        if !state.loaded {
            return "{\"ok\":false,\"error\":\"no-elf-loaded\",\"functions\":[]}".to_string();
        }
        let functions = state
            .functions
            .iter()
            .map(|f| {
                format!(
                    "{{\"name\":{},\"address\":{},\"size\":{},\"global\":{}}}",
                    json_escape(&f.name),
                    f.address,
                    f.size,
                    f.global
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!("{{\"ok\":true,\"functions\":[{}]}}", functions)
    });
    set_output(json)
}

/// Look up a function by exact name.  JS writes the UTF-8 name into the
/// input buffer and passes its byte length.  Returns the JSON byte length.
#[no_mangle]
pub extern "C" fn sym_lookup_function(name_len: i32) -> i32 {
    if name_len < 0 || name_len > MAX_INPUT_BYTES {
        return set_output(
            "{\"ok\":false,\"found\":false,\"error\":\"bad-argument\",\"address\":null,\"size\":null}"
                .to_string(),
        );
    }
    let name = INPUT.with(|input| {
        let input = input.borrow();
        if (name_len as usize) > input.len() {
            None
        } else {
            Some(String::from_utf8_lossy(&input[..name_len as usize]).into_owned())
        }
    });
    let Some(name) = name else {
        return set_output(
            "{\"ok\":false,\"found\":false,\"error\":\"bad-argument\",\"address\":null,\"size\":null}"
                .to_string(),
        );
    };
    let json = STATE.with(|state| {
        let state = state.borrow();
        if !state.loaded {
            return "{\"ok\":false,\"found\":false,\"error\":\"no-elf-loaded\",\"address\":null,\"size\":null}".to_string();
        }
        match state.functions.iter().find(|f| f.name == name) {
            Some(f) => format!(
                "{{\"ok\":true,\"found\":true,\"name\":{},\"address\":{},\"size\":{},\"global\":{}}}",
                json_escape(&f.name),
                f.address,
                f.size,
                f.global
            ),
            None => format!(
                "{{\"ok\":false,\"found\":false,\"error\":\"function-not-found\",\"name\":{},\"address\":null,\"size\":null}}",
                json_escape(&name)
            ),
        }
    });
    set_output(json)
}

/// Instruction length in bytes for the recorded RV32I+M+RVC subset.
/// Bits [1:0] != 0b11 -> 2; otherwise -> 4.
#[no_mangle]
pub extern "C" fn sym_instruction_length(word: i32) -> i32 {
    if (word as u32) & 0b11 == 0b11 {
        4
    } else {
        2
    }
}

/// Decode one instruction at `address` from the 32-bit `word` JS read
/// there (for a compressed instruction only the low halfword is the
/// instruction; the high halfword is the next instruction's bits and
/// is ignored).  Returns the JSON byte length.  See the module docs
/// for the base rule and the honest-error contract.  Works with no
/// ELF loaded (base defaults to Rv32), so an address-only session
/// still disassembles.
#[no_mangle]
pub extern "C" fn sym_disassemble(address: i32, word: i32) -> i32 {
    use rv_isa::{Base, CompressedInstruction, Instruction, RegisterStyle};

    let address = address as u32;
    let word = word as u32;
    let base = STATE.with(|state| {
        let state = state.borrow();
        if state.loaded && state.is_64 {
            Base::Rv64
        } else {
            Base::Rv32
        }
    });
    let other = match base {
        Base::Rv32 => Base::Rv64,
        Base::Rv64 => Base::Rv32,
    };
    let base_name = match base {
        Base::Rv32 => "rv32",
        Base::Rv64 => "rv64",
    };

    // (len, mnemonic, text, error)
    let (len, mnemonic, text, error): (u32, Option<String>, Option<String>, Option<&str>) =
        if word & 0b11 != 0b11 {
            let half = (word & 0xffff) as u16;
            match CompressedInstruction::decode_for(half, base) {
                Ok(instr) => (
                    2,
                    Some(instr.spec().name.to_string()),
                    Some(instr.disassemble(address, RegisterStyle::Abi)),
                    None,
                ),
                Err(_) => match CompressedInstruction::decode_for(half, other) {
                    Ok(instr) => (
                        2,
                        Some(instr.spec().name.to_string()),
                        Some(instr.disassemble(address, RegisterStyle::Abi)),
                        Some(match base {
                            Base::Rv32 => "needs-rv64",
                            Base::Rv64 => "only-rv32",
                        }),
                    ),
                    Err(_) => (2, None, None, Some("illegal")),
                },
            }
        } else {
            match Instruction::decode_for(word, base) {
                Ok(instr) => (
                    4,
                    Some(instr.spec().name.to_string()),
                    Some(instr.disassemble(address, RegisterStyle::Abi)),
                    None,
                ),
                // rv-isa's table ends at I+M+C; the A / Zicsr /
                // Zifencei / privileged-system encodings are
                // host_sym's own extension decode (ext_disasm),
                // consulted only for words rv-isa rejected, in an
                // encoding space disjoint from rv-isa's table.
                Err(_) => match ext_disasm::decode_ext(word, base) {
                    Some(ext) => (
                        4,
                        Some(ext.mnemonic),
                        Some(ext.text),
                        if ext.other_base_only {
                            Some(match base {
                                Base::Rv32 => "needs-rv64",
                                Base::Rv64 => "only-rv32",
                            })
                        } else {
                            None
                        },
                    ),
                    None => match Instruction::decode_for(word, other) {
                        Ok(instr) => (
                            4,
                            Some(instr.spec().name.to_string()),
                            Some(instr.disassemble(address, RegisterStyle::Abi)),
                            Some(match base {
                                Base::Rv32 => "needs-rv64",
                                Base::Rv64 => "only-rv32",
                            }),
                        ),
                        Err(_) => (4, None, None, Some("illegal")),
                    },
                },
            }
        };

    set_output(format!(
        "{{\"ok\":true,\"address\":{},\"word\":{},\"len\":{},\"base\":{},\"mnemonic\":{},\"text\":{},\"error\":{}}}",
        address,
        word,
        len,
        json_escape(base_name),
        opt_string_json(mnemonic.as_deref()),
        opt_string_json(text.as_deref()),
        opt_string_json(error),
    ))
}
