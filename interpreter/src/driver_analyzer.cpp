#include "driver_analyzer.h"
#include "types.h"

#include <uhdm/uhdm.h>
#include <uhdm/vpi_user.h>

#include <iostream>
#include <set>
#include <tuple>

namespace hwda {
namespace interpreter {

DriverAnalyzer::DriverAnalyzer(KdbBuilder& builder, std::unordered_map<std::string, uint64_t>& filePathToId)
    : builder_(builder), filePathToId_(filePathToId) {}

void DriverAnalyzer::analyzeContinuousAssignments(const UHDM::module_inst* module) {
    if (!module) return;

    currentScopePrefix_ = xlateName(std::string(module->VpiFullName()));
    collectContAssigns(module->Cont_assigns());
    // Net declaration assignments (`wire [3:0] s = {...};`) hang off the
    // net object itself, not the module's cont-assign list.
    if (auto* nets = module->Nets()) {
        for (auto* net : *nets) {
            if (net) collectContAssigns(net->Cont_assigns());
        }
    }
}

void DriverAnalyzer::collectContAssigns(UHDM::VectorOfcont_assign* contAssigns) {
    if (!contAssigns) return;

    for (auto* contAssign : *contAssigns) {
        if (!contAssign) continue;
        
        auto* lhs = contAssign->Lhs();
        auto* rhs = contAssign->Rhs();
        if (!lhs) continue;

        // Driven signals: a plain ref (pointer fast path + name fallback),
        // a hier_path member select, or every member of a concat LHS.
        std::vector<std::pair<uintptr_t, std::string>> targets;
        lhsTargets(lhs->Cast<UHDM::expr>(), targets);
        if (targets.empty()) continue;

        uint32_t line = contAssign->VpiLineNo();

        for (auto& target : targets) {
            uintptr_t drivenObj = target.first;
            const std::string& drivenName = target.second;
            // Record the edge. If RHS exists, each referenced signal becomes
            // a driver; otherwise this is a constant driver (driverObj = 0).
            // For a constant RHS (e.g. `assign x = 0;`) there are no signal
            // references, so record it explicitly as a constant driver at
            // the assignment line.
            if (rhs) {
                if (auto* rhsExpr = rhs->Cast<UHDM::expr>()) {
                    bool found = extractRhsSignals(rhsExpr, drivenObj, drivenName, line,
                                                   kDriverKindContAssign, false);
                    if (!found) {
                        rawEdges_.push_back({drivenObj, 0, drivenName, std::string(), line, false, kDriverKindContAssign, false});
                    }
                } else {
                    rawEdges_.push_back({drivenObj, 0, drivenName, std::string(), line, false, kDriverKindContAssign, false});
                }
            } else {
                rawEdges_.push_back({drivenObj, 0, drivenName, std::string(), line, false, kDriverKindContAssign, false});
            }
        }
    }
}

void DriverAnalyzer::analyzeProceduralAssignments(const UHDM::module_inst* module) {
    if (!module) return;
    
    std::string moduleName(module->VpiFullName());
    currentScopePrefix_ = xlateName(moduleName);
    VERBOSE_LOG("DEBUG: analyzeProceduralAssignments for module: " << moduleName << "\n");
    
    // Process all processes (always/initial blocks), including those
    // inside generate scopes.
    // Note: UHDM uses Process() not Processes()
    collectProcesses(module->Process());
}

size_t DriverAnalyzer::analyzeGenScope(const UHDM::gen_scope* genScope) {
    if (!genScope) return 0;
    std::string fullName(genScope->VpiFullName());
    if (!genScopeAnalyzed_.insert(fullName).second) return 0;
    size_t before = rawEdges_.size();
    currentScopePrefix_ = xlateName(fullName);
    collectContAssigns(genScope->Cont_assigns());
    collectProcesses(genScope->Process());
    // Nested generate constructs (a for/if scope inside another scope)
    // hang off Gen_scope_arrays; the traversal does not deliver every
    // nested scope to the listener, so walk them here. The visited set
    // above keeps a scope the traversal DOES deliver from being
    // collected twice.
    if (auto* arrays = genScope->Gen_scope_arrays()) {
        for (auto* arr : *arrays) {
            if (!arr) continue;
            if (auto* scopes = arr->Gen_scopes()) {
                for (auto* child : *scopes) {
                    analyzeGenScope(child);
                }
            }
        }
    }
    return rawEdges_.size() - before;
}

void DriverAnalyzer::collectProcesses(UHDM::VectorOfprocess_stmt* process) {
    // Note: UHDM uses Process() not Processes()
    if (process) {
        VERBOSE_LOG("DEBUG: Found " << process->size() << " processes\n");
        // Process is a VectorOfprocess_stmt
        for (auto* p : *process) {
            if (!p) continue;
            VERBOSE_LOG("DEBUG: Processing process, type=" << p->VpiType() << "\n");
            processProcessStmt(p);
        }
    } else {
        VERBOSE_LOG("DEBUG: No processes found\n");
    }
}

void DriverAnalyzer::analyzePortConnections(const UHDM::module_inst* module) {
    if (!module) return;
    
    std::string moduleName(module->VpiFullName());
    std::string instName(module->VpiName());
    std::string defName(module->VpiDefName());
    
    VERBOSE_LOG("DEBUG: analyzePortConnections for module: " << moduleName 
              << " (instName='" << instName << "', defName='" << defName << "')\n");
    
    // Process both module definitions and instances
    // For definitions (instName empty), we still want to analyze their port connections
    // when they are used as instances
    
    // Get ports for this module
    auto ports = module->Ports();
    if (!ports) {
        VERBOSE_LOG("DEBUG: No ports found for module\n");
        return;
    }
    
    VERBOSE_LOG("DEBUG: Found " << ports->size() << " ports\n");
    
    for (auto* port : *ports) {
        if (!port) continue;
        
        std::string portName(port->VpiName());
        int portDirection = port->VpiDirection();
        
        VERBOSE_LOG("DEBUG: Processing port: " << portName << " direction=" << portDirection << "\n");
        
        // Get the high_conn (parent module side connection) and low_conn (sub-module side)
        UHDM::any* highConn = port->High_conn();
        UHDM::any* lowConn = port->Low_conn();
        
        // Get the parent signal name from high_conn
        std::string parentSignalName;
        uintptr_t parentObj = 0;
        KdbSourceLocation parentSignalLoc;
        if (highConn) {
            if (auto* refObj = highConn->Cast<UHDM::ref_obj>()) {
                parentSignalName = std::string(refObj->VpiFullName());
                if (auto* actualSignal = refObj->Actual_group()) {
                    parentObj = reinterpret_cast<uintptr_t>(actualSignal);
                    parentSignalLoc = extractLocation(actualSignal);
                } else {
                    parentSignalLoc = extractLocation(refObj);
                }
            } else {
                parentSignalName = std::string(highConn->VpiName());
                parentSignalLoc = extractLocation(highConn);
            }
        }
        
        // The parent module's scope path (the sub-instance's full name
        // minus its last component): concat members live there.
        size_t lastDot = moduleName.rfind('.');
        std::string parentScopePrefix = lastDot == std::string::npos
            ? std::string() : moduleName.substr(0, lastDot);

        // Parent-side references for this connection. Normally a single
        // ref; a concatenation high_conn (`.d_o({a, b, c})`) expands to
        // one reference per member so every member signal gets its own
        // edge - treating the concat as a single reference used to leave
        // all of its members driverless.
        std::vector<std::pair<uintptr_t, std::string>> parentRefs;
        if (highConn) {
            if (auto* op = highConn->Cast<UHDM::operation>()) {
                if (op->VpiOpType() == vpiConcatOp || op->VpiOpType() == vpiMultiConcatOp) {
                    std::vector<UHDM::any*> work;
                    if (auto* ops = op->Operands()) {
                        for (auto* o : *ops) work.push_back(o);
                    }
                    while (!work.empty()) {
                        UHDM::any* cur = work.back(); work.pop_back();
                        if (!cur) continue;
                        if (auto* rop = cur->Cast<UHDM::ref_obj>()) {
                            // A concat operand's own VpiFullName is
                            // rendered as a member path of the connected
                            // port (work@top.u_leaf.pair_o.cat_a) and its
                            // Actual_group is the port-side object, so
                            // neither identifies the member signal. The
                            // member is the operand's leaf name in the
                            // PARENT module's scope; resolve by that name
                            // (no pointer - it would hit the port).
                            std::string memberName(rop->VpiName());
                            std::string fullName = parentScopePrefix.empty()
                                ? memberName
                                : parentScopePrefix + "." + memberName;
                            parentRefs.push_back({0, fullName});
                        } else if (auto* cop = cur->Cast<UHDM::operation>()) {
                            if ((cop->VpiOpType() == vpiConcatOp ||
                                 cop->VpiOpType() == vpiMultiConcatOp) && cop->Operands()) {
                                for (auto* o2 : *cop->Operands()) work.push_back(o2);
                            }
                        } else if (auto* hp = cur->Cast<UHDM::hier_path>()) {
                            std::string n = hierPathFullName(hp);
                            if (!n.empty()) parentRefs.push_back({0, n});
                        }
                    }
                }
            }
        }
        if (parentRefs.empty() && !parentSignalName.empty()) {
            parentRefs.push_back({parentObj, parentSignalName});
        }

        // Get the sub-module signal name from low_conn
        std::string subModuleSignalName;
        uintptr_t subModuleObj = 0;
        KdbSourceLocation subModuleSignalLoc;
        if (lowConn) {
            if (auto* refObj = lowConn->Cast<UHDM::ref_obj>()) {
                subModuleSignalName = std::string(refObj->VpiFullName());
                if (auto* actualSignal = refObj->Actual_group()) {
                    subModuleObj = reinterpret_cast<uintptr_t>(actualSignal);
                    subModuleSignalLoc = extractLocation(actualSignal);
                } else {
                    subModuleSignalLoc = extractLocation(refObj);
                }
            } else {
                subModuleSignalName = std::string(lowConn->VpiName());
                subModuleSignalLoc = extractLocation(lowConn);
            }
        }
        
        if (subModuleSignalName.empty()) {
            subModuleSignalName = moduleName + "." + portName;
        }
        
        // Use module instance's line number for port connection location
        KdbSourceLocation portLoc = extractLocation(module);
        
        // Process output/inout ports: sub-module output drives parent module signal
        if (portDirection == vpiOutput || portDirection == vpiInout) {
            if (parentRefs.empty()) {
                VERBOSE_LOG("DEBUG: Empty parent signal name for output port " << portName << "\n");
                continue;
            }
            
            VERBOSE_LOG("DEBUG: Output port connection: " << subModuleSignalName << " -> " << parentSignalName 
                      << " at module instance line " << portLoc.line << "\n");
            
            // Edge: sub-module output drives parent module signal.
            // Case A (output-port): driver is the sub-instance's own port ->
            // use the driver's declaration line in resolveEdges (flag = true).
            for (const auto& pr : parentRefs) {
                rawEdges_.push_back({pr.first, subModuleObj, pr.second, subModuleSignalName, portLoc.line, true, kDriverKindPort, false});
            }
        }
        
        // Process input ports: parent module signal drives sub-module input
        if (portDirection == vpiInput || portDirection == vpiInout) {
            if (parentRefs.empty()) {
                VERBOSE_LOG("DEBUG: Empty parent signal name for input port " << portName << "\n");
                continue;
            }
            
            VERBOSE_LOG("DEBUG: Input port connection: " << parentSignalName << " -> " << subModuleSignalName 
                      << " at module instance line " << portLoc.line << "\n");
            
            // Edge: parent module signal drives sub-module input.
            // Case B (input-port): driver is the parent-scope signal. The
            // connection line (instance header) is imprecise, so use the
            // driver's declaration line in resolveEdges (flag = true).
            for (const auto& pr : parentRefs) {
                rawEdges_.push_back({subModuleObj, pr.first, subModuleSignalName, pr.second, portLoc.line, true, kDriverKindPort, false});
            }
        }
    }
}

void DriverAnalyzer::processProcessStmt(const UHDM::process_stmt* process) {
    if (!process) return;
    
    // Get the statement body of the process
    auto* stmt = process->Stmt();
    if (!stmt) {
        VERBOSE_LOG("DEBUG: Process has no stmt\n");
        return;
    }
    
    VERBOSE_LOG("DEBUG: Process stmt type=" << stmt->VpiType() << "\n");
    
    // Recursively process any statement type
    processStmt(stmt);
}

void DriverAnalyzer::processStmt(const UHDM::BaseClass* stmt) {
    if (!stmt) return;
    
    VERBOSE_LOG("DEBUG: processStmt type=" << stmt->VpiType() << "\n");
    
    // Process begin block
    if (auto* beginBlock = stmt->Cast<UHDM::begin>()) {
        VERBOSE_LOG("DEBUG: Found begin block\n");
        auto stmts = beginBlock->Stmts();
        if (stmts) {
            VERBOSE_LOG("DEBUG: Begin block has " << stmts->size() << " statements\n");
            for (auto* s : *stmts) {
                processStmt(s);
            }
        }
    }
    // Process named begin block (`begin : name ... end`) - a distinct
    // UHDM class from `begin`, so the cast above does not match it.
    // Without this branch every assignment inside a named block (the
    // conventional style for combinational logic in large RTL codebases)
    // is silently pruned and its signals lose all recorded drivers.
    else if (auto* namedBegin = stmt->Cast<UHDM::named_begin>()) {
        auto stmts = namedBegin->Stmts();
        if (stmts) {
            for (auto* s : *stmts) {
                processStmt(s);
            }
        }
    }
    // Process fork / named fork blocks - same Stmts() walk.
    else if (auto* forkStmt = stmt->Cast<UHDM::fork_stmt>()) {
        auto stmts = forkStmt->Stmts();
        if (stmts) {
            for (auto* s : *stmts) {
                processStmt(s);
            }
        }
    }
    else if (auto* namedFork = stmt->Cast<UHDM::named_fork>()) {
        auto stmts = namedFork->Stmts();
        if (stmts) {
            for (auto* s : *stmts) {
                processStmt(s);
            }
        }
    }
    // Process if statement
    else if (auto* ifStmt = stmt->Cast<UHDM::if_stmt>()) {
        VERBOSE_LOG("DEBUG: Found if statement\n");
        // Process then statement
        auto* thenStmt = ifStmt->VpiStmt();
        if (thenStmt) {
            VERBOSE_LOG("DEBUG: Processing then branch\n");
            processStmt(thenStmt);
        }
        
        // Note: UHDM if_stmt may not have VpiElseStmt, skip else processing for now
    }
    // Process if-else statement
    else if (auto* ifElseStmt = stmt->Cast<UHDM::if_else>()) {
        VERBOSE_LOG("DEBUG: Found if-else statement\n");
        // Process then statement
        auto* thenStmt = ifElseStmt->VpiStmt();
        if (thenStmt) {
            VERBOSE_LOG("DEBUG: Processing then branch\n");
            processStmt(thenStmt);
        }
        // Process else statement
        auto* elseStmt = ifElseStmt->VpiElseStmt();
        if (elseStmt) {
            VERBOSE_LOG("DEBUG: Processing else branch\n");
            processStmt(elseStmt);
        }
    }
    // Process case statement (case/casez/casex) - each case_item has a body
    // statement reached via Stmt(). Without this, assignments nested inside a
    // case (e.g. `case (state) ... mem_wstrb <= 0;`) were never traversed and
    // the driver at that line was lost entirely.
    else if (auto* caseStmt = stmt->Cast<UHDM::case_stmt>()) {
        VERBOSE_LOG("DEBUG: Found case statement\n");
        auto* items = caseStmt->Case_items();
        if (items) {
            for (auto* item : *items) {
                if (!item) continue;
                auto* bodyStmt = item->Stmt();
                if (bodyStmt) {
                    processStmt(bodyStmt);
                }
            }
        }
    }
    // Process loop statements (for / while / foreach / repeat) - body via Stmt()
    else if (auto* loopStmt = stmt->Cast<UHDM::for_stmt>()) {
        auto* bodyStmt = loopStmt->VpiStmt();
        if (bodyStmt) processStmt(bodyStmt);
    }
    else if (auto* loopStmt = stmt->Cast<UHDM::while_stmt>()) {
        auto* bodyStmt = loopStmt->VpiStmt();
        if (bodyStmt) processStmt(bodyStmt);
    }
    else if (auto* loopStmt = stmt->Cast<UHDM::foreach_stmt>()) {
        auto* bodyStmt = loopStmt->VpiStmt();
        if (bodyStmt) processStmt(bodyStmt);
    }
    else if (auto* loopStmt = stmt->Cast<UHDM::repeat>()) {
        auto* bodyStmt = loopStmt->VpiStmt();
        if (bodyStmt) processStmt(bodyStmt);
    }
    // Process assignment
    else if (auto* assign = stmt->Cast<UHDM::assignment>()) {
        VERBOSE_LOG("DEBUG: Found assignment\n");
        processAssignment(assign);
    }
    // Process event control (like @(posedge clk))
    else if (auto* eventCtrl = stmt->Cast<UHDM::event_control>()) {
        VERBOSE_LOG("DEBUG: Found event_control, processing stmt\n");
        auto* eventStmt = eventCtrl->Stmt();
        if (eventStmt) {
            bool prevContext = edgeTriggeredContext_;
            edgeTriggeredContext_ = prevContext || eventControlIsEdgeTriggered(eventCtrl);
            processStmt(eventStmt);
            edgeTriggeredContext_ = prevContext;
        }
    }
}

void DriverAnalyzer::processAssignment(const UHDM::assignment* assign) {
    if (!assign) return;

    // VpiBlocking() distinguishes `=` from `<=`; combined with the
    // edge-triggered context this separates flop outputs
    // (NONBLOCKING in a clocked process) from combinational writes.
    const uint8_t kind = assign->VpiBlocking() ? kDriverKindBlocking
                                               : kDriverKindNonBlocking;
    const bool edge = edgeTriggeredContext_;
    
    auto* lhs = assign->Lhs();
    auto* rhs = assign->Rhs();
    if (!lhs) return;

    // Driven signals: a plain ref (pointer fast path + name fallback),
    // a hier_path member select, or every member of a concat LHS.
    std::vector<std::pair<uintptr_t, std::string>> targets;
    lhsTargets(lhs->Cast<UHDM::expr>(), targets);
    if (targets.empty()) {
        VERBOSE_LOG("DEBUG: Assignment has empty LHS name\n");
        return;
    }

    uint32_t line = assign->VpiLineNo();
    for (auto& target : targets) {
        uintptr_t drivenObj = target.first;
        const std::string& drivenName = target.second;
        VERBOSE_LOG("DEBUG: Processing assignment to " << drivenName << " at line " << line << "\n");

        // If RHS exists, each referenced signal becomes a driver; otherwise
        // this is a constant driver (driverObj = 0). For a constant RHS
        // (e.g. `x <= 0;`) there are no signal references, so record it
        // explicitly as a constant driver at the assignment line instead of
        // dropping the write.
        if (rhs) {
            if (auto* rhsExpr = rhs->Cast<UHDM::expr>()) {
                bool found = extractRhsSignals(rhsExpr, drivenObj, drivenName, line, kind, edge);
                if (!found) {
                    VERBOSE_LOG("DEBUG: Assignment RHS is a constant/non-signal expression\n");
                    rawEdges_.push_back({drivenObj, 0, drivenName, std::string(), line, false, kind, edge});
                }
            } else {
                // RHS present but not modelled as an expr -> constant driver fallback.
                rawEdges_.push_back({drivenObj, 0, drivenName, std::string(), line, false, kind, edge});
            }
        } else {
            VERBOSE_LOG("DEBUG: Assignment has no RHS (constant assignment)\n");
            rawEdges_.push_back({drivenObj, 0, drivenName, std::string(), line, false, kind, edge});
        }
    }
}

bool DriverAnalyzer::extractRhsSignals(const UHDM::expr* expr, uintptr_t drivenObj,
                                       const std::string& drivenName, uint32_t line,
                                       uint8_t kind, bool edgeTriggered) {
    if (!expr) return false;
    
    bool found = false;
    if (auto* refObj = expr->Cast<UHDM::ref_obj>()) {
        uintptr_t driverObj = 0;
        std::string driverName;
        if (auto* actual = refObj->Actual_group()) {
            driverObj = reinterpret_cast<uintptr_t>(actual);
        }
        driverName = std::string(refObj->VpiFullName());
        // Instance-phase collection under a name rewrite: translate the
        // driver name to the defmodule form and drop the instance-object
        // pointer (see lhsTargets).
        {
            std::string tname = xlateName(driverName);
            if (tname != driverName) {
                driverName = tname;
                driverObj = 0;
            }
        }
        if (driverObj != 0 || !driverName.empty()) {
            VERBOSE_LOG("DEBUG: Found RHS signal: " << driverName << " for LHS: " << drivenName 
                      << " at line " << line << "\n");
            rawEdges_.push_back({drivenObj, driverObj, drivenName, driverName, line, false, kind, edgeTriggered});
            found = true;
        }
    }
    
    // Member-select / hierarchical reference: the driver is the base
    // signal the path reduces to (resolveObj strips the member suffix).
    if (auto* hp = expr->Cast<UHDM::hier_path>()) {
        std::string name = hierPathFullName(hp);
        if (!name.empty()) {
            rawEdges_.push_back({drivenObj, 0, drivenName, name, line, false, kind, edgeTriggered});
            return true;
        }
        return false;
    }

    if (auto* op = expr->Cast<UHDM::operation>()) {
        auto* operands = op->Operands();
        if (operands) {
            for (auto* operand : *operands) {
                if (auto* operandExpr = operand->Cast<UHDM::expr>()) {
                    if (extractRhsSignals(operandExpr, drivenObj, drivenName, line, kind, edgeTriggered))
                        found = true;
                }
            }
        }
    }
    return found;
}

void DriverAnalyzer::registerSignalObject(const UHDM::BaseClass* obj, uint64_t tempId) {
    if (!obj) return;
    uhdmToTempId_[reinterpret_cast<uintptr_t>(obj)] = tempId;
}

std::string DriverAnalyzer::hierPathFullName(const UHDM::hier_path* hp) {
    if (!hp) return std::string();
    auto elems = hp->Path_elems();
    if (!elems || elems->empty()) return std::string();
    std::string name = currentScopePrefix_;
    for (auto* e : *elems) {
        if (auto* r = e->Cast<UHDM::ref_obj>()) {
            if (!name.empty()) name += ".";
            name += std::string(r->VpiName());
        }
    }
    return name;
}

std::string DriverAnalyzer::xlateName(const std::string& name) {
    if (rewriteTo_.empty() || name.empty()) return name;
    if (name == rewriteFrom_) return rewriteTo_;
    if (name.size() > rewriteFrom_.size() &&
        name.compare(0, rewriteFrom_.size(), rewriteFrom_) == 0 &&
        name[rewriteFrom_.size()] == '.') {
        return rewriteTo_ + name.substr(rewriteFrom_.size());
    }
    return name;
}

void DriverAnalyzer::lhsTargets(const UHDM::expr* lhs,
                                std::vector<std::pair<uintptr_t, std::string>>& out) {
    if (!lhs) return;
    // Concatenation LHS: an operation node whose operands are the driven
    // members (nested concats included). Every member receives the edge;
    // the KDB driver model has no bit-slice granularity, so each member
    // is recorded with the assign's full RHS signal set.
    if (auto* op = lhs->Cast<UHDM::operation>()) {
        int opType = op->VpiOpType();
        if (opType == vpiConcatOp || opType == vpiMultiConcatOp) {
            if (auto* operands = op->Operands()) {
                for (auto* operand : *operands) {
                    if (auto* sub = operand->Cast<UHDM::expr>()) {
                        lhsTargets(sub, out);
                    }
                }
            }
            return;
        }
    }
    uintptr_t obj = 0;
    std::string name;
    if (auto* refObj = lhs->Cast<UHDM::ref_obj>()) {
        if (auto* actual = refObj->Actual_group()) {
            obj = reinterpret_cast<uintptr_t>(actual);
        }
        name = std::string(refObj->VpiFullName());
    }
    if (obj == 0 && name.empty()) {
        if (auto* hp = lhs->Cast<UHDM::hier_path>()) {
            name = hierPathFullName(hp);
        }
    }
    if (obj == 0 && name.empty()) {
        // Declaration-initialized net (`wire [3:0] s = {...};`): the
        // cont assign's LHS is the net object itself, not a ref to it.
        if (auto* netObj = lhs->Cast<UHDM::net>()) {
            obj = reinterpret_cast<uintptr_t>(netObj);
            name = std::string(netObj->VpiFullName());
        }
    }
    if (obj != 0 || !name.empty()) {
        // Instance-phase collection under a name rewrite: the edge
        // belongs on the defmodule's signal, so translate the name and
        // drop the instance-object pointer (it would resolve to the
        // instance's own signal instead).
        std::string tname = xlateName(name);
        if (tname != name) {
            name = tname;
            obj = 0;
        }
        out.push_back({obj, name});
    }
}

uint64_t DriverAnalyzer::resolveObj(uintptr_t objKey, const std::string& name) {
    // Fast path: UHDM object pointer -> tempId -> global ID.
    auto it = uhdmToTempId_.find(objKey);
    if (it != uhdmToTempId_.end()) {
        uint64_t tempId = it->second;
        uint32_t moduleId = static_cast<uint32_t>(tempId >> 32);
        uint32_t localIdx = static_cast<uint32_t>(tempId & 0xFFFFFFFF);
        uint64_t globalId = 0;
        if (builder_.tryGlobalIdFromTempId(tempId, globalId) &&
            globalId < builder_.getAllSignalInsts().size()) {
            return globalId;
        }
    }
    // Fallback: resolve by full name (post-commit signalFullNameToId_ holds
    // global IDs, so this is an O(1) hash lookup, not a scan).
    if (!name.empty()) {
        uint64_t id = builder_.getSignalGlobalIdByName(name);
        if (id != 0) return id;
        // Reduction helper: check the name, then repeatedly drop a
        // trailing [...] select or trailing .member component and
        // re-check. An assignment through a select - `assign s.valid =
        // ...`, `s.field <= ...`, a part-select LHS - references the
        // MEMBER object (carried as a name suffix), which is not a
        // registered signal; the driven/driver signal is the base
        // object.
        auto reduceMembers = [&](const std::string& n0) -> uint64_t {
            std::string b = n0;
            int plainStrips = 0;
            while (true) {
                uint64_t bid = builder_.getSignalGlobalIdByName(b);
                if (bid != 0) return bid;
                if (!b.empty() && b.back() == ']') {
                    size_t lb = b.rfind('[');
                    if (lb == std::string::npos) return 0;
                    b = b.substr(0, lb);
                    continue;
                }
                // Plain trailing components are member names only, and
                // members nest at most a couple deep (struct in struct).
                // Stripping further walks up the INSTANCE hierarchy and
                // can land on an ancestor instance-as-signal
                // (work@eh2_veer_wrapper.veer absorbed thousands of
                // bp_ctl edges this way) — a wrong-signal hit, which is
                // worse than a miss.
                if (plainStrips >= 2) return 0;
                size_t dot = b.rfind('.');
                if (dot == std::string::npos) return 0;
                b = b.substr(0, dot);
                plainStrips++;
            }
        };
        std::string base = name;
        // Member reduction BEFORE generate-scope removal, but bounded
        // (see reduceMembers): for a member assign
        // (work@top.probe_o.fld_q) the base signal is the registered
        // prefix, and removing the middle component instead would land
        // on a like-named sibling signal (fld_q). The bound is what
        // makes this order safe for hierarchy paths: reducing
        // work@eh2_veer_wrapper.veer.ifu.bp.genblk2.sig can strip only
        // the leaf and the scope component, reaching only unregistered
        // prefixes — never an ancestor instance-as-signal.
        uint64_t mid = reduceMembers(base);
        if (mid != 0) return mid;
        // Generate-scope component removal: a reference collected from
        // inside generate scopes carries one extra middle component per
        // enclosing scope INSIDE the signal's own module
        // (work@top.gen_yes.sig; in an instance path,
        // work@top.ifu.bp.genblk2.sig), while the signal is registered
        // under its declaration path — scope components that wrap
        // INSTANCES are part of the registered path and stay. Remove
        // middle components one at a time, innermost first
        // (member-reducing each candidate); if no single removal
        // matches, drop the innermost middle component and retry, which
        // walks stacked scopes.
        {
            auto splitDots = [](const std::string& s) {
                std::vector<std::string> comps;
                size_t p = 0;
                while (true) {
                    size_t dot = s.find('.', p);
                    if (dot == std::string::npos) { comps.push_back(s.substr(p)); break; }
                    comps.push_back(s.substr(p, dot - p));
                    p = dot + 1;
                }
                return comps;
            };
            auto joinWithout = [](const std::vector<std::string>& comps, size_t skip) {
                std::string cand;
                for (size_t i = 0; i < comps.size(); i++) {
                    if (i == skip) continue;
                    if (!cand.empty()) cand += '.';
                    cand += comps[i];
                }
                return cand;
            };
            std::string cur = base;
            for (int iter = 0; iter < 5; iter++) {
                std::vector<std::string> comps = splitDots(cur);
                if (comps.size() < 3) break;
                for (size_t skip = comps.size() - 2; ; --skip) {
                    uint64_t gid = reduceMembers(joinWithout(comps, skip));
                    if (gid != 0) return gid;
                    if (skip == 1) break;
                }
                cur = joinWithout(comps, comps.size() - 2);
            }
        }
        // (No further fallbacks: the name matches no registered signal.)
    }
    return 0;
}

bool DriverAnalyzer::exprContainsEdge(const UHDM::BaseClass* node, int depth) {
    if (!node || depth > 8) return false;
    if (auto* op = node->Cast<UHDM::operation>()) {
        int32_t opType = op->VpiOpType();
        if (opType == vpiPosedgeOp || opType == vpiNegedgeOp) return true;
        auto* operands = op->Operands();
        if (operands) {
            for (auto* operand : *operands) {
                if (exprContainsEdge(operand, depth + 1)) return true;
            }
        }
    }
    return false;
}

bool DriverAnalyzer::eventControlIsEdgeTriggered(const UHDM::event_control* eventCtrl) {
    if (!eventCtrl) return false;
    return exprContainsEdge(eventCtrl->VpiCondition(), 0);
}

void DriverAnalyzer::resolveEdges() {
    size_t total = 0, viaPointer = 0, viaName = 0, unresolved = 0;
    // Identical records (same driven signal, driver and line) carry no
    // extra information; the same internal edge can now be collected
    // twice (defmodule analysis and first-instance analysis under the
    // name rewrite), and other paths already produced duplicates.
    std::set<std::tuple<uint64_t, uint64_t, uint32_t>> seen;
    for (const auto& edge : rawEdges_) {
        total++;
        uint64_t drivenGlobal = resolveObj(edge.drivenObj, edge.drivenName);
        if (drivenGlobal == 0) {
            VERBOSE_LOG("DEBUG: unresolved driven name: " << edge.drivenName << "\n");
            unresolved++; continue;
        }
        
        uint64_t driverGlobal = resolveObj(edge.driverObj, edge.driverName);
        if (driverGlobal != 0) {
            if (uhdmToTempId_.count(edge.driverObj)) viaPointer++;
            else viaName++;
        }
        
        SignalInstInfo* inst = builder_.getGlobalSignalInst(drivenGlobal);
        if (!inst) continue;
        
        DriverLocation loc;
        loc.driverSignalGlobalId = driverGlobal;  // 0 == constant/unknown driver
        loc.line = edge.line;
        loc.kind = edge.kind;
        loc.edgeTriggered = edge.edgeTriggered;
        // Port-connection edges (both output-port Case A and input-port Case B):
        // the connection line is either in the wrong file (Case A) or only the
        // imprecise instance-header line (Case B). Rewrite it to the driver
        // signal's own declaration line, which is precise and always lives in
        // the driver's defModule file -> the (drvFid, line) pair the viewer
        // derives from driverSignalGlobalId is then always self-consistent.
        if (edge.useDriverDeclLine && driverGlobal != 0) {
            const SignalInfo* drvSig = builder_.findSignalById(driverGlobal);
            if (drvSig && drvSig->declaration.line != 0) {
                loc.line = drvSig->declaration.line;
            }
        }
        if (!seen.insert({drivenGlobal, loc.driverSignalGlobalId, loc.line}).second) {
            continue;
        }
        inst->driverLocations.push_back(loc);
    }
    VERBOSE_LOG("[DriverAnalyzer] resolved " << total << " edges: viaPointer=" << viaPointer
              << " viaName=" << viaName << " unresolvedDriven=" << unresolved << "\n");
    rawEdges_.clear();
}

void DriverAnalyzer::clear() {
    currentModuleSignalMap_.clear();
    uhdmToTempId_.clear();
    rawEdges_.clear();
    genScopeAnalyzed_.clear();
    rewriteFrom_.clear();
    rewriteTo_.clear();
}

KdbSourceLocation DriverAnalyzer::extractLocation(const UHDM::BaseClass* obj) {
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

}
}
