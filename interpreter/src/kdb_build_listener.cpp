#include "kdb_build_listener.h"
#include "bit_width_extractor.h"
#include "driver_analyzer.h"
#include "types.h"

#include <Surelog/API/Surelog.h>
#include <uhdm/VpiListener.h>
#include <uhdm/uhdm.h>
#include <uhdm/vpi_user.h>

#include <iostream>
#include <fstream>
#include <sstream>

namespace hwda {
namespace interpreter {

// Parse a SystemVerilog literal value (decimal, or `<width>'<base><digits>`,
// e.g. "16'h0010", "'b101") into a uint32. Returns `fallback` when the text
// cannot be parsed (e.g. it is a non-constant expression).
static uint32_t parseVerilogInt(const std::string& raw, uint32_t fallback) {
    std::string s = raw;
    size_t a = s.find_first_not_of(" \t");
    size_t b = s.find_last_not_of(" \t");
    if (a == std::string::npos) return fallback;
    s = s.substr(a, b - a + 1);
    // UHDM VpiValue() strings carry a format prefix: "INT:-1", "UINT:4",
    // "HEX:1F", "OCT:17", "BIN:101". Parse those directly — without this,
    // every enum literal fell back to its ordinal index, which is only
    // correct for enums whose values happen to be 0,1,2,... in order.
    auto hasPrefix = [&](const char* p) {
        size_t n = std::char_traits<char>::length(p);
        return s.size() > n && s.compare(0, n, p) == 0;
    };
    try {
        if (hasPrefix("INT:"))
            return static_cast<uint32_t>(std::stoll(s.substr(4)));
        if (hasPrefix("UINT:"))
            return static_cast<uint32_t>(std::stoull(s.substr(5)));
        if (hasPrefix("HEX:"))
            return static_cast<uint32_t>(std::stoull(s.substr(4), nullptr, 16));
        if (hasPrefix("OCT:"))
            return static_cast<uint32_t>(std::stoull(s.substr(4), nullptr, 8));
        if (hasPrefix("BIN:"))
            return static_cast<uint32_t>(std::stoull(s.substr(4), nullptr, 2));
    } catch (...) {
        return fallback;
    }
    // Strip an optional <width>' prefix.
    size_t q = s.find('\'');
    std::string body = (q != std::string::npos) ? s.substr(q + 1) : s;
    if (body.empty()) return fallback;
    char base = 'd';
    if (body[0] == 'h' || body[0] == 'H') { base = 'h'; body = body.substr(1); }
    else if (body[0] == 'b' || body[0] == 'B') { base = 'b'; body = body.substr(1); }
    else if (body[0] == 'o' || body[0] == 'O') { base = 'o'; body = body.substr(1); }
    else if (body[0] == 'd' || body[0] == 'D') { base = 'd'; body = body.substr(1); }
    try {
        if (base == 'h') return static_cast<uint32_t>(std::stoul(body, nullptr, 16));
        if (base == 'b') return static_cast<uint32_t>(std::stoul(body, nullptr, 2));
        if (base == 'o') return static_cast<uint32_t>(std::stoul(body, nullptr, 8));
        return static_cast<uint32_t>(std::stoul(body, nullptr, 10));
    } catch (...) {
        return fallback;
    }
}

// Classify a built-in integer typespec (bit / byte / shortint / int /
// integer / longint) into a KDB signal type. These typespecs carry no
// VpiNetType, so net-type-based classification leaves them UNKNOWN.
static SignalType classifyBuiltinTypespec(const UHDM::typespec* ts) {
    if (!ts) return SignalType::UNKNOWN;
    if (ts->Cast<UHDM::bit_typespec>()) return SignalType::BIT;
    if (ts->Cast<UHDM::byte_typespec>() ||
        ts->Cast<UHDM::short_int_typespec>() ||
        ts->Cast<UHDM::int_typespec>() ||
        ts->Cast<UHDM::integer_typespec>() ||
        ts->Cast<UHDM::long_int_typespec>()) return SignalType::INTEGER;
    return SignalType::UNKNOWN;
}

// Signedness of a (possibly referenced / packed-array) typespec.
// byte/shortint/int/integer/longint are signed by definition; bit/logic
// only when declared 'signed'; an enum takes its base type's signedness.
static bool isSignedTypespec(const UHDM::typespec* ts) {
    const UHDM::typespec* cur = ts;
    for (int i = 0; i < 8 && cur; ++i) {
        if (auto* rt = cur->Cast<UHDM::ref_typespec>()) {
            cur = rt->Actual_typespec();
            continue;
        }
        if (auto* pa = cur->Cast<UHDM::packed_array_typespec>()) {
            auto* er = pa->Elem_typespec();
            cur = er ? er->Actual_typespec() : nullptr;
            continue;
        }
        break;
    }
    if (!cur) return false;
    if (cur->Cast<UHDM::byte_typespec>() ||
        cur->Cast<UHDM::short_int_typespec>() ||
        cur->Cast<UHDM::int_typespec>() ||
        cur->Cast<UHDM::integer_typespec>() ||
        cur->Cast<UHDM::long_int_typespec>()) return true;
    if (auto* lt = cur->Cast<UHDM::logic_typespec>()) return lt->VpiSigned();
    if (auto* bt = cur->Cast<UHDM::bit_typespec>()) return bt->VpiSigned();
    if (auto* et = cur->Cast<UHDM::enum_typespec>()) {
        auto* base = et->Base_typespec();
        return base ? isSignedTypespec(base->Actual_typespec()) : false;
    }
    return false;
}

// Collect enum literal (name <-> value) pairs from an enum typespec.
static void collectEnumLiterals(const UHDM::enum_typespec* et, std::vector<EnumLiteralInfo>& out) {
    if (!et) return;
    const auto* econsts = et->Enum_consts();
    if (!econsts) return;
    uint32_t idx = 0;
    for (const auto* ec : *econsts) {
        if (!ec) continue;
        EnumLiteralInfo lit;
        lit.name = std::string(ec->VpiName());
        lit.value = parseVerilogInt(std::string(ec->VpiValue()), idx);
        out.push_back(std::move(lit));
        ++idx;
    }
}

// Collect array dimensions (outermost first) from an (optionally nested)
// packed/unpacked array typespec. `inst` provides parameter context so
// parameterized bounds (e.g. `NR_ENTRIES-1:0`) resolve.
static void collectArrayDims(const UHDM::typespec* ts, std::vector<SignalArrayDimInfo>& out,
                             UHDM::BaseClass* inst) {
    const UHDM::typespec* cur = ts;
    while (cur) {
        const UHDM::typespec* next = nullptr;
        auto addDim = [&](uint64_t lv, uint64_t rv) {
            SignalArrayDimInfo dim;
            dim.msb = static_cast<uint32_t>(lv);
            dim.lsb = static_cast<uint32_t>(rv);
            dim.size = static_cast<uint32_t>((lv >= rv ? lv - rv : rv - lv) + 1);
            out.push_back(dim);
        };
        auto addFromRanges = [&](const std::vector<UHDM::range*>* ranges) -> bool {
            if (!ranges) return false;
            bool any = false;
            for (auto* r : *ranges) {
                if (!r) continue;
                UHDM::expr* l = r->Left_expr();
                UHDM::expr* rr = r->Right_expr();
                if (!l || !rr) continue;
                addDim(evalUhdmExpr(l, inst), evalUhdmExpr(rr, inst));
                any = true;
            }
            return any;
        };
        if (auto* pa = cur->Cast<UHDM::packed_array_typespec>()) {
            if (!addFromRanges(pa->Ranges())) {
                if (pa->Left_expr() && pa->Right_expr())
                    addDim(evalUhdmExpr(pa->Left_expr(), inst), evalUhdmExpr(pa->Right_expr(), inst));
            }
            if (auto* er = pa->Elem_typespec()) {
                if (auto* at = er->Actual_typespec()) next = at;
            }
        } else if (auto* ua = cur->Cast<UHDM::array_typespec>()) {
            if (!addFromRanges(ua->Ranges())) {
                if (ua->Left_expr() && ua->Right_expr())
                    addDim(evalUhdmExpr(ua->Left_expr(), inst), evalUhdmExpr(ua->Right_expr(), inst));
            }
            if (auto* er = ua->Elem_typespec()) {
                if (auto* at = er->Actual_typespec()) next = at;
            }
        } else {
            break;
        }
        cur = next;
    }
}

KdbBuildListener::KdbBuildListener(KdbBuilder& builder, std::unordered_map<std::string, uint64_t>& filePathToId)
    : builder_(builder), filePathToId_(filePathToId), totalModules_(0), totalSignals_(0), nextPortId_(1), 
      driverAnalyzer_(new DriverAnalyzer(builder, filePathToId)) {
    // Clear the analyzer once before the design walk. enterModule_inst runs per
    // module and must NOT clear it, otherwise accumulated edges and the
    // uhdmToTempId_ pointer map are discarded (only the last module survives
    // resolveEdges()).
    driverAnalyzer_->clear();
}

KdbBuildListener::~KdbBuildListener() {
    delete driverAnalyzer_;
}

uint32_t KdbBuildListener::ensureFileRegistered(const std::string& filePath) {
    if (filePath.empty()) return 0;
    auto it = filePathToId_.find(filePath);
    if (it != filePathToId_.end()) return static_cast<uint32_t>(it->second);
    std::ifstream fileStream(filePath);
    std::string content;
    if (fileStream) {
        std::stringstream buffer;
        buffer << fileStream.rdbuf();
        content = buffer.str();
    }
    uint32_t fileId = builder_.addSourceFile(filePath, content);
    filePathToId_[filePath] = fileId;
    return fileId;
}

void KdbBuildListener::enterDesign(const UHDM::design* object, vpiHandle /*handle*/) {
    if (!object) return;
    auto* packages = object->AllPackages();
    if (!packages) return;

    size_t registered = 0;
    for (const UHDM::package* pkg : *packages) {
        if (!pkg) continue;
        std::string pkgName(pkg->VpiName());
        // Skip UHDM's synthetic builtin package.
        if (pkgName.empty() || pkgName == "builtin") continue;
        auto* typespecs = pkg->Typespecs();
        if (!typespecs) continue;

        for (const UHDM::typespec* ts : *typespecs) {
            if (!ts) continue;
            std::string tsName(ts->VpiName());
            if (tsName.empty()) continue;  // anonymous types are not referenceable

            SignalType kind;
            bool packed = false;
            const UHDM::enum_typespec* enumTs = nullptr;
            if (auto* st = ts->Cast<UHDM::struct_typespec>()) {
                kind = SignalType::STRUCT; packed = st->VpiPacked();
            } else if (auto* un = ts->Cast<UHDM::union_typespec>()) {
                kind = SignalType::UNION; packed = un->VpiPacked();
            } else if (auto* et = ts->Cast<UHDM::enum_typespec>()) {
                kind = SignalType::ENUM;
                enumTs = et;
            } else if (ts->Cast<UHDM::logic_typespec>() || ts->Cast<UHDM::bit_typespec>()) {
                kind = SignalType::LOGIC;  // plain scalar typedef alias
            } else {
                continue;
            }

            // Package typespecs carry their true definition site. Register the
            // package source file (module walks never add it — packages hold
            // no module definitions) so the web client can jump into it.
            uint32_t fileId = ensureFileRegistered(std::string(ts->VpiFile()));
            uint32_t line = ts->VpiLineNo();
            if (fileId == 0 || line == 0) continue;

            // Register under the qualified name used at reference sites
            // (e.g. "ariane_pkg::frontend_exception_t"). UHDM may already
            // qualify the typespec name with the package — don't double it.
            const std::string qualified =
                (tsName.find("::") != std::string::npos) ? tsName : (pkgName + "::" + tsName);
            // For enum types, capture literal (name <-> value) pairs so the
            // waveform viewer can display literals instead of raw values.
            if (kind == SignalType::ENUM && enumTs) {
                std::vector<EnumLiteralInfo> lits;
                collectEnumLiterals(enumTs, lits);
                builder_.registerTypeDefinition(qualified, kind, packed,
                    fileId, line, findTypeEndLine(fileId, line),
                    lits.empty() ? nullptr : &lits);
            } else {
                builder_.registerTypeDefinition(qualified, kind, packed,
                                                fileId, line, findTypeEndLine(fileId, line));
            }
            ++registered;
        }
    }
    if (registered > 0) {
        std::cout << "[KdbBuildListener] Registered " << registered
                  << " package type definitions" << std::endl;
    }
}

void KdbBuildListener::enterModule_inst(const UHDM::module_inst* object, vpiHandle handle) {
    if (!object) return;
    
    std::string instName(object->VpiName());
    std::string defName(object->VpiDefName());
    std::string fullName(object->VpiFullName());
    int32_t objType = object->VpiType();
    
    VERBOSE_LOG("DEBUG: enterModule_inst - instName='" << instName 
              << "', defName='" << defName 
              << "', fullName='" << fullName 
              << "', vpiType=" << objType << "\n");
    VERBOSE_LOG("DEBUG:   currentModuleStack_ size=" << currentModuleStack_.size() << "\n");
    
    // NOTE: Do NOT clear the DriverAnalyzer here. enterModule_inst runs once
    // per module_inst during the design walk; clearing per-module wipes the
    // accumulated raw driver edges AND the uhdmToTempId_ pointer map, so only
    // the last module's edges survive resolveEdges(). The analyzer is cleared
    // exactly once in the constructor before the walk begins.
    currentModuleSignalMap_.clear();
    currentModuleInstances_.clear();
    
    ModuleInfo moduleInfo;
    // Note: id removed, use array index + 1 as implicit ID
    moduleInfo.parentModuleId = 0;
    // Instance: name = VpiName() (e.g., "u_dut")
    // Definition: name = VpiDefName() (e.g., "work@dut")
    moduleInfo.name = instName.empty() ? defName : instName;
    // Determine if this is an instance: instance has non-empty VpiName()
    moduleInfo.isInstance = !instName.empty();
    moduleInfo.defModuleId = 0;  // Will be set in linkInstancesToDefinitions()

    // First, ensure the file is in the mapping before extracting location
    uint32_t fileId = ensureFileRegistered(std::string(object->VpiFile()));

    // Now extract module location (fileId will be found in the mapping)
    moduleInfo.definition = extractModuleLocation(object, moduleInfo.isInstance);
    // Set definition fileId from the file mapping
    moduleInfo.definition.fileId = fileId;
    
    // Collect port signals first
    std::vector<SignalInfo> portSignals;
    std::vector<const UHDM::any*> portObjects;  // Aligned with signalInsts port entries
    auto ports = object->Ports();
    if (ports) {
        for (auto* port : *ports) {
            if (!port) continue;
            portObjects.push_back(port);
            SignalInfo signalInfo;
            signalInfo.id = 0;  // Initialize id to 0 (will be assigned later)
            signalInfo.name = std::string(port->VpiName());
            signalInfo.fullName = fullName + "." + signalInfo.name;
            signalInfo.type = SignalType::WIRE;
            signalInfo.direction = convertPortDirection(port->VpiDirection());
            signalInfo.parentModuleId = 0;
            signalInfo.declaration = extractLocation(port);

            bool isVector = false;
            // Try to get bit width from the port's typespec with module context
            if (auto* portBase = port->Cast<UHDM::BaseClass>()) {
                // Cast module_inst to BaseClass for context
                UHDM::BaseClass* moduleContext = const_cast<UHDM::module_inst*>(object);
                extractBitWidthFromUhdmObject(portBase, signalInfo.msb, signalInfo.lsb, isVector, moduleContext, nullptr);
            }

            portSignals.push_back(signalInfo);
            moduleInfo.addSignal(signalInfo);
            currentModuleSignalMap_[signalInfo.fullName] = 0;
            driverAnalyzer_->getSignalMap()[signalInfo.fullName] = 0;
        }
    }

    // Resolve the enclosing module: it is the longest registered
    // prefix of this instance's full name. Segments between the
    // instance and its parent module may be generate scopes (e.g.
    // "work@cva6.i_frontend.ras_gen.i_ras"), which are not modules,
    // so strip one segment at a time until a registered module path
    // remains; that module is the parent. (Stripping only the last
    // segment left every generate-scope instance parentless.)
    std::string parentFullName = fullName;
    while (true) {
        size_t lastDot = parentFullName.rfind('.');
        if (lastDot == std::string::npos) break;
        parentFullName = parentFullName.substr(0, lastDot);
        if (!builder_.hasModule(parentFullName)) continue;
        const ModuleInfo* parentModule = builder_.findModuleByName(parentFullName);
        if (parentModule) {
            // Use getModuleId to get ID from pointer
            moduleInfo.parentModuleId = builder_.getModuleId(parentModule);
        }
        break;
    }

    VERBOSE_LOG("DEBUG:   parentModuleId=" << moduleInfo.parentModuleId << "\n");

    bool moduleExists = builder_.hasModule(fullName);
    VERBOSE_LOG("DEBUG:   moduleExists=" << (moduleExists ? "true" : "false") << "\n");

    if (moduleExists) {
        // The elaborated top module is delivered a second time as an
        // "instance" whose full name equals its def name, so it lands
        // here. Its object is the fully elaborated one — the only place
        // the root's declaration-assignment cont assigns exist — so run
        // the first-instance internal analysis on it (name rewrite is
        // the identity here) even though the module is not re-added.
        if (driverTracingEnabled_ && moduleInfo.isInstance &&
            analyzedDefNames_.count(defName) && defModulesSeen_.count(defName) &&
            !instanceAnalyzedDefNames_.count(defName)) {
            instanceAnalyzedDefNames_.insert(defName);
            driverAnalyzer_->setNameRewrite(fullName, defName);
            driverAnalyzer_->analyzeContinuousAssignments(object);
            driverAnalyzer_->analyzeProceduralAssignments(object);
            driverAnalyzer_->setNameRewrite("", "");
        }
        // Push false to indicate we didn't push to currentModuleStack_
        moduleStackMarkers_.push_back(false);
        return;
    }

    // Push true to indicate we will push to currentModuleStack_
    moduleStackMarkers_.push_back(true);

    uint32_t moduleId = builder_.addModule(moduleInfo, fullName);
    VERBOSE_LOG("DEBUG:   Added module with id=" << moduleId << ", isInstance=" << (moduleInfo.isInstance ? "true" : "false") << "\n");
    currentModuleStack_.push_back(moduleId);
    totalModules_++;
    VERBOSE_LOG("DEBUG:   After push, currentModuleStack_ size=" << currentModuleStack_.size() << "\n");
    
    // Store instance info for post-processing
    if (moduleInfo.isInstance && !defName.empty()) {
        instanceDefNames_.push_back({defName, moduleId});
    }
    
    // Register signals from moduleInfo to builder's signalFullNameToId_ map
    // This ensures findSignalByName can find ports when checking for duplicate nets
    uint32_t localIdx = 0;
    for (const auto& inst : moduleInfo.signalInsts) {
        uint64_t tempId = (static_cast<uint64_t>(moduleId) << 32) | localIdx;
        builder_.registerSignalFullName(inst.fullName, tempId);
        currentModuleSignalMap_[inst.fullName] = 0;  // Placeholder, not used
        driverAnalyzer_->getSignalMap()[inst.fullName] = 0;  // Placeholder, not used
        // Register the UHDM port object pointer so driver edges can be resolved
        // to a global signal ID in O(1) via Actual_group().
        if (localIdx < portObjects.size()) {
            driverAnalyzer_->registerSignalObject(portObjects[localIdx], tempId);
        }
        localIdx++;
    }

    // Retain this visit's net objects under the module type's defName
    // when this is the first visit for the type (the definition visit,
    // or the first instance of a nested-only module): later instance
    // visits use them to recover signals UHDM does not present there.
    const bool retainNetsForDef =
        !moduleExists && retainedDefNames_.insert(defName).second;

    auto nets = object->Nets();
    if (nets) {
        for (auto* net : *nets) {
            if (!net) continue;
            std::string netName = std::string(net->VpiName());
            std::string netFullName = fullName + "." + netName;
            if (retainNetsForDef) {
                defModuleNets_[defName].push_back(
                    {netName, static_cast<const UHDM::BaseClass*>(net)});
            }

            // The signal may already be registered (added via ports).  Still
            // process the net below to collect struct members and array dims
            // that port processing didn't capture, then skip addSignal.
            const bool alreadyRegistered = builder_.findSignalByName(netFullName);

            // On instance visits a struct-typed signal arrives as a
            // struct_net whose member nets carry ELABORATED sizes. Member
            // widths recorded on the definition come from typespec range
            // expressions, which do not reduce when the range is sized by
            // a parameter-struct member (logic [CVA6Cfg.VLEN-1:0]) — in
            // any context. Harvest the elaborated member widths here and
            // let the builder upgrade the definition's member layout.
            if (moduleInfo.isInstance) {
                if (net->Cast<UHDM::struct_net>()) {
                    // The struct_net itself is a shell (no member objects,
                    // no size); the definition visit's retained net for
                    // this signal carries the typespec. Re-collect the
                    // members with this instance as context and upgrade.
                    auto dit2 = defModuleNets_.find(defName);
                    if (dit2 != defModuleNets_.end()) {
                        for (const auto& ret : dit2->second) {
                            if (ret.first != netName) continue;
                            std::vector<SignalDefInfo> cand;
                            if (collectMembersForNetObject(
                                    ret.second,
                                    const_cast<UHDM::module_inst*>(object),
                                    cand)) {
                                builder_.upgradeSignalDefMembersFromInstance(
                                    defName, netName, cand);
                            }
                            break;
                        }
                    }
                }
            }

            // --- Structured (struct/union) and enum/typedef net detection ---
            // A net whose typespec resolves to a struct/union/enum typespec is
            // emitted as a STRUCT/UNION/ENUM SignalDef (recursive members for
            // struct/union). A plain typedef to a scalar (e.g. `typedef logic
            // foo_t;`) is kept as its scalar kind but still gets a type_name and
            // a registered definition site. This also fixes signals like
            // `ariane_pkg::frontend_exception_t icache_ex_valid_q` that were
            // previously left as UNKNOWN because the listener never populated
            // type_name and never classified enum-typed nets.
            {
                UHDM::typespec* actualTs = nullptr;
                UHDM::typespec* fullActualTs = nullptr;  // pre-unwrap (array) typespec
                UHDM::ref_typespec* refTs = nullptr;
                std::vector<SignalArrayDimInfo> netArrayDims;  // from array_net Ranges
                SignalType structKind = SignalType::UNKNOWN;
                bool packed = false;
                // Handle logic_net AND array_net (unpacked array of a user type
                // e.g. `btb_prediction_t [N-1:0] btb_prediction`; array_net
                // carries the unpacked dimension on the net itself, not in its
                // typespec, so previously this block was skipped entirely).
                auto* ln = net->Cast<UHDM::logic_net>();
                auto* an = ln ? nullptr : net->Cast<UHDM::array_net>();
                if (ln || an) {
                    refTs = ln ? ln->Typespec() : an->Typespec();
                    if (refTs) {
                        if (auto* actual = refTs->Actual_typespec()) {
                            actualTs = actual;
                            fullActualTs = actual;
                            if (auto* pa = actual->Cast<UHDM::packed_array_typespec>()) {
                                if (auto* er = pa->Elem_typespec()) {
                                    if (auto* et = er->Actual_typespec()) actualTs = et;
                                }
                            } else if (auto* ua = actual->Cast<UHDM::array_typespec>()) {
                                if (auto* er = ua->Elem_typespec()) {
                                    if (auto* et = er->Actual_typespec()) actualTs = et;
                                }
                            }
                            if (auto* st = actualTs->Cast<UHDM::struct_typespec>()) {
                                structKind = SignalType::STRUCT; packed = st->VpiPacked();
                            } else if (auto* un = actualTs->Cast<UHDM::union_typespec>()) {
                                structKind = SignalType::UNION; packed = un->VpiPacked();
                            } else if (actualTs->Cast<UHDM::enum_typespec>()) {
                                structKind = SignalType::ENUM;
                            }
                        }
                    }
                    // For array_net, collect the unpacked array dimension from the
                    // net's Ranges() into netArrayDims — applied below.
                    if (an && an->Ranges() && !an->Ranges()->empty()) {
                        for (auto* r : *an->Ranges()) {
                            if (!r || !r->Left_expr() || !r->Right_expr()) continue;
                            SignalArrayDimInfo dim;
                            dim.msb = static_cast<uint32_t>(evalUhdmExpr(r->Left_expr(), const_cast<UHDM::module_inst*>(object)));
                            dim.lsb = static_cast<uint32_t>(evalUhdmExpr(r->Right_expr(), const_cast<UHDM::module_inst*>(object)));
                            dim.size = static_cast<uint32_t>((dim.msb >= dim.lsb ? dim.msb - dim.lsb : dim.lsb - dim.msb) + 1);
                            netArrayDims.push_back(dim);
                        }
                    }
                }
                std::string typeName = (actualTs ? extractTypeName(refTs, actualTs) : std::string());
                // Only divert from the generic net path when we actually resolved
                // a user-defined type (struct/union/enum, or a named scalar
                // typedef). Plain logic/bit nets fall through unchanged.
                if (actualTs && (structKind != SignalType::UNKNOWN || !typeName.empty())) {
                    SignalInfo signalInfo;
                    signalInfo.name = netName;
                    signalInfo.fullName = netFullName;
                    // For scalar typedefs, keep the net's own scalar kind.
                    signalInfo.type = (structKind != SignalType::UNKNOWN)
                                          ? structKind
                                          : convertSignalType(net->VpiNetType());
                    // A scalar typedef of a built-in integer type (e.g.
                    // `typedef bit [31:0] word_t`) has no net type either;
                    // classify from the typespec so it is not left UNKNOWN.
                    if (signalInfo.type == SignalType::UNKNOWN) {
                        SignalType bt = classifyBuiltinTypespec(actualTs);
                        if (bt != SignalType::UNKNOWN) signalInfo.type = bt;
                    }
                    signalInfo.isPacked = packed;
                    signalInfo.direction = PortDirection::UNKNOWN;
                    signalInfo.parentModuleId = moduleId;
                    signalInfo.declaration = extractLocation(net);
                    bool isVec = false;
                    extractBitWidthFromUhdmObject(net, signalInfo.msb, signalInfo.lsb, isVec);
                    // struct/union/enum signals (and arrays of them) are flattened
                    // to a single [width-1:0] vector in the FST/waveform. Compute
                    // the true flattened bit width so the signal name carries the
                    // matching bit range — otherwise waveform lookup fails (the
                    // server exposes e.g. `icache_ex_valid_q[1:0]`, `cf_type[5:0]`).
                    {
                        UHDM::BaseClass* moduleContext = const_cast<UHDM::module_inst*>(object);
                        // Try the net, then the full (array) typespec, then the
                        // element typespec — packed-array nets sometimes report a
                        // scalar size, but the array typespec resolves correctly.
                        uint32_t flatW = computeFlattenedBitWidth(net, moduleContext);
                        if (flatW <= 1 && fullActualTs)
                            flatW = computeFlattenedBitWidth(fullActualTs, moduleContext);
                        if (flatW <= 1 && actualTs)
                            flatW = computeFlattenedBitWidth(actualTs, moduleContext);
                        if (flatW > 1) { signalInfo.msb = flatW - 1; signalInfo.lsb = 0; }
                    }
                    // Populate array dimensions. Prefer net-level unpacked dims
                    // (array_net Ranges), then typespec-level packed/unpacked dims.
                    if (!netArrayDims.empty()) {
                        signalInfo.arrayDims = std::move(netArrayDims);
                    } else if (fullActualTs) {
                        if (fullActualTs->Cast<UHDM::packed_array_typespec>() ||
                            fullActualTs->Cast<UHDM::array_typespec>()) {
                            UHDM::BaseClass* moduleContext = const_cast<UHDM::module_inst*>(object);
                            collectArrayDims(fullActualTs, signalInfo.arrayDims, moduleContext);
                        }
                    }
                    // Enum signals: capture literal (name <-> value) pairs so the
                    // waveform viewer can display literals instead of raw values.
                    if (structKind == SignalType::ENUM) {
                        if (auto* et = actualTs->Cast<UHDM::enum_typespec>()) {
                            collectEnumLiterals(et, signalInfo.enumLiterals);
                        }
                    }
                    if (structKind == SignalType::STRUCT || structKind == SignalType::UNION) {
                        collectStructMembers(actualTs, signalInfo.members,
                                             const_cast<UHDM::module_inst*>(object));
                    }
                    signalInfo.isSigned = isSignedTypespec(actualTs);
                    // Record the (deduplicated) type-definition site. Prefer
                    // the typespec's own file/line (the real definition); fall
                    // back to the signal's declaration if unavailable.
                    KdbSourceLocation defLoc = extractLocation(actualTs);
                    uint32_t defFile = defLoc.fileId != 0 ? defLoc.fileId : signalInfo.declaration.fileId;
                    uint32_t defLine = defLoc.fileId != 0 ? defLoc.line : signalInfo.declaration.line;
                    // Anonymous enum types have no typeName to key the
                    // literals by, and the client's storage carries enum
                    // literals only on type definitions. Synthesize a type
                    // name from the definition site and register it like a
                    // named typedef, so the client's typeName-based literal
                    // lookup works unchanged.
                    if (typeName.empty() && structKind == SignalType::ENUM &&
                        !signalInfo.enumLiterals.empty()) {
                        // Neither the typespec nor the declaration carries
                        // a usable line for the key, so key the synthesized
                        // name on the typespec object itself: stable for
                        // revisits of the same anonymous enum, distinct
                        // across different ones.
                        auto it = anonEnumTypeNames_.find(actualTs);
                        if (it == anonEnumTypeNames_.end()) {
                            typeName = "__anon_enum_" +
                                       std::to_string(++anonEnumCount_);
                            anonEnumTypeNames_.emplace(actualTs, typeName);
                        } else {
                            typeName = it->second;
                        }
                    }
                    if (!typeName.empty()) {
                        signalInfo.typeName = typeName;
                        const std::vector<EnumLiteralInfo>* lits =
                            (signalInfo.type == SignalType::ENUM && !signalInfo.enumLiterals.empty())
                                ? &signalInfo.enumLiterals : nullptr;
                        builder_.registerTypeDefinition(typeName, signalInfo.type, packed, defFile, defLine, findTypeEndLine(defFile, defLine), lits);
                    }
                    if (moduleInfo.isInstance) {
                        // This visit's parameter overrides are concrete;
                        // if they resolved member widths the definition
                        // visit's defaults could not, upgrade the def.
                        builder_.upgradeSignalDefMembersFromInstance(
                            defName, signalInfo.name, signalInfo.members);
                    }
                    if (alreadyRegistered) {
                        builder_.updateSignalDef(moduleId, signalInfo.name,
                                                 signalInfo.arrayDims, signalInfo.members);
                    } else {
                        uint64_t localIdx = builder_.addSignal(moduleId, signalInfo);
                        totalSignals_++;
                        driverAnalyzer_->registerSignalObject(net, (static_cast<uint64_t>(moduleId) << 32) | localIdx);
                        currentModuleSignalMap_[signalInfo.fullName] = 0;
                        driverAnalyzer_->getSignalMap()[signalInfo.fullName] = 0;
                    }
                    continue;
                }
            }

            SignalInfo signalInfo;
            signalInfo.name = netName;
            signalInfo.fullName = netFullName;
            signalInfo.type = convertSignalType(net->VpiNetType());
            signalInfo.direction = PortDirection::UNKNOWN;
            signalInfo.parentModuleId = moduleId;
            signalInfo.declaration = extractLocation(net);
            
            // Extract bit width from net
            bool isVector = false;
            extractBitWidthFromUhdmObject(net, signalInfo.msb, signalInfo.lsb, isVector);

            // Built-in integer-typed variables (bit / byte / shortint / int /
            // integer / longint) arrive here with VpiNetType == vpiNone, so
            // convertSignalType left them UNKNOWN, and the width extraction
            // above found nothing (their ranges live on the typespec, not on
            // the net). Classify from the typespec and fill the width from
            // the flattened typespec width — the same source the structured
            // (typedef) path above already trusts.
            if (signalInfo.type == SignalType::UNKNOWN) {
                if (auto* ln = net->Cast<UHDM::logic_net>()) {
                    if (auto* rt = ln->Typespec()) {
                        signalInfo.type = classifyBuiltinTypespec(rt->Actual_typespec());
                    }
                }
            }
            if (signalInfo.msb == 0 && signalInfo.lsb == 0) {
                uint32_t flatW = computeFlattenedBitWidth(
                    net, const_cast<UHDM::module_inst*>(object));
                if (flatW > 1) { signalInfo.msb = flatW - 1; signalInfo.lsb = 0; }
            }
            {
                const UHDM::typespec* sts = nullptr;
                if (auto* sln = net->Cast<UHDM::logic_net>()) {
                    if (auto* rt = sln->Typespec()) sts = rt->Actual_typespec();
                } else if (auto* san = net->Cast<UHDM::array_net>()) {
                    if (auto* rt = san->Typespec()) sts = rt->Actual_typespec();
                }
                if (sts) signalInfo.isSigned = isSignedTypespec(sts);
            }

            uint64_t localIdx = builder_.addSignal(moduleId, signalInfo);
            totalSignals_++;
            
            // Register the UHDM net object pointer for O(1) driver resolution.
            driverAnalyzer_->registerSignalObject(net, (static_cast<uint64_t>(moduleId) << 32) | localIdx);
            
            // Note: Signal IDs are no longer used, store placeholder for compatibility
            currentModuleSignalMap_[signalInfo.fullName] = 0;
            driverAnalyzer_->getSignalMap()[signalInfo.fullName] = 0;
        }
    }
    
    auto params = object->Parameters();
    if (params) {
        for (auto* param : *params) {
            if (!param) continue;
            SignalInfo signalInfo;
            signalInfo.name = std::string(param->VpiName());
            signalInfo.fullName = fullName + "." + signalInfo.name;
            signalInfo.type = SignalType::PARAMETER;
            signalInfo.parentModuleId = moduleId;
            signalInfo.declaration = extractLocation(param);
            uint64_t localIdx = builder_.addSignal(moduleId, signalInfo);
            totalSignals_++;
            
            // Register the UHDM param object pointer for O(1) driver resolution.
            driverAnalyzer_->registerSignalObject(param, (static_cast<uint64_t>(moduleId) << 32) | localIdx);
            
            // Note: Signal IDs are no longer used, store placeholder for compatibility
            currentModuleSignalMap_[signalInfo.fullName] = 0;
            driverAnalyzer_->getSignalMap()[signalInfo.fullName] = 0;
        }
    }
    
    // Instance visits under-collect: UHDM's Nets() for an instance omits
    // many internal nets, so those signals would get no inst for this
    // instance at all (and the commit-time alignment could only fall
    // back to definition-visit widths, whose parameter-dependent ranges
    // often do not reduce against the definition's defaults). Fill the
    // missing signals in from the definition visit's retained net
    // objects, evaluating widths with THIS instance as context — its
    // parameter overrides are concrete. The commit-time alignment pass
    // orders everything into def order regardless of collection order.
    if (moduleInfo.isInstance && !moduleExists) {
        auto dit = defModuleNets_.find(defName);
        if (dit != defModuleNets_.end()) {
            const ModuleInfo* defModule = builder_.findModuleByName(defName);
            UHDM::BaseClass* moduleContext =
                const_cast<UHDM::module_inst*>(object);
            for (const auto& retained : dit->second) {
                const std::string& netName = retained.first;
                std::string sigFullName = fullName + "." + netName;
                if (builder_.findSignalByName(sigFullName)) continue;
                SignalInfo signalInfo;
                signalInfo.name = netName;
                signalInfo.fullName = sigFullName;
                signalInfo.type = SignalType::LOGIC;
                signalInfo.direction = PortDirection::UNKNOWN;
                signalInfo.parentModuleId = moduleId;
                if (defModule) {
                    for (const auto& def : defModule->signalDefs) {
                        if (def.name == netName) {
                            signalInfo.type = def.type;
                            signalInfo.declaration = def.declaration;
                            // Member widths live on the definition, whose
                            // parameter defaults may be degenerate (an
                            // all-zero config struct), so parameter-sized
                            // member ranges only reduce against a concrete
                            // instance. Re-collect with this instance as
                            // context and upgrade the definition.
                            if (!def.members.empty()) {
                                std::vector<SignalDefInfo> instMembers;
                                bool okc = collectMembersForNetObject(
                                        retained.second, moduleContext,
                                        instMembers);
                                if (okc) {
                                    builder_.upgradeSignalDefMembersFromInstance(
                                        defName, netName, instMembers);
                                }
                            }
                            break;
                        }
                    }
                }
                bool isVec = false;
                extractBitWidthFromUhdmObject(
                    const_cast<UHDM::BaseClass*>(retained.second),
                    signalInfo.msb, signalInfo.lsb, isVec, moduleContext,
                    nullptr);
                if (signalInfo.msb == 0 && signalInfo.lsb == 0) {
                    uint32_t flatW = computeFlattenedBitWidth(
                        const_cast<UHDM::BaseClass*>(retained.second),
                        moduleContext);
                    if (flatW > 1) {
                        signalInfo.msb = flatW - 1;
                        signalInfo.lsb = 0;
                    }
                }
                builder_.addSignal(moduleId, signalInfo);
                totalSignals_++;
                currentModuleSignalMap_[signalInfo.fullName] = 0;
                driverAnalyzer_->getSignalMap()[signalInfo.fullName] = 0;
            }
        }
    }

    auto modules = object->Modules();
    if (modules) {
        for (auto* mod : *modules) {
            if (!mod) continue;
            std::string instName = std::string(mod->VpiName());
            std::string instFullName = std::string(mod->VpiFullName());
            if (!instName.empty()) {
                currentModuleInstances_.push_back({instFullName, 0});
            }
        }
    }
    
    if (driverTracingEnabled_) {
        // Internal (continuous / procedural) analysis runs ONCE per module
        // *type* to save interpreter runtime on heavily-instantiated modules:
        //   * Definitions always run it.
        //   * Instances run it only the FIRST time we see this defName (nested
        //     modules like picorv32_core are never stored as a standalone
        //     defmodule, so their first instance serves as the analysis source).
        //     Subsequent instances skip it; the viewer / web-client inherit the
        //     source's internal drivers at lookup time (see getMergedDriverLocations
        //     in kdb_viewer.cpp), remapping the driver signal id to the
        //     instance-local signal of the same name while keeping the source line.
        // Port connections are ALWAYS analyzed (they are instance-specific).
        bool runInternal = false;
        bool rewriteToDef = false;
        if (!moduleInfo.isInstance) {
            runInternal = true;
            defModulesSeen_.insert(defName);
        } else if (analyzedDefNames_.find(defName) == analyzedDefNames_.end()) {
            runInternal = true;  // nested-only module: first instance, no defmodule
        } else if (defModulesSeen_.count(defName) &&
                   !instanceAnalyzedDefNames_.count(defName)) {
            // The defmodule object was already analyzed, but the front
            // end can deliver it only partially elaborated (Surelog's
            // -mp batch flow: veer's eh2_ifu_bp_ctl defmodule carried
            // 90 of its ~287 cont assigns and 1 process). The missing
            // content exists on the elaborated instance objects, so
            // analyze the first instance as well, rewriting the names
            // it collects to the defmodule path so the edges land on
            // the defmodule's signals; resolveEdges dedupes the overlap
            // with the defmodule's own analysis.
            runInternal = true;
            rewriteToDef = true;
            instanceAnalyzedDefNames_.insert(defName);
        }
        if (runInternal) {
            if (rewriteToDef) {
                driverAnalyzer_->setNameRewrite(fullName, defName);
            }
            driverAnalyzer_->analyzeContinuousAssignments(object);
            driverAnalyzer_->analyzeProceduralAssignments(object);
            if (rewriteToDef) {
                driverAnalyzer_->setNameRewrite("", "");
            } else {
                analyzedDefNames_.insert(defName);
                driverSourceModuleId_[defName] = moduleId;
            }
        }
        (void)runInternal;
        driverAnalyzer_->analyzePortConnections(object);
    }
}

void KdbBuildListener::enterGen_scope(const UHDM::gen_scope* object, vpiHandle handle) {
    // Generate-scope assignments belong to the owner module's driver
    // analysis: the module's own Cont_assigns()/Process() lists do not
    // include them, so collect them here, where the traversal delivers
    // the gen_scope objects directly. Collection is once per distinct
    // scope per defName (see the dedupe key below), independent of
    // whether the owner's own analysis has already run: gating on the
    // owner being analyzed first made collection depend on traversal
    // order and silently dropped many scopes' drivers.
    if (!driverTracingEnabled_) return;
    const UHDM::BaseClass* owner = object;
    while (owner) {
        owner = owner->VpiParent();
        if (owner && owner->VpiType() == vpiModule) break;
    }
    if (!owner) return;
    const auto* ownerModule = owner->Cast<UHDM::module_inst>();
    if (!ownerModule) return;
    std::string defName(ownerModule->VpiDefName());
    // Dedupe key: defName + this scope's path relative to the owner
    // module. Every instance of the same def elaborates the same scope
    // paths, so each distinct scope is collected once per def from an
    // instance delivery — no dependence on the owner's analysis having
    // run already. Defmodule-phase deliveries never consume the key
    // (below): the traversal also delivers unelaborated or partially
    // elaborated scope shells in that phase under the same key, and a
    // shell must not block the elaborated scope delivered later under
    // an instance.
    std::string scopeName(object->VpiFullName());
    std::string ownerName(ownerModule->VpiFullName());
    std::string rel = scopeName;
    if (rel.rfind(ownerName, 0) == 0) rel = rel.substr(ownerName.size());
    std::string key = defName + "|" + rel;
    if (genScopeSeen_.count(key)) return;
    // Under an instance whose defmodule was only partially elaborated,
    // collect with the instance->defmodule name rewrite so the edges
    // land on the defmodule's signals (see enterModule_inst).
    bool ownerIsInstance = !std::string(ownerModule->VpiName()).empty();
    bool rewrite = ownerIsInstance && defModulesSeen_.count(defName) > 0;
    if (rewrite) {
        driverAnalyzer_->setNameRewrite(ownerName, defName);
    }
    size_t genYield = driverAnalyzer_->analyzeGenScope(object);
    if (rewrite) {
        driverAnalyzer_->setNameRewrite("", "");
    }
    // A defmodule-phase delivery does not consume the key: the front
    // end may deliver only a partial shell of the scope in that phase,
    // and the elaborated copy under an instance carries the rest.
    // resolveEdges dedupes any overlap between the two collections.
    if (genYield > 0 && ownerIsInstance) {
        genScopeSeen_.insert(key);
    }
}

void KdbBuildListener::leaveModule_inst(const UHDM::module_inst* object, vpiHandle handle) {
    if (!moduleStackMarkers_.empty()) {
        bool shouldPop = moduleStackMarkers_.back();
        moduleStackMarkers_.pop_back();
        if (shouldPop && !currentModuleStack_.empty()) {
            // Driver edges are collected per module above and resolved once,
            // after commit, in finishBuild() (see resolveEdges). No per-module
            // resolution needed here.
            currentModuleStack_.pop_back();
        }
    }
}

KdbSourceLocation KdbBuildListener::extractLocation(const UHDM::BaseClass* obj) {
    KdbSourceLocation loc;
    loc.fileId = 0;
    loc.line = 0;
    
    if (!obj) return loc;
    
    std::string filePath(obj->VpiFile());
    if (!filePath.empty()) {
        auto it = filePathToId_.find(filePath);
        if (it != filePathToId_.end()) {
            loc.fileId = it->second;
        }
    }
    
    loc.line = obj->VpiLineNo();
    
    return loc;
}

KdbModuleSourceLocation KdbBuildListener::extractModuleLocation(const UHDM::module_inst* obj, bool isInstance) {
    KdbModuleSourceLocation loc;
    loc.fileId = 0;
    loc.startLine = 0;
    loc.endLine = 0;
    
    if (!obj) return loc;
    
    // Get file location using VpiFile
    std::string filePath(obj->VpiFile());
    if (!filePath.empty()) {
        auto it = filePathToId_.find(filePath);
        if (it != filePathToId_.end()) {
            loc.fileId = it->second;
        }
    }
    loc.startLine = obj->VpiLineNo();
    
    // Scan for endmodule
    if (loc.fileId != 0 && loc.startLine > 0) {
        const auto* fileInfo = builder_.findFileById(loc.fileId);
        const auto* fileContent = builder_.findFileContentById(loc.fileId);
        if (fileInfo && fileContent && !fileContent->data.empty()) {
            std::string contentStr(fileContent->data.begin(), fileContent->data.end());
            loc.endLine = findEndmoduleLine(contentStr, loc.startLine);
        } else {
            loc.endLine = loc.startLine;
        }
    } else {
        loc.endLine = loc.startLine;
    }
    
    return loc;
}

uint32_t KdbBuildListener::findEndmoduleLine(const std::string& content, uint32_t startLine) {
    std::istringstream stream(content);
    std::string line;
    uint32_t currentLine = 0;
    uint32_t lastNonEmptyLine = startLine;
    int braceDepth = 0;
    bool foundModule = false;
    
    while (std::getline(stream, line)) {
        currentLine++;
        
        // Skip lines before start line
        if (currentLine < startLine) continue;
        
        // Mark that we've reached the module line
        if (currentLine == startLine) {
            foundModule = true;
        }
        
        // Only process after finding the module keyword line
        if (!foundModule) continue;
        
        // Track brace depth to handle nested structures
        for (char c : line) {
            if (c == '(' || c == '[' || c == '{') braceDepth++;
            else if (c == ')' || c == ']' || c == '}') braceDepth--;
        }
        
        // Check for endmodule keyword (only at brace depth 0 to avoid matching in strings/comments)
        if (braceDepth == 0) {
            // Remove comments for checking
            std::string checkLine = line;
            size_t commentPos = checkLine.find("//");
            if (commentPos != std::string::npos) {
                checkLine = checkLine.substr(0, commentPos);
            }
            
            // Check for endmodule - must be at the start of line (after whitespace)
            size_t pos = checkLine.find("endmodule");
            if (pos != std::string::npos) {
                // Verify it's not part of another word by checking preceding character
                if (pos == 0 || std::isspace(checkLine[pos - 1])) {
                    return currentLine;
                }
            }
        }
        
        // Track last non-empty line as fallback
        if (!line.empty() && line.find_first_not_of(" \t\r\n") != std::string::npos) {
            lastNonEmptyLine = currentLine;
        }
    }
    
    // If endmodule not found, return the last non-empty line of the file
    return lastNonEmptyLine;
}

SignalType KdbBuildListener::convertSignalType(int32_t uhdmNetType) {
    switch (uhdmNetType) {
        case vpiWire: return SignalType::WIRE;
        case vpiReg: return SignalType::REG;
        case vpiNet: return SignalType::LOGIC;  // vpiLogicNet == vpiNet in Surelog UHDM (logic nets)
        case vpiLogicVar: return SignalType::LOGIC;
        case vpiBitVar: return SignalType::BIT;
        case vpiIntVar: return SignalType::INTEGER;
        case vpiRealVar: return SignalType::REAL;
        default: return SignalType::UNKNOWN;
    }
}

std::string KdbBuildListener::extractTypeName(const UHDM::ref_typespec* refTs, const UHDM::typespec* actualTs) {
    // Prefer the alias name as referenced/declared at the use site (e.g.
    // "frontend_exception_t" / "ariane_pkg::frontend_exception_t"), which is
    // exactly what the user sees (and double-clicks) in source.
    if (refTs && !refTs->VpiName().empty()) return std::string(refTs->VpiName());
    if (actualTs && !actualTs->VpiName().empty()) return std::string(actualTs->VpiName());
    return std::string();
}

uint32_t KdbBuildListener::findTypeEndLine(uint32_t fileId, uint32_t startLine) const {
    if (fileId == 0 || startLine == 0) return startLine;
    std::string content = builder_.getSourceFileContent(fileId);
    if (content.empty()) return startLine;
    // Advance to the start of `startLine` (1-based).
    size_t pos = 0;
    uint32_t lineNo = 1;
    while (lineNo < startLine && pos < content.size()) {
        if (content[pos] == '\n') ++lineNo;
        ++pos;
    }
    if (pos >= content.size()) return startLine;
    int depth = 0;
    bool opened = false;
    uint32_t curLine = startLine;
    for (; pos < content.size(); ++pos) {
        char c = content[pos];
        if (c == '\n') { ++curLine; continue; }
        if (c == '{') { ++depth; opened = true; }
        else if (c == '}') {
            if (depth > 0) --depth;
            if (opened && depth == 0) return curLine;
        }
    }
    return curLine;  // best-effort if EOF reached first
}

bool KdbBuildListener::collectMembersForNetObject(const UHDM::BaseClass* netObj,
                                                  UHDM::BaseClass* ctx,
                                                  std::vector<SignalDefInfo>& out) {
    if (!netObj) return false;
    auto* base = const_cast<UHDM::BaseClass*>(netObj);
    auto* ln = base->Cast<UHDM::logic_net>();
    auto* an = ln ? nullptr : base->Cast<UHDM::array_net>();
    if (!ln && !an) return false;
    auto* refTs = ln ? ln->Typespec() : an->Typespec();
    if (!refTs) return false;
    auto* actual = refTs->Actual_typespec();
    if (!actual) return false;
    const UHDM::typespec* actualTs = actual;
    if (auto* pa = actual->Cast<UHDM::packed_array_typespec>()) {
        if (auto* er = pa->Elem_typespec())
            if (auto* et = er->Actual_typespec()) actualTs = et;
    } else if (auto* ua = actual->Cast<UHDM::array_typespec>()) {
        if (auto* er = ua->Elem_typespec())
            if (auto* et = er->Actual_typespec()) actualTs = et;
    }
    if (!actualTs->Cast<UHDM::struct_typespec>() &&
        !actualTs->Cast<UHDM::union_typespec>())
        return false;
    collectStructMembers(actualTs, out, ctx);
    return !out.empty();
}

void KdbBuildListener::collectStructMembers(const UHDM::typespec* ts, std::vector<SignalDefInfo>& out, UHDM::BaseClass* inst) {
    if (!ts) return;
    const UHDM::struct_typespec* st = ts->Cast<UHDM::struct_typespec>();
    const UHDM::union_typespec* un = st ? nullptr : ts->Cast<UHDM::union_typespec>();
    const auto* membersVec = st ? st->Members() : (un ? un->Members() : nullptr);
    if (!membersVec) return;
    for (const auto* mem : *membersVec) {
        if (!mem) continue;
        SignalDefInfo m;
        m.name = std::string(mem->VpiName());
        m.declaration = KdbSourceLocation{};  // avoid uninitialized garbage
        m.direction = PortDirection::UNKNOWN;
        m.msb = 0;
        m.lsb = 0;
        const UHDM::ref_typespec* refTs = mem->Typespec();
        const UHDM::typespec* actual = refTs ? refTs->Actual_typespec() : nullptr;
        // Peel array dimensions (packed/unpacked) so members that are arrays of
        // a user type are classified by their ELEMENT kind and stay expandable
        // (array-of-struct, array-of-enum, ...). The peeled dimensions are
        // recorded so the waveform can expand one dimension at a time.
        const UHDM::typespec* prePeel = actual;
        bool wasPackedArray = false;
        if (actual) {
            if (actual->Cast<UHDM::packed_array_typespec>() || actual->Cast<UHDM::array_typespec>()) {
                wasPackedArray = actual->Cast<UHDM::packed_array_typespec>() != nullptr;
                collectArrayDims(actual, m.arrayDims, /*inst=*/nullptr);
                const UHDM::typespec* elem = nullptr;
                if (auto* pa = actual->Cast<UHDM::packed_array_typespec>()) {
                    if (pa->Elem_typespec()) elem = pa->Elem_typespec()->Actual_typespec();
                } else if (auto* ua = actual->Cast<UHDM::array_typespec>()) {
                    if (ua->Elem_typespec()) elem = ua->Elem_typespec()->Actual_typespec();
                }
                actual = elem;
            }
        }
        m.isSigned = isSignedTypespec(actual);
        if (!actual) {
            m.type = SignalType::UNKNOWN;
        } else if (const UHDM::struct_typespec* sm = actual->Cast<UHDM::struct_typespec>()) {
            m.type = SignalType::STRUCT;
            m.isPacked = sm->VpiPacked();
            collectStructMembers(actual, m.members, inst);
        } else if (const UHDM::union_typespec* um = actual->Cast<UHDM::union_typespec>()) {
            m.type = SignalType::UNION;
            m.isPacked = um->VpiPacked();
            collectStructMembers(actual, m.members, inst);
        } else if (auto* lt = actual->Cast<UHDM::logic_typespec>()) {
            m.type = SignalType::LOGIC;
            // logic_typespec carries its own packed range (e.g. [63:0]).
            if (lt->Ranges() && !lt->Ranges()->empty()) {
                // Ranges are most-significant first.
                auto* r = (*lt->Ranges())[0];
                if (r && r->Left_expr() && r->Right_expr()) {
                    m.msb = static_cast<uint32_t>(evalUhdmExpr(r->Left_expr(), nullptr));
                    m.lsb = static_cast<uint32_t>(evalUhdmExpr(r->Right_expr(), nullptr));
                }
            } else if (auto bt = lt->Cast<UHDM::bit_typespec>()) {
                // single bit — msb/lsb stay 0
            } else {
                // Integer/real types (int, integer, shortint, byte, ...)
                // These are NOT vectors.  Use the declared width.
                if (auto it = lt->Cast<UHDM::integer_typespec>()) {
                    // Default Verilog integer is 32-bit
                    m.msb = 31; m.lsb = 0;
                }
            }
        } else if (const UHDM::enum_typespec* em = actual->Cast<UHDM::enum_typespec>()) {
            m.type = SignalType::ENUM;
            collectEnumLiterals(em, m.enumLiterals);
        } else {
            m.type = SignalType::UNKNOWN;
        }
        // Struct/union/enum-typed members carry no packed range of their own
        // in UHDM, so the dispatch above leaves their width at the 0 default
        // (read back as a 1-bit member) no matter how wide the type really
        // is. Consumers lay out the parent's members from these widths, so a
        // wide member recorded as 1 bit shifts every following member's bit
        // range — and for a union member the inconsistent widths make the
        // web client's bit-extract trap. Record the member type's true
        // flattened width instead. Array members keep their dimension-based
        // encoding (their element width is derived from the element type's
        // own members), so only plain members are fixed up here. Unpacked
        // struct/union members are not bit-laid-out, so they are left alone.
        if (m.arrayDims.empty() &&
            (m.type == SignalType::ENUM ||
             ((m.type == SignalType::STRUCT || m.type == SignalType::UNION) &&
              m.isPacked))) {
            uint32_t flatW = computeFlattenedBitWidth(
                const_cast<UHDM::typespec*>(actual), inst);
            if (flatW > 1) {
                m.msb = flatW - 1;
                m.lsb = 0;
            }
        }
        // Plain logic members whose packed range is sized through a
        // parameter-struct member reference (e.g. `logic [CVA6Cfg.VLEN-1:0]
        // pc`) defeat the direct range-expression evaluation above, leaving
        // msb/lsb at the 0 default — indistinguishable from a 1-bit member,
        // so consumers lay out every following member at the wrong bit
        // offset. Recover the elaborated width from the typespec, as for
        // the struct/union/enum members above. (A genuine 1-bit member has
        // flatW == 1 and is left untouched.)
        if (m.type == SignalType::LOGIC && m.msb == 0 && m.lsb == 0 &&
            (m.arrayDims.empty() || wasPackedArray)) {
            // Size the PRE-PEEL typespec: after the array peel `actual`
            // is the scalar element, whose size is 1 regardless of the
            // packed range the member actually carries.
            uint32_t flatW = computeFlattenedBitWidth(
                const_cast<UHDM::typespec*>(prePeel ? prePeel : actual), inst);
            if (flatW > 1) {
                m.msb = flatW - 1;
                m.lsb = 0;
                // A packed range is a width, not an unpacked dimension;
                // drop any dimension record the peel made for it.
                if (wasPackedArray) m.arrayDims.clear();
            }
        }
        // For members that are themselves a named struct/union/enum, record the
        // type alias and register its (deduplicated) definition site so the web
        // client can jump to it.
        if (m.type == SignalType::STRUCT || m.type == SignalType::UNION || m.type == SignalType::ENUM) {
            std::string memTypeName = extractTypeName(refTs, actual);
            if (!memTypeName.empty()) {
                m.typeName = memTypeName;
                KdbSourceLocation memLoc = extractLocation(actual);
                uint32_t mf = memLoc.fileId, ml = memLoc.line;
                const std::vector<EnumLiteralInfo>* lits =
                    (m.type == SignalType::ENUM && !m.enumLiterals.empty()) ? &m.enumLiterals : nullptr;
                builder_.registerTypeDefinition(memTypeName, m.type, m.isPacked, mf, ml, findTypeEndLine(mf, ml), lits);
            }
        }
        out.push_back(std::move(m));
    }
}

PortDirection KdbBuildListener::convertPortDirection(int direction) {
    switch (direction) {
        case vpiInput: return PortDirection::INPUT;
        case vpiOutput: return PortDirection::OUTPUT;
        case vpiInout: return PortDirection::INOUT;
        default: return PortDirection::UNKNOWN;
    }
}

void KdbBuildListener::linkInstancesToDefinitions() {
    VERBOSE_LOG("DEBUG: Linking instances to definitions, count=" << instanceDefNames_.size() << "\n");
    
    for (const auto& [defName, instanceId] : instanceDefNames_) {
        // defName may or may not have "work@" prefix, handle both cases
        std::string defFullName;
        if (defName.find("work@") == 0) {
            // defName already has work@ prefix
            defFullName = defName;
        } else {
            // Add work@ prefix
            defFullName = "work@" + defName;
        }
        
        // Find definition module
        const ModuleInfo* defModule = builder_.findModuleByName(defFullName);
        if (defModule) {
            // Update instance's defModuleId
            ModuleInfo* instanceModule = const_cast<ModuleInfo*>(builder_.findModuleById(instanceId));
            if (instanceModule) {
                // Use getModuleId to get ID from pointer
                instanceModule->defModuleId = builder_.getModuleId(defModule);
                // Share the definition's signal defs so instance signals can be
                // materialized (getSignalDefs()/buildSignalInfo). Without this,
                // instance modules have empty signalDefs and lookups such as
                // getDrivers()/getLoads() drop every instance signal.
                instanceModule->externalSignalDefs = &defModule->signalDefs;
                VERBOSE_LOG("DEBUG: Linked instance id=" << instanceId
                          << " -> definition id=" << builder_.getModuleId(defModule)
                          << " (" << defFullName << ")\n");
                // Note: Signal ID sync is now done in addModule
            }
        } else {
            // No standalone defmodule exists (nested-only module such as
            // picorv32_core). Point the instance's defModuleId at the module
            // type's INTERNAL-driver SOURCE (the first instance analyzed), so the
            // lookup-time merge (getMergedDriverLocations in kdb_viewer.cpp) can
            // find the source's internal drivers and remap them onto this
            // instance. Share that source's signal defs so this instance's
            // signals materialize correctly.
            auto srcIt = driverSourceModuleId_.find(defName);
            if (srcIt != driverSourceModuleId_.end()) {
                ModuleInfo* srcMod = const_cast<ModuleInfo*>(builder_.findModuleById(srcIt->second));
                ModuleInfo* instanceModule = const_cast<ModuleInfo*>(builder_.findModuleById(instanceId));
                if (srcMod && instanceModule) {
                    instanceModule->defModuleId = srcIt->second;
                    instanceModule->externalSignalDefs = &srcMod->signalDefs;
                    VERBOSE_LOG("DEBUG: Linked (nested) instance id=" << instanceId
                              << " -> source id=" << srcIt->second << " (" << defFullName << ")\n");
                }
            } else {
                VERBOSE_LOG("DEBUG: Definition module not found: " << defFullName
                          << " for instance id=" << instanceId << "\n");
            }
        }
    }
}

void KdbBuildListener::finishBuild() {
    VERBOSE_LOG("DEBUG: Finishing build, committing signal instances...\n");
    
    // 1. Link instances to definitions (if not already done)
    linkInstancesToDefinitions();
    
    // 2. Commit all signal instances to global array (assigns global IDs)
    builder_.commitSignalInsts();
    
    // 3. Resolve the driver edges collected during the walk to global signal
    //    IDs and attach them. Done once, after commit, with O(1) pointer/name
    //    lookups -- no per-signal search.
    if (driverTracingEnabled_) {
        driverAnalyzer_->resolveEdges();
    }
    
    VERBOSE_LOG("DEBUG: Build finished, signal instances committed.\n");
}

}
}
