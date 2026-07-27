#include "bit_width_extractor.h"

#include <uhdm/uhdm.h>
#include <uhdm/ExprEval.h>

namespace hwda {
namespace interpreter {

// Helper function to evaluate expression with context
static uint64_t evalExprWithContext(UHDM::expr* expr, UHDM::BaseClass* inst, UHDM::BaseClass* pexpr) {
    if (!expr) return 0;
    
    UHDM::ExprEval eval;
    
    // Try to reduce expression to constant with context
    bool invalidValue = false;
    // Cast expr to any* (which is BaseClass*) for reduceExpr
    const UHDM::BaseClass* exprBase = expr;
    UHDM::expr* reduced = eval.reduceExpr(exprBase, invalidValue, inst, pexpr);
    
    // Use reduced expression if available, otherwise use original
    UHDM::expr* finalExpr = reduced ? reduced : expr;
    
    return eval.getValue(finalExpr);
}

void extractBitWidthFromUhdmObject(UHDM::BaseClass* uhdmObject, uint32_t& msb, 
                                   uint32_t& lsb, bool& isVector,
                                   UHDM::BaseClass* inst, UHDM::BaseClass* pexpr) {
    msb = 0;
    lsb = 0;
    isVector = false;
    
    if (!uhdmObject) return;
    
    // Try to cast to net or logic_var types that have Ranges()
    // UHDM::any is typedef of BaseClass, so we can use BaseClass directly
    UHDM::BaseClass* obj = uhdmObject;
    
    // Try port type - port has Typespec that contains range information
    if (auto* port = obj->Cast<UHDM::port>()) {
        // Port has Typespec that points to ref_typespec, which has Actual_typespec pointing to logic_typespec
        if (auto* ref_typespec = port->Typespec()) {
            // Get the actual typespec from ref_typespec
            if (auto* actual_typespec = ref_typespec->Actual_typespec()) {
                if (auto* logic_typespec = actual_typespec->Cast<UHDM::logic_typespec>()) {
                    auto ranges = logic_typespec->Ranges();
                    if (ranges && !ranges->empty()) {
                        auto* range = ranges->at(0);
                        if (range) {
                            UHDM::expr* leftExpr = range->Left_expr();
                            UHDM::expr* rightExpr = range->Right_expr();
                            if (leftExpr && rightExpr) {
                                // Use context-aware evaluation
                                uint64_t leftVal = evalExprWithContext(leftExpr, inst, pexpr);
                                uint64_t rightVal = evalExprWithContext(rightExpr, inst, pexpr);
                                msb = static_cast<uint32_t>(leftVal);
                                lsb = static_cast<uint32_t>(rightVal);
                                isVector = true;
                                return;
                            }
                        }
                    }
                }
            }
        }
        
        // If port doesn't have range, try to get from low_conn or high_conn
        UHDM::BaseClass* conn = port->Low_conn();
        if (!conn) {
            conn = port->High_conn();
        }
        if (conn) {
            extractBitWidthFromUhdmObject(conn, msb, lsb, isVector, inst, pexpr);
            return;
        }
        return;
    }
    
    // Try logic_typespec (e.g. a struct member's element type) for bit width
    if (auto* logic_ts = obj->Cast<UHDM::logic_typespec>()) {
        auto ranges = logic_ts->Ranges();
        if (ranges && !ranges->empty()) {
            auto* range = ranges->at(0);
            if (range) {
                UHDM::expr* leftExpr = range->Left_expr();
                UHDM::expr* rightExpr = range->Right_expr();
                if (leftExpr && rightExpr) {
                    uint64_t leftVal = evalExprWithContext(leftExpr, inst, pexpr);
                    uint64_t rightVal = evalExprWithContext(rightExpr, inst, pexpr);
                    msb = static_cast<uint32_t>(leftVal);
                    lsb = static_cast<uint32_t>(rightVal);
                    isVector = true;
                    return;
                }
            }
        }
    }

    // Try logic_net which has Left_expr and Right_expr for bit width
    if (auto* logic_net = obj->Cast<UHDM::logic_net>()) {
        // First try to get from Ranges()
        auto ranges = logic_net->Ranges();
        if (ranges && !ranges->empty()) {
            auto* range = ranges->at(0);
            if (range) {
                UHDM::expr* leftExpr = range->Left_expr();
                UHDM::expr* rightExpr = range->Right_expr();
                if (leftExpr && rightExpr) {
                    uint64_t leftVal = evalExprWithContext(leftExpr, inst, pexpr);
                    uint64_t rightVal = evalExprWithContext(rightExpr, inst, pexpr);
                    msb = static_cast<uint32_t>(leftVal);
                    lsb = static_cast<uint32_t>(rightVal);
                    isVector = true;
                    return;
                }
            }
        }
        
        // Try Left_expr/Right_expr directly
        UHDM::expr* leftExpr = logic_net->Left_expr();
        UHDM::expr* rightExpr = logic_net->Right_expr();
        
        if (leftExpr && rightExpr) {
            uint64_t leftVal = evalExprWithContext(leftExpr, inst, pexpr);
            uint64_t rightVal = evalExprWithContext(rightExpr, inst, pexpr);
            
            msb = static_cast<uint32_t>(leftVal);
            lsb = static_cast<uint32_t>(rightVal);
            isVector = true;
            return;
        }
        
        // Try to get from Typespec
        if (auto* typespec = logic_net->Typespec()) {
            if (auto* actual_typespec = typespec->Actual_typespec()) {
                if (auto* logic_typespec = actual_typespec->Cast<UHDM::logic_typespec>()) {
                    auto ranges = logic_typespec->Ranges();
                    if (ranges && !ranges->empty()) {
                        auto* range = ranges->at(0);
                        if (range) {
                            UHDM::expr* leftExpr = range->Left_expr();
                            UHDM::expr* rightExpr = range->Right_expr();
                            if (leftExpr && rightExpr) {
                                uint64_t leftVal = evalExprWithContext(leftExpr, inst, pexpr);
                                uint64_t rightVal = evalExprWithContext(rightExpr, inst, pexpr);
                                msb = static_cast<uint32_t>(leftVal);
                                lsb = static_cast<uint32_t>(rightVal);
                                isVector = true;
                                return;
                            }
                        }
                    }
                }
            }
        }
        
        // Try VpiSize as fallback
        int32_t size = logic_net->VpiSize();
        if (size > 1) {
            msb = size - 1;
            lsb = 0;
            isVector = true;
            return;
        }
        
        return;
    } else if (auto* logic_var = obj->Cast<UHDM::logic_var>()) {
        // Try Ranges
        auto ranges = logic_var->Ranges();
        if (ranges && !ranges->empty()) {
            auto* range = ranges->at(0);
            if (range) {
                UHDM::expr* leftExpr = range->Left_expr();
                UHDM::expr* rightExpr = range->Right_expr();
                if (leftExpr && rightExpr) {
                    uint64_t leftVal = evalExprWithContext(leftExpr, inst, pexpr);
                    uint64_t rightVal = evalExprWithContext(rightExpr, inst, pexpr);
                    msb = static_cast<uint32_t>(leftVal);
                    lsb = static_cast<uint32_t>(rightVal);
                    isVector = true;
                    return;
                }
            }
        }
        
        // Try Typespec
        if (auto* typespec = logic_var->Typespec()) {
            if (auto* actual_typespec = typespec->Actual_typespec()) {
                if (auto* logic_typespec = actual_typespec->Cast<UHDM::logic_typespec>()) {
                    auto ranges = logic_typespec->Ranges();
                    if (ranges && !ranges->empty()) {
                        auto* range = ranges->at(0);
                        if (range) {
                            UHDM::expr* leftExpr = range->Left_expr();
                            UHDM::expr* rightExpr = range->Right_expr();
                            if (leftExpr && rightExpr) {
                                uint64_t leftVal = evalExprWithContext(leftExpr, inst, pexpr);
                                uint64_t rightVal = evalExprWithContext(rightExpr, inst, pexpr);
                                msb = static_cast<uint32_t>(leftVal);
                                lsb = static_cast<uint32_t>(rightVal);
                                isVector = true;
                                return;
                            }
                        }
                    }
                }
            }
        }
        
        // Try VpiSize as fallback
        int32_t varSize = logic_var->VpiSize();
        if (varSize > 1) {
            msb = varSize - 1;
            lsb = 0;
            isVector = true;
            return;
        }
    } else if (auto* ref_obj = obj->Cast<UHDM::ref_obj>()) {
        // For ref_obj, try to get ranges from the actual object
        if (auto* actual = ref_obj->Actual_group()) {
            if (auto* actualBase = actual->Cast<UHDM::BaseClass>()) {
                extractBitWidthFromUhdmObject(actualBase, msb, lsb, isVector, inst, pexpr);
            }
            return;
        }
    }
}

// Backward-compatible overload without context
void extractBitWidthFromUhdmObject(UHDM::BaseClass* uhdmObject, uint32_t& msb, 
                                   uint32_t& lsb, bool& isVector) {
    extractBitWidthFromUhdmObject(uhdmObject, msb, lsb, isVector, nullptr, nullptr);
}

void extractBitWidthFromUhdmObject(UHDM::base* uhdmObject, uint32_t& msb, 
                                   uint32_t& lsb, bool& isVector) {
    msb = 0;
    lsb = 0;
    isVector = false;
    
    if (!uhdmObject) return;
    
    // UHDM::base is just a forward declaration, we need to work with what we have
    // In practice, this function might not be used if the caller passes BaseClass*
    // For now, just return default values
}

uint32_t computeFlattenedBitWidth(UHDM::BaseClass* uhdmObject, UHDM::BaseClass* inst) {
    if (!uhdmObject) return 0;

    // Product of all dimension sizes in a range vector (|left-right|+1 each).
    auto rangeProduct = [&](UHDM::VectorOfrange* ranges) -> uint64_t {
        uint64_t prod = 1;
        if (ranges) {
            for (auto* r : *ranges) {
                if (!r) continue;
                UHDM::expr* l = r->Left_expr();
                UHDM::expr* rr = r->Right_expr();
                if (!l || !rr) continue;
                uint64_t lv = evalExprWithContext(l, inst, nullptr);
                uint64_t rv = evalExprWithContext(rr, inst, nullptr);
                uint64_t dim = (lv >= rv ? lv - rv : rv - lv) + 1;
                prod *= dim;
            }
        }
        return prod;
    };

    // Packed/unpacked arrays of a user type: ExprEval::size() tends to return
    // only the element (or a single dimension) here, so compute the true
    // flattened width = product(dimensions) * element flattened width.
    if (auto* pa = uhdmObject->Cast<UHDM::packed_array_typespec>()) {
        uint64_t dims = rangeProduct(pa->Ranges());
        // A single packed dimension may live in Left_expr/Right_expr rather than
        // Ranges() (e.g. `bht_prediction_t [N-1:0] sig;`).
        if (dims <= 1) {
            UHDM::expr* l = pa->Left_expr();
            UHDM::expr* r = pa->Right_expr();
            if (l && r) {
                uint64_t lv = evalExprWithContext(l, inst, nullptr);
                uint64_t rv = evalExprWithContext(r, inst, nullptr);
                dims = (lv >= rv ? lv - rv : rv - lv) + 1;
            }
        }
        uint32_t elem = 0;
        if (auto* er = pa->Elem_typespec()) {
            if (auto* et = er->Actual_typespec()) elem = computeFlattenedBitWidth(et, inst);
        }
        if (elem == 0) elem = 1;
        return static_cast<uint32_t>(dims * elem);
    }
    if (auto* ua = uhdmObject->Cast<UHDM::array_typespec>()) {
        uint64_t dims = rangeProduct(ua->Ranges());
        uint32_t elem = 0;
        if (auto* er = ua->Elem_typespec()) {
            if (auto* et = er->Actual_typespec()) elem = computeFlattenedBitWidth(et, inst);
        }
        if (elem == 0) elem = 1;
        return static_cast<uint32_t>(dims * elem);
    }

    // Non-array typespec/var/net: ExprEval handles struct/union/enum/logic.
    UHDM::ExprEval eval(/*muteError=*/true);
    bool invalidValue = false;
    // full=true => account for ALL packed dimensions.
    uint64_t sz = eval.size(uhdmObject, invalidValue, inst, /*pexpr=*/nullptr,
                            /*full=*/true, /*muteError=*/true);
    if (invalidValue) return 0;
    return static_cast<uint32_t>(sz);
}

uint64_t evalUhdmExpr(const UHDM::BaseClass* expr, UHDM::BaseClass* inst) {
    if (!expr) return 0;
    // evalExprWithContext expects an UHDM::expr*; both BaseClass* and expr*
    // share the same layout for UHDM objects, so the cast is safe.
    return evalExprWithContext(
        reinterpret_cast<UHDM::expr*>(const_cast<UHDM::BaseClass*>(expr)), inst, nullptr);
}

}
}
