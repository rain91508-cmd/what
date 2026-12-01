#ifndef HWDA_INTERPRETER_KDB_BUILDER_H
#define HWDA_INTERPRETER_KDB_BUILDER_H

#include "types.h"
#include <string>
#include <vector>
#include <unordered_map>
#include <memory>
#include <iostream>

namespace hwda {
namespace kdb {
    class KnowledgeBase;
    class Module;
    class Signal;
    class SourceFile;
    class SourceLocation;
}
}

namespace hwda {
namespace interpreter {

enum class SignalType {
    UNKNOWN = 0,
    WIRE = 1,
    REG = 2,
    LOGIC = 3,
    BIT = 4,
    INTEGER = 5,
    REAL = 6,
    PARAMETER = 7,
    LOCALPARAM = 8,
    STRUCT = 9,        // unpacked / packed struct
    UNION = 10,        // unpacked / packed union
    PACKED_STRUCT = 11,
    ENUM = 12          // SystemVerilog `enum` (underlying 4-state logic)
    // Note: INPUT, OUTPUT, INOUT removed - use PortDirection for direction
};

enum class PortDirection {
    UNKNOWN = 0,
    INPUT = 1,
    OUTPUT = 2,
    INOUT = 3
};

// Source file content - stored separately for lazy loading
struct SourceFileContent {
    std::vector<uint8_t> data;  // UTF-8 encoded content as byte array
    
    std::string toString() const {
        return std::string(data.begin(), data.end());
    }
};

// Source file metadata - for quick access without loading content
struct SourceFileInfo {
    // Note: id removed, use array index + 1 as implicit ID
    std::string path;
    uint32_t totalLines = 0;  // Total number of lines in the file
    // Line index for fast seeking: lineIndexOffset[n] = byte offset of line (256*n + 1)
    std::vector<uint32_t> lineIndexOffset;
    
    // Get byte offset for a specific line (1-based)
    uint32_t getLineOffset(uint32_t lineNum) const;
    // Get line content from byte array
    std::string getLine(const SourceFileContent& content, uint32_t lineNum) const;
    std::string getRange(const SourceFileContent& content, uint32_t startLine, uint32_t startCol, 
                         uint32_t endLine, uint32_t endCol) const;
    
    // Efficient line range reading using index offset
    // Returns lines from startLine to endLine (inclusive) using index for fast seeking
    std::vector<std::string> getLineRange(const SourceFileContent& content, 
                                          uint32_t startLine, uint32_t endLine) const;
};

struct KdbSourceLocation {
    uint32_t fileId;  // Changed from uint64_t to uint32_t
    uint32_t line;
    // Note: columnStart and columnEnd removed - not needed
};

// Driver location - combines signal ID and source location
// Note: no id needed, stored as repeated field in SignalInst
// Driver edge assignment kind; values match the proto DriverKind
// enum (hwda::kdb::DRIVER_KIND_*) one-to-one.
enum DriverKind : uint8_t {
    kDriverKindUnknown = 0,
    kDriverKindBlocking = 1,
    kDriverKindNonBlocking = 2,
    kDriverKindContAssign = 3,
    kDriverKindPort = 4,
};

struct DriverLocation {
    uint64_t driverSignalGlobalId;  // Global ID in allSignalInsts array
    // Source line number. Guaranteed to live in the DRIVER signal's defModule
    // file (= its declaration file), so the viewer can resolve the file solely
    // from driverSignalGlobalId -> declaration.fileId and pair it with `line`
    // without any hierarchy guessing. For Case A (driver is a sub-instance
    // signal) this holds the driver's declaration line; for Case B (driver in
    // the parent scope) this holds the connection/assignment line, which lives
    // in the same file. No fileId stored (keeps KDB small).
    uint32_t line;
    // Assignment kind of this edge (DriverKind) and whether the
    // driving statement sits in an edge-triggered process. A
    // NONBLOCKING edge with edgeTriggered set is a flop boundary.
    uint8_t kind = kDriverKindUnknown;
    bool edgeTriggered = false;
};

struct KdbModuleSourceLocation {
    uint32_t fileId;
    uint32_t startLine;
    uint32_t endLine;
};

// One dimension of an array-typed signal (e.g. [3:0][7:0] -> two entries)
struct SignalArrayDimInfo {
    uint32_t size = 0;  // number of elements in this dimension
    uint32_t msb = 0;   // declared left bound (inclusive)
    uint32_t lsb = 0;   // declared right bound (inclusive)
};

// A single enum literal (name <-> value). Used to display enum literals in
// the waveform viewer instead of raw numeric values.
struct EnumLiteralInfo {
    std::string name;
    uint32_t value = 0;
};

// Definition site of a user-defined SystemVerilog type (struct/union/enum/
// typedef alias). Stored ONCE per unique type name at the KnowledgeBase level
// and referenced from every SignalDefInfo via its `typeName` string, so the
// (potentially large) source location is not duplicated across thousands of
// signals that share the same type.
struct TypeDefinitionInfo {
    std::string name;       // fully-qualified type alias (e.g. "ariane_pkg::frontend_exception_t")
    SignalType kind;        // STRUCT / UNION / ENUM / (scalar for plain typedefs)
    uint32_t fileId = 0;    // source file where the type is defined
    uint32_t startLine = 0; // 1-based line of the `struct`/`union`/`enum`/`typedef` keyword
    uint32_t endLine = 0;   // 1-based closing `}` line (best-effort; == startLine if unknown)
    bool isPacked = false;  // true for `struct packed` / `union packed`
    std::vector<EnumLiteralInfo> enumLiterals; // non-empty for ENUM
};

// Signal definition - shared between Definition and Instance
// Note: id removed, use array index as local index
struct SignalDefInfo {
    std::string name;  // Signal name (e.g., "mem_arvalid")
    SignalType type;
    KdbSourceLocation declaration;
    PortDirection direction;  // INPUT, OUTPUT, INOUT, or UNKNOWN for internal signals
    // ---- Structured / complex type support ----
    std::string typeName;      // resolved struct/union/alias type name (e.g. "req_t")
    bool isPacked = false;     // true for `struct packed` / `union packed`
    std::vector<SignalArrayDimInfo> arrayDims;  // outermost first; empty for scalars
    std::vector<SignalDefInfo> members;         // recursive; non-empty for STRUCT/UNION
    uint32_t msb = 0;          // bit bounds for leaf / packed signals
    uint32_t lsb = 0;
    std::vector<EnumLiteralInfo> enumLiterals;  // non-empty for ENUM
    bool isSigned = false;  // signed type (DEC display sign-extends)
};

// Signal instance - specific to each module instance
// Note: id removed, use module's signalInstsStartId + localIndex as global id
struct SignalInstInfo {
    // uint64_t id;  // REMOVED: Use global signal insts array index
    uint32_t localIndex;  // Index within module's signalInsts (0, 1, 2, ...)
    std::string fullName;  // Full hierarchical name (e.g., "work@dut.mem_arvalid")
    uint32_t msb = 0;
    uint32_t lsb = 0;
    uint32_t parentModuleId;  // Module instance ID that owns this signal
    // Phase 1: Store driver full names (before global IDs are assigned)
    std::vector<std::string> driverSignalFullNames;  // Temporary storage for Phase 1
    // Phase 2: Converted to driver locations (after commit)
    // Note: driverSignalGlobalIds and driverLines combined into DriverLocation
    std::vector<DriverLocation> driverLocations;  // Driver signal IDs and their source locations
};

// Deprecated: Keep for backward compatibility during transition
struct SignalInfo {
    uint64_t id;
    std::string name;
    std::string fullName;
    SignalType type;
    PortDirection direction;
    uint32_t msb = 0;
    uint32_t lsb = 0;
    KdbSourceLocation declaration;
    uint32_t parentModuleId;
    std::vector<uint64_t> driverSignalIds;
    std::vector<KdbSourceLocation> driverLines;
    // ---- Structured / complex type support (mirrors SignalDefInfo) ----
    std::string typeName;      // resolved struct/union/alias type name
    bool isPacked = false;     // true for `struct packed` / `union packed`
    std::vector<SignalArrayDimInfo> arrayDims;  // outermost first; empty for scalars
    std::vector<SignalDefInfo> members;         // recursive; non-empty for STRUCT/UNION
    std::vector<EnumLiteralInfo> enumLiterals;  // non-empty for ENUM
    bool isSigned = false;  // signed type (DEC display sign-extends)
};

struct ModuleInstanceInfo {
    uint32_t id;  // Changed from uint64_t to uint32_t
    std::string name;
    uint32_t moduleDefId;  // Changed from uint64_t to uint32_t
    uint32_t parentModuleId;  // Changed from uint64_t to uint32_t
    KdbSourceLocation declaration;
    
    struct PortConnection {
        uint64_t portId;  // Keep uint64_t for signal IDs
        std::string connectionExpr;
        uint64_t connectedSignalId;  // Keep uint64_t for signal IDs
    };
    std::vector<PortConnection> connections;
};

struct ModuleInfo {
    // Note: id removed, use array index + 1 as implicit ID
    std::string name;  // Instance: VpiName(), Definition: VpiDefName()
    // Note: fullName removed, reconstruct from hierarchy if needed
    KdbModuleSourceLocation definition;
    // Phase 1: Temporary storage for signal instances (before commit)
    std::vector<SignalDefInfo> signalDefs;  // Signal definitions (shared) - only for Definition
    std::vector<SignalInstInfo> signalInsts;  // Temporary storage (cleared after commit)
    // Phase 2: Global array references (after commit)
    uint32_t signalInstsStartId = 0;  // Start index in global allSignalInsts array
    bool signalInstsCommitted = false;  // Whether signal insts have been committed to global array
    
    // Get signal insts count - derived from signalDefs size
    uint32_t getSignalInstsCount() const {
        if (isInstance && externalSignalDefs) {
            // Instance: count equals Definition's signalDefs size
            return static_cast<uint32_t>(externalSignalDefs->size());
        }
        // Definition: count equals own signalDefs size
        return static_cast<uint32_t>(signalDefs.size());
    }
    // Deprecated: std::vector<SignalInfo> signals;
    std::vector<ModuleInstanceInfo> instances;
    uint32_t parentModuleId;  // 0 for top-level modules
    // Note: fileId removed, use definition.fileId instead
    bool isInstance;
    std::vector<uint32_t> childModuleIds;  // Direct child module IDs for hierarchy traversal
    uint32_t defModuleId;  // Definition module ID for instances (0 if this is a definition)
    // Note: defName removed - use getDefName() to get from defModuleId
    const std::vector<SignalDefInfo>* externalSignalDefs = nullptr;

    // Get signalDefs - for Definition use own, for Instance use external (from Definition)
    const std::vector<SignalDefInfo>& getSignalDefs() const {
        if (isInstance && externalSignalDefs) {
            return *externalSignalDefs;
        }
        return signalDefs;
    }

    // Check if signal insts have been committed to global array
    bool isSignalInstsCommitted() const {
        return signalInstsCommitted;
    }

    // Get signal instance by local index
    // Phase 1: from signalInsts vector
    // Phase 2: from global array (requires KdbBuilder pointer)
    SignalInstInfo* getSignalInst(uint32_t localIndex);
    const SignalInstInfo* getSignalInst(uint32_t localIndex) const;

    // Get global ID from local index
    uint64_t getSignalGlobalId(uint32_t localIndex) const {
        if (!signalInstsCommitted) {
            throw std::runtime_error("Cannot get global ID before commit phase");
        }
        return static_cast<uint64_t>(signalInstsStartId) + localIndex;
    }

    // Get local index from SignalInst pointer (for adding new signals)
    uint32_t getNextLocalIndex() const {
        return static_cast<uint32_t>(signalInsts.size());
    }

    // Add signal instance (Phase 1 only)
    void addSignalInst(SignalInstInfo&& inst) {
        if (signalInstsCommitted) {
            throw std::runtime_error("Cannot add signal after commit phase");
        }
        inst.localIndex = getNextLocalIndex();
        signalInsts.push_back(std::move(inst));
    }

    // Transition helper: Build SignalInfo vector from signalDefs and signalInsts
    // Automatically handles Definition vs Instance using getSignalDefs()
    std::vector<SignalInfo> getSignals() const;

    // Transition helper: Add signal by splitting into Def and Inst
    void addSignal(const SignalInfo& sig);
};

class KdbBuilder {
public:
    KdbBuilder();
    ~KdbBuilder();
    
    void setProjectName(const std::string& name);
    
    uint32_t addSourceFile(const std::string& path, const std::string& content);  // Changed return type
    
    bool setSourceFileContent(uint32_t fileId, const std::string& content);  // Changed parameter type
    
    std::string getSourceLine(uint32_t fileId, uint32_t line) const;  // Changed parameter type
    std::string getSourceRange(uint32_t fileId, uint32_t startLine, uint32_t startCol,
                               uint32_t endLine, uint32_t endCol) const;  // Changed parameter type
    std::string getSourceFileContent(uint32_t fileId) const;  // Changed parameter type
    
    // Efficient line range reading using index offset
    // Returns lines from startLine to endLine (inclusive)
    std::vector<std::string> getSourceLineRange(uint32_t fileId, uint32_t startLine, uint32_t endLine) const;
    
    uint32_t addModule(const ModuleInfo& module, const std::string& fullName);  // Changed return type, fullName for deduplication
    bool hasModule(const std::string& fullName) const;
    
    // Phase 1: Add signal (stores in module's temporary signalInsts)
    uint64_t addSignal(uint32_t moduleId, const SignalInfo& signal);  // Returns local index as temporary ID
    
    uint32_t addInstance(const ModuleInstanceInfo& instance);  // Changed return type
    
    void setTopModule(uint32_t moduleId);  // Changed parameter type
    void addHierarchy(uint32_t topModuleId);  // Changed parameter type
    
    void buildIndices();
    
    // Phase 2: Commit all signal instances to global array
    // This must be called after all modules are added and linked
    void commitSignalInsts();
    bool isSignalInstsCommitted() const { return signalInstsCommitted_; }
    // Committed global ID for a collection-time tempId
    // ((moduleId << 32) | collection-time local index). Filled by
    // commitSignalInsts(); false when the tempId is unknown.
    bool tryGlobalIdFromTempId(uint64_t tempId, uint64_t& globalId) const;
    
    // Get global signal instance by global ID
    SignalInstInfo* getGlobalSignalInst(uint64_t globalId);
    const SignalInstInfo* getGlobalSignalInst(uint64_t globalId) const;
    
    const ModuleInfo* findModuleByName(const std::string& name) const;
    const ModuleInfo* findModuleById(uint32_t id) const;  // Changed parameter type
    
    // Get definition name for an instance module
    std::string getDefName(const ModuleInfo* module) const {
        if (!module || !module->isInstance || module->defModuleId == 0) {
            return "";
        }
        const ModuleInfo* defModule = findModuleById(module->defModuleId);
        return defModule ? defModule->name : "";
    }
    
    // Calculate module's full hierarchical name (e.g., "work@top.u_adder")
    std::string calculateModuleFullName(const ModuleInfo* module) const;
    
    // Update an existing SignalDef with members/arrayDims discovered after
    // initial registration (e.g. port processing added a bare signal, later
    // net processing discovers it's a struct with array dimensions).
    // Replace a definition's member layout with an instance visit's
    // collection when the instance resolved strictly more member widths
    // (definition-visit parameter defaults may be degenerate, e.g. an
    // all-zero config struct, so parameter-sized member ranges only
    // reduce against a concrete instance's overrides).
    void upgradeSignalDefMembersFromInstance(const std::string& defModuleName,
                                             const std::string& signalName,
                                             const std::vector<SignalDefInfo>& members);
    void updateSignalDef(uint32_t moduleId, const std::string& signalName,
                         const std::vector<SignalArrayDimInfo>& arrayDims,
                         const std::vector<SignalDefInfo>& members);

    // Calculate signal's full hierarchical name (e.g., "work@top.u_adder.sum")
    std::string calculateSignalFullName(uint32_t moduleId, const std::string& signalName) const;
    std::string calculateSignalFullName(const ModuleInfo* module, const std::string& signalName) const;
    
    const SignalInfo* findSignalByName(const std::string& fullName) const;
    const SignalInfo* findSignalById(uint64_t id) const;  // Now requires commit phase
    
    // Get a signal's global ID by full name. Valid only AFTER commit
    // (signalFullNameToId_ then maps names to global IDs). Returns 0 if not found.
    uint64_t getSignalGlobalIdByName(const std::string& fullName) const;
    const SourceFileInfo* findFileByPath(const std::string& path) const;
    const SourceFileInfo* findFileById(uint32_t id) const;  // Changed parameter type
    const SourceFileContent* findFileContentById(uint32_t id) const;  // Get file content by ID
    
    // Add driver to a signal by name (Phase 1: stores fullName, Phase 2: resolved to global ID)
    // DEPRECATED: Use addDriverLocation instead to add both ID and line together
    bool addDriverToSignal(const std::string& signalFullName, const std::string& driverSignalFullName);
    bool addDriverLineToSignal(const std::string& signalFullName, const KdbSourceLocation& location);
    
    // Add driver location with both driver ID and line number at once
    // This is the preferred method to ensure driver ID and line are paired correctly
    bool addDriverLocation(const std::string& signalFullName, const std::string& driverSignalFullName, uint32_t line);
    
    // Helper methods to get ID from pointer (for future optimization)
    uint32_t getModuleId(const ModuleInfo* module) const;
    uint32_t getSignalId(const ModuleInfo* module, const SignalInfo* signal) const;
    
    std::vector<const ModuleInfo*> getAllModules() const;
    std::vector<const SignalInfo*> getAllSignals() const;
    std::vector<const SourceFileInfo*> getAllFiles() const;
    
    std::vector<const SignalInfo*> getDrivers(uint64_t signalId) const;
    std::vector<const SignalInfo*> getLoads(uint64_t signalId) const;
    
    const std::vector<uint32_t>& getTopModuleIds() const { return topModuleIds_; }  // Changed return type
    std::vector<const ModuleInfo*> getChildModules(uint32_t parentModuleId) const;  // Changed parameter type
    
    bool serializeToFile(const std::string& filepath) const;
    bool serializeToString(std::string* output) const;
    bool serializeToFileCompressed(const std::string& filepath, int compressionLevel = 3) const;
    
    bool deserializeFromFile(const std::string& filepath);
    bool deserializeFromString(const std::string& data);
    bool deserializeFromFileCompressed(const std::string& filepath);
    
    void setCompressionEnabled(bool enabled) { compressionEnabled_ = enabled; }
    bool isCompressionEnabled() const { return compressionEnabled_; }
    void setCompressionLevel(int level) { compressionLevel_ = level; }
    int getCompressionLevel() const { return compressionLevel_; }
    
    size_t getModuleCount() const { return modules_.size(); }
    size_t getFileCount() const { return fileInfos_.size(); }
    size_t getTotalSignalCount() const;
    
    // Get global signal insts array (for ModuleInfo::getSignalInst)
    std::vector<SignalInstInfo>& getAllSignalInsts() { return allSignalInsts_; }
    const std::vector<SignalInstInfo>& getAllSignalInsts() const { return allSignalInsts_; }
    
    // Build SignalInfo from SignalInstInfo and SignalDefInfo
    SignalInfo buildSignalInfo(const SignalInstInfo& inst, const SignalDefInfo& def) const;

    // --- User-defined type definitions (struct/union/enum/typedef) ---
    // Register (or look up) a type definition. Dedups by `name` and returns the
    // stable 1-based id assigned to it. Call during the listener pass; the
    // deduplicated table is serialized into KnowledgeBase.type_definitions.
    uint32_t registerTypeDefinition(const std::string& name, SignalType kind,
                                    bool isPacked, uint32_t fileId,
                                    uint32_t startLine, uint32_t endLine,
                                    const std::vector<EnumLiteralInfo>* enumLiterals = nullptr);
    const std::vector<TypeDefinitionInfo>& getTypeDefinitions() const { return typeDefs_; }
    void clearTypeDefinitions() { typeDefs_.clear(); typeDefNameToId_.clear(); }

    // Post-pass: fix up type-definition locations. UHDM reports the *usage*
    // site (the net declaration) for package-scoped typespecs, so a registered
    // location may not point at the actual `typedef`. This scans the stored
    // source contents for the real `typedef ... name;` statement (brace-
    // balanced, word-boundary matched) and rewrites fileId/startLine/endLine.
    // Call once after the listener pass, before serialization.
    void resolveTypeDefinitionLocations();
    
    // Register signal fullName to tempId mapping (used by kdb_build_listener)
    void registerSignalFullName(const std::string& fullName, uint64_t tempId) {
        signalFullNameToId_[fullName] = tempId;
    }
    
private:
    std::string projectName_;
    std::vector<uint32_t> topModuleIds_;  // Changed from uint64_t to uint32_t
    
    struct HierarchyInfo {
        uint32_t topModuleId;  // Changed from uint64_t to uint32_t
        std::vector<uint32_t> moduleIds;  // Changed from uint64_t to uint32_t
    };
    std::vector<HierarchyInfo> hierarchies_;
    
    // Source files split into info (metadata) and content (byte arrays)
    std::vector<std::unique_ptr<SourceFileInfo>> fileInfos_;
    std::vector<std::unique_ptr<SourceFileContent>> fileContents_;
    std::vector<std::unique_ptr<ModuleInfo>> modules_;
    std::vector<std::unique_ptr<ModuleInstanceInfo>> instances_;
    
    // Phase 2: Global signal instances array
    std::vector<SignalInstInfo> allSignalInsts_;
    bool signalInstsCommitted_ = false;
    
    std::unordered_map<std::string, uint32_t> filePathToId_;  // Changed value type
    std::unordered_map<std::string, uint32_t> moduleNameToId_;  // Changed value type
    std::unordered_map<std::string, uint64_t> signalFullNameToId_;  // Now stores global ID after commit
    std::unordered_map<uint64_t, uint64_t> tempIdToGlobal_;  // Collection-time tempId -> committed global ID
    std::unordered_map<uint32_t, size_t> moduleIdToIndex_;  // Changed key type
    std::unordered_map<uint64_t, size_t> signalIdToIndex_;  // Maps global ID to index in allSignalInsts
    std::unordered_map<uint32_t, size_t> fileIdToIndex_;  // Changed key type
    
    // Reverse driver graph: signalGlobalId -> list of signalGlobalIds that
    // this signal drives (its "loads"). Built lazily by getLoads().
    mutable std::unordered_map<uint64_t, std::vector<uint64_t>> loadsCache_;

    // Deduplicated table of user-defined type definitions (struct/union/enum/
    // typedef aliases), referenced from SignalDefInfo.typeName. Stored once per
    // unique type name to avoid duplicating the (file, line) location across
    // every signal that shares the type.
    std::vector<TypeDefinitionInfo> typeDefs_;
    std::unordered_map<std::string, uint32_t> typeDefNameToId_;  // name -> 1-based id
    mutable bool loadsCacheBuilt_ = false;
    // Persistent buffers backing the pointers returned by getDrivers/getLoads
    // (avoids the thread-local aliasing bug of returning &resultById).
    mutable std::vector<SignalInfo> driversResultBuf_;
    mutable std::vector<SignalInfo> loadsResultBuf_;
    
    // Note: nextFileId_ removed - file ID is array index + 1
    uint32_t nextModuleId_ = 1;  // Changed from uint64_t to uint32_t
    uint32_t nextInstanceId_ = 1;  // Changed from uint64_t to uint32_t
    
    bool compressionEnabled_ = true;
    int compressionLevel_ = 9;
    
    void toProtobuf(hwda::kdb::KnowledgeBase* kdb) const;
    void fromProtobuf(const hwda::kdb::KnowledgeBase& kdb);
    
    // Resolve driver references after commit
    void resolveDriverReferences();
};

}
}

#endif
