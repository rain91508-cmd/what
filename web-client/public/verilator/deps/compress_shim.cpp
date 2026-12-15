// Stored/literal-only compression shim for fstcpp (spike proof).
// Produces valid zlib and LZ4-block streams without compressing.
// Phase 1 should vendor real zlib/miniz + lz4 instead; this exists to
// prove the FST write path and measure the dependency surface (4 symbols).
#include "zlib.h"
#include "lz4.h"
#include <cstdint>
#include <cstring>

extern "C" uLong compressBound(uLong sourceLen) {
    return sourceLen + (sourceLen / 65535 + 1) * 5 + 6;
}

extern "C" int compress2(Bytef* dest, uLongf* destLen, const Bytef* source,
                         uLong sourceLen, int /*level*/) {
    const uLong bound = compressBound(sourceLen);
    if (*destLen < bound) return -5;  // Z_BUF_ERROR
    Bytef* p = dest;
    *p++ = 0x78; *p++ = 0x01;  // zlib header, fastest/no compression
    uLong remaining = sourceLen;
    const Bytef* s = source;
    do {
        const uint32_t chunk = remaining > 65535 ? 65535 : (uint32_t)remaining;
        *p++ = (remaining <= 65535) ? 0x01 : 0x00;  // BFINAL, BTYPE=00 (stored, byte-aligned)
        *p++ = chunk & 0xff; *p++ = (chunk >> 8) & 0xff;
        const uint32_t nlen = (~chunk) & 0xffff;
        *p++ = nlen & 0xff; *p++ = (nlen >> 8) & 0xff;
        std::memcpy(p, s, chunk); p += chunk; s += chunk; remaining -= chunk;
    } while (remaining > 0);
    uint32_t a = 1, b = 0;  // adler32
    for (uLong i = 0; i < sourceLen; i++) { a = (a + source[i]) % 65521; b = (b + a) % 65521; }
    const uint32_t adler = (b << 16) | a;
    *p++ = (adler >> 24) & 0xff; *p++ = (adler >> 16) & 0xff;
    *p++ = (adler >> 8) & 0xff; *p++ = adler & 0xff;
    *destLen = (uLongf)(p - dest);
    return Z_OK;
}

extern "C" int LZ4_compressBound(int inputSize) {
    return inputSize + inputSize / 255 + 16;
}

extern "C" int LZ4_compress_default(const char* src, char* dst, int srcSize, int dstCapacity) {
    if (dstCapacity < LZ4_compressBound(srcSize)) return 0;
    char* p = dst;
    if (srcSize < 15) {
        *p++ = (char)(srcSize << 4);
    } else {
        *p++ = (char)(15 << 4);
        int rem = srcSize - 15;
        while (rem >= 255) { *p++ = (char)255; rem -= 255; }
        *p++ = (char)rem;
    }
    std::memcpy(p, src, srcSize); p += srcSize;
    // Literal-only final sequence: input ends here, no match offset.
    return (int)(p - dst);
}
