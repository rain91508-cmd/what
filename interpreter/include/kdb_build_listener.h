#ifndef HWDA_INTERPRETER_KDB_BUILD_LISTENER_H
#define HWDA_INTERPRETER_KDB_BUILD_LISTENER_H

#include "kdb_builder.h"
#include <string>
#include <vector>
#include <unordered_map>
#include <unordered_set>

#include <uhdm/VpiListener.h>
#include <uhdm/vpi_user.h>

namespace UHDM {
    class module_inst;
    class expr;
    class BaseClass;
}

namespace hwda {
namespace interpreter {

class DriverAnalyzer;

class KdbBuildListener : public UHDM::VpiListener {
public:
    KdbBuildListener(KdbBuilder& builder, std::unordered_map<std::string, uint64_t>& filePathToId);
    ~KdbBuildListener();
    
    // Enable/disable signal driver tracing. Disabled by default because
    // it can be very time-consuming for large designs.
    void setDriverTracingEnabled(bool enabled) { driverTracingEnabled_ = enabled; }
    bool isDriverTracingEnabled() const { return driverTracingEnabled_; }
    
    void enterModule_inst(const UHDM::module_inst* object, vpiHandle handle) override;
    void leaveModule_inst(const UHDM::module_inst* object, vpiHandle handle) override;
    void enterGen_scope(const UHDM::gen_scope* object, vpiHandle handle) override;

    // Design entry: walk all packages and register their named typespecs
    // (struct/union/enum typedefs) with their EXACT definition locations.
    // Runs before any module walk, so these canonical entries win the
    // dedup in registerTypeDefinition over usage-site registrations. Also
    // ensures package source files are stored in the KDB (they contain no
    // module definitions, so the module walk alone would never add them —
    // making "jump to type definition" impossible for package types).
    void enterDesign(const UHDM::design* object, vpiHandle handle) override;
    
    // Post-processing: link instances to their definition modules
    void linkInstancesToDefinitions();
    
    // Finalize build: commit signal instances to global array
    void finishBuild();
    
    size_t getTotalModules() const { return totalModules_; }
    size_t getTotalSignals() const { return totalSignals_; }
    
private:
    KdbSourceLocation extractLocation(const UHDM::BaseClass* obj);
    KdbModuleSourceLocation extractModuleLocation(const UHDM::module_inst* obj, bool isInstance);
    uint32_t findEndmoduleLine(const std::string& content, uint32_t startLine);
    SignalType convertSignalType(int32_t uhdmNetType);
    PortDirection convertPortDirection(int direction);

    // Recursively collect members of a struct/union typespec into a flat
    // SignalDefInfo list (nested structs/unions recurse). Used to materialize
    // SystemVerilog `struct`/`union` signals as STRUCT/UNION SignalDefs.
    void collectStructMembers(const UHDM::typespec* ts, std::vector<SignalDefInfo>& out, UHDM::BaseClass* inst = nullptr);
    // Resolve a net object's struct/union typespec (peeling array and
    // reference wrappers, mirroring the structured-net block) and collect
    // its members against the given evaluation context.
    bool collectMembersForNetObject(const UHDM::BaseClass* netObj, UHDM::BaseClass* ctx,
                                    std::vector<SignalDefInfo>& out);

    // Extract the user-visible type alias name from a reference/actual typespec
    // (e.g. "req_t", "ariane_pkg::frontend_exception_t"). Empty if anonymous.
    std::string extractTypeName(const UHDM::ref_typespec* refTs, const UHDM::typespec* actualTs);

    // Best-effort: find the 1-based line of the closing `}` of a type definition
    // that starts at `startLine` (brace-match scan). Returns startLine if it
    // cannot be determined (single-line definitions, missing source, etc.).
    uint32_t findTypeEndLine(uint32_t fileId, uint32_t startLine) const;

    // Ensure `filePath` is stored in the KDB (reads it from disk on first
    // sight) and return its fileId. Returns 0 for empty/unreadable paths.
    uint32_t ensureFileRegistered(const std::string& filePath);
    
    KdbBuilder& builder_;
    std::unordered_map<std::string, uint64_t>& filePathToId_;
    bool driverTracingEnabled_ = false;  // Disabled by default
    std::vector<uint64_t> currentModuleStack_;
    std::vector<bool> moduleStackMarkers_;
    size_t totalModules_;
    size_t totalSignals_;
    // Synthetic type names for anonymous enum typespecs, keyed by the
    // typespec object so every signal of one anonymous enum shares one
    // synthesized typedef (and distinct anonymous enums never collide).
    std::unordered_map<const UHDM::typespec*, std::string> anonEnumTypeNames_;
    size_t anonEnumCount_ = 0;
    // Net objects from each module type's first (definition) visit, keyed
    // by defName. UHDM presents only part of an instance's nets, so
    // instance visits re-extract the missing signals' widths from these
    // objects with the instance as the evaluation context.
    std::unordered_map<std::string, std::vector<std::pair<std::string, const UHDM::BaseClass*>>> defModuleNets_;
    std::unordered_set<std::string> retainedDefNames_;
    uint64_t nextPortId_;
    
    std::unordered_map<std::string, uint64_t> currentModuleSignalMap_;
    std::vector<std::pair<std::string, uint64_t>> currentModuleInstances_;
    
    // Store instance info for post-processing (defName -> instance module ID)
    std::vector<std::pair<std::string, uint32_t>> instanceDefNames_;
    
    // Per-module-type bookkeeping for internal-driver analysis:
    //   analyzedDefNames_ : defNames already analyzed internally (so other
    //                        instances of the same type can skip the analysis).
    //   driverSourceModuleId_ : defName -> module that holds the (already
    //                        analyzed) internal drivers, used as the remap
    //                        source for every other instance of that type.
    std::unordered_set<std::string> analyzedDefNames_;
    std::unordered_map<std::string, uint32_t> driverSourceModuleId_;

    // DefNames whose defmodule object has been entered, and defNames
    // whose first instance has additionally been analyzed internally
    // under the instance->defmodule name rewrite. The front end can
    // deliver a PARTIAL defmodule object (Surelog -mp batch: eh2's
    // bp_ctl def carried 90 of ~287 cont assigns), whose missing
    // content exists only on the elaborated instance objects.
    std::unordered_set<std::string> defModulesSeen_;
    std::unordered_set<std::string> instanceAnalyzedDefNames_;

    // Generate scopes already collected for driver analysis, keyed by
    // defName + scope path relative to the owner module (see
    // enterGen_scope in the .cpp).
    std::unordered_set<std::string> genScopeSeen_;
    
    DriverAnalyzer* driverAnalyzer_;
};

}
}

#endif
