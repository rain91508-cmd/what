// Manual protobuf message definitions for KDB
// Based on interpreter/proto/kdb.proto - Updated for new structure
// Changes:
// - Signal split into SignalDef and SignalInst
// - Module.id removed (use array index + 1)
// - Module.full_name removed (calculate dynamically)
// - Module.file_id removed (use definition.file_id)
// - Module.declaration replaced with definition (ModuleSourceLocation)

use prost::Message;

/// KDB Header
#[derive(Clone, PartialEq, Message)]
pub struct KDBHeader {
    #[prost(string, tag = "1")]
    pub version: String,
    #[prost(string, tag = "2")]
    pub project_name: String,
    #[prost(string, tag = "3")]
    pub created_at: String,
}

/// Source File Content - stored as byte array (UTF-8 encoded)
/// Note: id removed, use array index + 1 as implicit ID
#[derive(Clone, PartialEq, Message)]
pub struct SourceFileContent {
    #[prost(bytes, tag = "1")]
    pub content: Vec<u8>,  // UTF-8 encoded file content
}

/// Source File Info - metadata for quick access without loading content
/// Note: id removed, use array index + 1 as implicit ID
#[derive(Clone, PartialEq, Message)]
pub struct SourceFileInfo {
    #[prost(string, tag = "1")]
    pub path: String,
    #[prost(uint32, tag = "2")]
    pub total_lines: u32,  // Total number of lines in the source file
    /// Line index for fast seeking: line_index_offset[n] = byte offset of line (256*n + 1)
    /// For example: line_index_offset[0] = offset of line 1, line_index_offset[1] = offset of line 257
    #[prost(uint32, repeated, tag = "3")]
    pub line_index_offset: Vec<u32>,
}

/// Source Location
#[derive(Clone, PartialEq, Message)]
pub struct SourceLocation {
    #[prost(uint32, tag = "1")]
    pub file_id: u32,
    #[prost(uint32, tag = "2")]
    pub line: u32,
}

/// Driver Location - combines signal ID and source location
#[derive(Clone, PartialEq, Message)]
pub struct DriverLocation {
    #[prost(uint64, tag = "1")]
    pub driver_signal_global_id: u64,
    #[prost(uint32, tag = "2")]
    pub line: u32,
    /// Assignment kind (proto DriverKind: 0 unknown, 1 blocking,
    /// 2 nonblocking, 3 cont_assign, 4 port). Absent in old KDBs.
    #[prost(uint32, tag = "3")]
    pub kind: u32,
    /// True when the driving statement sits in an edge-triggered
    /// process. Nonblocking + edge_triggered is a flop boundary.
    #[prost(bool, tag = "4")]
    pub edge_triggered: bool,
}

/// Module Source Location (with start/end line)
#[derive(Clone, PartialEq, Message)]
pub struct ModuleSourceLocation {
    #[prost(uint32, tag = "1")]
    pub file_id: u32,
    #[prost(uint32, tag = "2")]
    pub start_line: u32,
    #[prost(uint32, tag = "3")]
    pub end_line: u32,
}

/// Signal Type Enum
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum SignalType {
    Unknown = 0,
    Wire = 1,
    Reg = 2,
    Logic = 3,
    Bit = 4,
    Integer = 5,
    Real = 6,
    Parameter = 7,
    Localparam = 8,
    // Structured SystemVerilog types (recursive, see SignalDef.members)
    Struct = 9,      // unpacked / packed struct
    Union = 10,      // unpacked / packed union
    PackedStruct = 11,
    // SystemVerilog `enum` (underlying 4-state logic)
    Enum = 12,
}

/// Port Direction Enum
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum PortDirection {
    Unknown = 0,
    Input = 1,
    Output = 2,
    Inout = 3,
}

/// One dimension of an array-typed signal (e.g. [3:0][7:0] -> two entries).
/// Mirrors proto SignalArrayDim (size, msb, lsb).
#[derive(Clone, PartialEq, Message)]
pub struct SignalArrayDim {
    #[prost(uint32, tag = "1")]
    pub size: u32,
    #[prost(uint32, tag = "2")]
    pub msb: u32,
    #[prost(uint32, tag = "3")]
    pub lsb: u32,
}

/// A single enum literal (name <-> value). Mirrors proto EnumLiteral.
#[derive(Clone, PartialEq, Message)]
pub struct EnumLiteral {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(uint32, tag = "2")]
    pub value: u32,
}

/// Definition site of a user-defined SystemVerilog type (struct / union /
/// enum / typedef alias). Stored ONCE per unique type name at the KnowledgeBase
/// level and referenced from every SignalDef via its `type_name` string.
#[derive(Clone, PartialEq, Message)]
pub struct TypeDefinition {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(enumeration = "SignalType", tag = "2")]
    pub kind: i32,
    #[prost(uint32, tag = "3")]
    pub file_id: u32,
    #[prost(uint32, tag = "4")]
    pub start_line: u32,
    #[prost(uint32, tag = "5")]
    pub end_line: u32,
    #[prost(bool, tag = "6")]
    pub is_packed: bool,
    /// Non-empty for ENUM; name<->value mapping used to display literals.
    #[prost(message, repeated, tag = "7")]
    pub enum_literals: Vec<EnumLiteral>,
}

/// Signal Definition (stored in Definition modules)
/// Contains static information shared among all instances
/// Note: id removed, use array index as local index
#[derive(Clone, PartialEq, Message)]
pub struct SignalDef {
    // Note: id field removed - use array index as local index
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(enumeration = "SignalType", tag = "3")]
    pub r#type: i32,
    #[prost(message, optional, tag = "4")]
    pub declaration: Option<SourceLocation>,
    #[prost(enumeration = "PortDirection", tag = "5")]
    pub direction: i32,
    // ---- Structured / complex type support ----
    /// Resolved type name for structs/unions/type aliases (e.g. "req_t").
    #[prost(string, tag = "6")]
    pub type_name: String,
    /// true for `struct packed` / `union packed`.
    #[prost(bool, tag = "7")]
    pub is_packed: bool,
    /// Array dimensions, outermost first. Empty for scalar/non-array signals.
    #[prost(message, repeated, tag = "8")]
    pub array_dims: Vec<SignalArrayDim>,
    /// Recursive member list. Non-empty iff type is STRUCT/UNION/PACKED_STRUCT.
    /// Member names use the dotted form "parent.member" so KDB and FST agree.
    #[prost(message, repeated, tag = "9")]
    pub members: Vec<SignalDef>,
    /// Bit bounds for leaf or packed-struct/union signals (mirrors SignalInst).
    #[prost(uint32, tag = "10")]
    pub msb: u32,
    #[prost(uint32, tag = "11")]
    pub lsb: u32,
    /// Non-empty for ENUM; name<->value mapping used to display literals.
    #[prost(message, repeated, tag = "12")]
    pub enum_literals: Vec<EnumLiteral>,
    /// True when the signal's type is signed; DEC display sign-extends.
    #[prost(bool, tag = "13")]
    pub is_signed: bool,
}

/// Signal Instance (stored in global all_signal_insts array)
/// Contains instance-specific information
/// Note: id removed, use global array index
/// Note: full_name removed - dynamically reconstructed
#[derive(Clone, PartialEq, Message)]
pub struct SignalInst {
    // Note: id field removed - use global array index
    // Note: full_name removed - dynamically reconstructed from module hierarchy + signal name
    #[prost(uint32, tag = "3")]
    pub msb: u32,
    #[prost(uint32, tag = "4")]
    pub lsb: u32,
    #[prost(uint32, tag = "5")]
    pub parent_module_id: u32,
    #[prost(uint32, tag = "6")]
    pub driver_start: u32,
    #[prost(uint32, tag = "7")]
    pub driver_count: u32,
}

/// Module - can be a module definition or an instance
/// Note: id is implicit (array index + 1)
/// Note: full_name is calculated dynamically from parent chain
#[derive(Clone, PartialEq, Message)]
pub struct Module {
    // Note: id removed - use array index + 1 as implicit ID
    #[prost(string, tag = "1")]
    pub name: String,
    // Note: full_name removed - calculate dynamically
    #[prost(uint32, tag = "2")]
    pub parent_module_id: u32,
    // Note: file_id removed - use definition.file_id instead
    #[prost(message, optional, tag = "3")]
    pub definition: Option<ModuleSourceLocation>,
    #[prost(message, repeated, tag = "4")]
    pub signal_defs: Vec<SignalDef>,
    #[prost(bool, tag = "6")]
    pub is_instance: bool,
    #[prost(uint32, repeated, tag = "7")]
    pub child_module_ids: Vec<u32>,
    #[prost(uint32, tag = "8")]
    pub def_module_id: u32,  // 0 if this is a definition
    #[prost(uint32, tag = "9")]
    pub signal_insts_start_id: u32,  // Start index in all_signal_insts
    // Note: signal_insts_count removed - derived from signal_defs.len() or def_module's signal_defs.len()
}

/// Design Hierarchy
#[derive(Clone, PartialEq, Message)]
pub struct DesignHierarchy {
    #[prost(uint32, tag = "1")]
    pub top_module_id: u32,
    #[prost(uint32, repeated, tag = "2")]
    pub module_ids: Vec<u32>,
}

/// Knowledge Base - Complete design representation
#[derive(Clone, PartialEq, Message)]
pub struct KnowledgeBase {
    #[prost(message, optional, tag = "1")]
    pub header: Option<KDBHeader>,
    /// Note: SourceFile split into SourceFileInfo and SourceFileContent
    #[prost(message, repeated, tag = "2")]
    pub file_infos: Vec<SourceFileInfo>,      // File metadata (path, total_lines, line_index_offset)
    #[prost(message, repeated, tag = "3")]
    pub file_contents: Vec<SourceFileContent>, // File content (UTF-8 byte arrays)
    #[prost(message, repeated, tag = "4")]
    pub modules: Vec<Module>,
    #[prost(message, repeated, tag = "5")]
    pub hierarchies: Vec<DesignHierarchy>,
    // Global signal instances array for memory optimization
    #[prost(message, repeated, tag = "6")]
    pub all_signal_insts: Vec<SignalInst>,
    // Flat global driver-location array, indexed by SignalInst.driver_start.
    #[prost(message, repeated, tag = "7")]
    pub all_driver_locations: Vec<DriverLocation>,
    // Deduplicated table of user-defined type definitions (struct/union/enum/
    // typedef aliases). Referenced by SignalDef.type_name.
    #[prost(message, repeated, tag = "8")]
    pub type_definitions: Vec<TypeDefinition>,
}
