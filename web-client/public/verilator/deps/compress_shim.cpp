// Real FST compression for fstcpp: vendored LZ4 1.10.0 (deps/lz4.c,
// BSD-2-Clause) and miniz 3.0.2 deflate (deps/miniz.c +
// deps/miniz_tdef.c, MIT/public-domain). Provides the 4 symbols
// fstcpp needs: LZ4_compressBound, LZ4_compress_default,
// compressBound, compress2 (the latter two via miniz's zlib-name
// mapping in deps/zlib.h). Single TU by inclusion so unity and
// per-TU compile paths and the example Makefile keep one filename;
// the .c sources are listed in runtimeIncludedCpps for seeding.
// One vendored patch: miniz_tdef.c s_tdefl_num_probes definition
// moved to its forward declaration so the file compiles as C++.
#include "zlib.h"
#include "lz4.h"
#include "lz4.c"
#include "miniz.c"
#include "miniz_tdef.c"
