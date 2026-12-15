/* Minimal zlib.h shim: only what fstcpp_writer.cpp uses.
   Implementation in compress_shim.cpp emits stored (uncompressed)
   deflate blocks: valid zlib streams, no actual compression. */
#ifndef SHIM_ZLIB_H
#define SHIM_ZLIB_H
#ifdef __cplusplus
extern "C" {
#endif
typedef unsigned char Bytef;
typedef unsigned long uLong;
typedef unsigned long uLongf;
#define Z_OK 0
uLong compressBound(uLong sourceLen);
int compress2(Bytef* dest, uLongf* destLen, const Bytef* source, uLong sourceLen, int level);
#ifdef __cplusplus
}
#endif
#endif
