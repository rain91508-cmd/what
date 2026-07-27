#ifndef HWDA_INTERPRETER_BIT_WIDTH_EXTRACTOR_H
#define HWDA_INTERPRETER_BIT_WIDTH_EXTRACTOR_H

#include <cstdint>

namespace UHDM {
    class BaseClass;
    class base;
    // Note: UHDM::any is typedef of BaseClass, not a separate class
}

namespace hwda {
namespace interpreter {

// Extract bit width (msb, lsb) from UHDM objects with context
// inst: instance context for parameter resolution (UHDM::any* which is actually BaseClass*)
// pexpr: parent expression context (UHDM::any* which is actually BaseClass*)
void extractBitWidthFromUhdmObject(UHDM::BaseClass* uhdmObject, uint32_t& msb, 
                                   uint32_t& lsb, bool& isVector,
                                   UHDM::BaseClass* inst, UHDM::BaseClass* pexpr);

// Backward-compatible version without context
void extractBitWidthFromUhdmObject(UHDM::BaseClass* uhdmObject, uint32_t& msb, 
                                   uint32_t& lsb, bool& isVector);

// Overload for UHDM::base type (used in surelog_interpreter)
void extractBitWidthFromUhdmObject(UHDM::base* uhdmObject, uint32_t& msb, 
                                   uint32_t& lsb, bool& isVector);

// Compute the total FLATTENED bit width (in bits) of a UHDM object
// (typespec / var / net) using UHDM's ExprEval. Unlike the range-only
// extractors above, this accounts for packed arrays, structs, unions and enum
// base types — i.e. exactly how a signal is flattened into a single
// [width-1:0] vector in the FST/waveform. `inst` supplies parameter context
// (e.g. the enclosing module_inst) so parameterized dimensions resolve.
// Returns 0 when the size cannot be determined.
uint32_t computeFlattenedBitWidth(UHDM::BaseClass* uhdmObject, UHDM::BaseClass* inst);

// Evaluate a constant UHDM expression (e.g. an array range bound such as
// `N-1` or `NR_ENTRIES`) in the context of `inst` (the enclosing
// module_inst) so parameterized dimensions resolve. Returns 0 when the
// expression cannot be evaluated.
uint64_t evalUhdmExpr(const UHDM::BaseClass* expr, UHDM::BaseClass* inst);

}
}

#endif
