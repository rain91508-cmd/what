/* Minimal lz4.h shim: only what fstcpp_writer.cpp uses.
   Implementation emits literal-only LZ4 blocks: valid, uncompressed. */
#ifndef SHIM_LZ4_H
#define SHIM_LZ4_H
#ifdef __cplusplus
extern "C" {
#endif
int LZ4_compressBound(int inputSize);
int LZ4_compress_default(const char* src, char* dst, int srcSize, int dstCapacity);
#ifdef __cplusplus
}
#endif
#endif
