/* zlib.h for fstcpp: real deflate via vendored miniz 3.0.2
   (deps/miniz*.{c,h}, MIT/public-domain, see THIRD-PARTY-NOTICES).
   Only the compression subset is compiled: no inflate, no ZIP
   archive APIs, no stdio. miniz.h maps compress2/compressBound
   and the Bytef/uLong types onto its mz_* API. */
#ifndef WHAT_ZLIB_H
#define WHAT_ZLIB_H
#define MINIZ_NO_ARCHIVE_APIS
#define MINIZ_NO_INFLATE_APIS
#define MINIZ_NO_STDIO
#include "miniz.h"
#endif
