// ============================================
// KDB Types - Matching New KDB Proto Structure
// ============================================
// These types match the protobuf definitions in interpreter/proto/kdb.proto
// Field names are converted to camelCase for JavaScript conventions
//
// Key changes:
// - Module.id removed (use array index + 1)
// - Module.fullName removed (calculate dynamically)
// - Signal split into SignalDef and SignalInst
// - SignalInst stored in global array allSignalInsts

/**
 * KDB Header
 */
export interface KDBHeader {
  version: string;
  projectName: string;  // proto: project_name
  createdAt: string;    // proto: created_at
}

/**
 * Source File Info (metadata only, small data)
 * Stored separately from content for efficient access
 */
export interface SourceFileInfo {
  id: number;
  path: string;
  name: string;
  fullName: string;
  totalLines: number;  // proto: total_lines - Total number of lines in the source file
  kdbId: string;       // Associated KDB ID
}

/**
 * Source File Content (large data, loaded on demand)
 * Stored separately from info for efficient memory usage
 */
export interface SourceFileContent {
  id: number;
  content: string;
  kdbId: string;       // Associated KDB ID
}

/**
 * Source File (combined, for backward compatibility)
 * @deprecated Use SourceFileInfo and SourceFileContent separately
 */
export interface SourceFile {
  id: number;
  path: string;
  content: string;
  totalLines: number;
}

/**
 * Source Location
 */
export interface SourceLocation {
  fileId: number;  // proto: file_id
  line: number;
}

/**
 * Module Source Location (with start/end line)
 */
export interface ModuleSourceLocation {
  fileId: number;   // proto: file_id
  startLine: number; // proto: start_line
  endLine: number;   // proto: end_line
}

/**
 * Signal Type Enum
 */
export enum SignalType {
  UNKNOWN = 0,
  WIRE = 1,
  REG = 2,
  LOGIC = 3,
  BIT = 4,
  INTEGER = 5,
  REAL = 6,
  PARAMETER = 7,
  LOCALPARAM = 8,
  STRUCT = 9,
  UNION = 10,
  PACKED_STRUCT = 11,
  ENUM = 12,
}

/**
 * Port Direction Enum
 */
export enum PortDirection {
  UNKNOWN = 0,
  INPUT = 1,
  OUTPUT = 2,
  INOUT = 3,
}

/**
 * One dimension of an array-typed signal (e.g. [3:0][7:0] -> two entries).
 * Mirrors the proto SignalArrayDim (size, msb, lsb).
 */
export interface SignalArrayDim {
  size: number;  // number of elements in this dimension
  msb: number;   // declared left bound (inclusive)
  lsb: number;   // declared right bound (inclusive)
}

/**
 * A single enum literal (name <-> value mapping) used to display enum
 * literals in the waveform instead of raw numeric values.
 */
export interface EnumLiteral {
  name: string;
  value: number;
}

/**
 * Signal Definition (stored in Definition modules)
 * Contains static information shared among all instances
 */
export interface SignalDef {
  name: string;
  type: SignalType;
  declaration?: SourceLocation;
  direction: PortDirection;
  // ---- Structured / complex type support ----
  typeName?: string;        // resolved struct/union/alias type name (e.g. "req_t")
  isPacked?: boolean;       // true for `struct packed` / `union packed`
  arrayDims?: SignalArrayDim[]; // outermost first; empty for scalars
  members?: SignalDef[];    // recursive; non-empty for STRUCT/UNION
  msb?: number;             // bit bounds for leaf / packed signals
  lsb?: number;
  enumLiterals?: EnumLiteral[]; // non-empty for ENUM; name<->value mapping
  isSigned?: boolean; // signed type; DEC display sign-extends
  // Resolved definition site of `typeName`, looked up from the KDB's
  // deduplicated TypeDefinition table. Present only when the type name matches
  // a registered definition (used for "jump to definition").
  typeLocation?: SourceLocation;
}

/**
 * Definition site of a user-defined SystemVerilog type (struct/union/enum/
 * typedef alias). Stored once per unique type name in the KDB and referenced
 * from SignalDef.typeName.
 */
export interface TypeDefinition {
  name: string;       // fully-qualified type alias (e.g. "ariane_pkg::frontend_exception_t")
  kind: SignalType;   // STRUCT / UNION / ENUM / scalar for plain typedefs
  fileId: number;     // source file where the type is defined
  startLine: number;  // 1-based line of the `struct`/`union`/`enum`/`typedef`
  endLine: number;    // 1-based closing `}` line (best-effort)
  isPacked: boolean;  // true for `struct packed` / `union packed`
  enumLiterals?: EnumLiteral[]; // non-empty for ENUM; name<->value mapping
}

/**
 * Driver Location - combines signal ID and source location
 * Matches proto: DriverLocation
 */
export interface DriverLocation {
  driverSignalGlobalId: number;  // proto: driver_signal_global_id
  line: number;                  // Source line number
  kind: DriverKind;              // proto: kind (assignment kind of this edge)
  edgeTriggered: boolean;        // proto: edge_triggered (driving stmt in a clocked process)
}

/**
 * Assignment kind of a driver edge - mirrors the proto DriverKind
 * enum (interpreter/proto/kdb.proto). A NONBLOCKING edge with
 * edgeTriggered set is a flop boundary for path tracing.
 */
export enum DriverKind {
  Unknown = 0,
  Blocking = 1,      // procedural =
  NonBlocking = 2,   // procedural <=
  ContAssign = 3,    // continuous assign
  Port = 4,          // module port connection
}

/**
 * Load Location - the dual of DriverLocation: this signal is READ BY
 * loadSignalGlobalId; the reading assignment is at `line` (which lives in
 * the load signal's def-module file). Not stored in the KDB: derived
 * client-side by inverting every DriverLocation (see kdbManager).
 */
export interface LoadLocation {
  loadSignalGlobalId: number;
  line: number;                  // Source line number
  kind: DriverKind;              // Assignment kind of the reading edge (dual of the driver edge)
  edgeTriggered: boolean;        // Driving stmt of the dual driver edge sits in a clocked process
}

/**
 * Signal Instance (stored in global allSignalInsts array)
 * Contains instance-specific information
 * Updated to match proto: SignalInst with driver_locations
 */
export interface SignalInst {
  msb: number;
  lsb: number;
  parentModuleId: number;        // proto: parent_module_id
  driverLocations: DriverLocation[];  // proto: driver_locations
}

/**
 * Module - can be a module definition or an instance
 * Note: id is implicit (array index + 1)
 * Note: fullName is calculated dynamically from parent chain
 */
export interface Module {
  // Note: id is implicit - use array index + 1
  name: string;
  // Note: fullName removed - calculate dynamically
  parentModuleId: number;     // proto: parent_module_id, 0 for top-level
  definition: ModuleSourceLocation;  // Replaces fileId + declaration
  signalDefs: SignalDef[];    // proto: signal_defs (only for definitions)
  isInstance: boolean;        // proto: is_instance
  childModuleIds: number[];   // proto: child_module_ids
  defModuleId: number;        // proto: def_module_id, 0 if this is a definition
  signalInstsStartId: number; // proto: signal_insts_start_id, index in allSignalInsts
  // Note: signal count = signalDefs.length (for def) or defModule's signalDefs.length (for instance)
}

/**
 * Design Hierarchy
 */
export interface DesignHierarchy {
  topModuleId: number;        // proto: top_module_id
  moduleIds: number[];        // proto: module_ids
}

/**
 * Knowledge Base - Complete design representation
 */
export interface KnowledgeBase {
  header: KDBHeader;
  files: SourceFile[];
  modules: Module[];          // All modules, index 0 = ID 1
  hierarchies: DesignHierarchy[];
  allSignalInsts: SignalInst[];  // proto: all_signal_insts, global signal instances
  typeDefinitions?: TypeDefinition[];  // proto: type_definitions (deduplicated)
}

// ============================================
// Helper Types for UI (computed on demand)
// ============================================

/**
 * Signal with full information (computed from SignalDef + SignalInst)
 * This is what UI components work with
 * Updated to use DriverLocation for driver information
 */
export interface Signal {
  // Global ID in allSignalInsts array
  globalId: number;
  // Local index within module (0-based)
  localIndex: number;
  // Signal name (from SignalDef)
  name: string;
  // Full hierarchical name (computed on demand)
  fullName: string;
  // Signal type (from SignalDef)
  signalType: SignalType;
  // Port direction (from SignalDef)
  direction: PortDirection;
  // Bit width (from SignalInst)
  msb: number;
  lsb: number;
  // Declaration location (from SignalDef)
  declaration?: SourceLocation;
  // Driver locations - combines signal ID and source line (from SignalInst)
  driverLocations: DriverLocation[];
  // Parent module ID (from SignalInst)
  parentModuleId: number;
  // ---- Structured / complex type support ----
  typeName?: string;
  isPacked?: boolean;
  arrayDims?: SignalArrayDim[];
  // True when this signal is an UNPACKED array: the waveform stores each
  // element as its own signal (`name[i]`), and no single vector exists under
  // the array's own name. Set by the waveform view when it discovers indexed
  // element signals on the server for a KDB signal whose name has none (the
  // KDB cannot carry the dimension for variable-declared unpacked arrays —
  // Surelog's UHDM emits them as plain nets and drops the dimension).
  unpackedArray?: boolean;
  // Resolved waveform (server/FST) path matched when this signal was
  // added to a waveform tab, e.g. KDB `soc.dut.clk_i` matched FST
  // `soc.soc.dut.clk_i`. Waveform search must look up THIS name;
  // rebuilding it from tab prefix settings loses the match whenever
  // the local prefix is empty but the server prefix is not.
  waveSignalName?: string;
  // True when this signal was derived from the waveform (FST)
  // itself because no KDB is loaded: fullName IS the exact FST
  // path (identity prefix mapping), and there is no KDB
  // declaration/driver info behind it.
  fstDerived?: boolean;
  members?: SignalDef[];
  enumLiterals?: EnumLiteral[]; // non-empty for ENUM; name<->value mapping
  isSigned?: boolean; // signed type; DEC display sign-extends
}

/**
 * Module with computed full name
 * This is what UI components work with
 */
export interface ModuleWithFullName extends Module {
  // Module ID (1-based, computed from array index)
  id: number;
  // Full hierarchical name (computed on demand)
  fullName: string;
}
