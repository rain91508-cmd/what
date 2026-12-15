declare module 'zstd-codec' {
  export class ZSTDDecoder {
    init(): Promise<void>;
    decode(compressedData: Uint8Array, originalSize: number): Uint8Array;
  }

  // Real API of zstd-codec@0.1.5 (CJS): ZstdCodec.run(cb) yields
  // {Simple, Streaming, ...}; Streaming.compressChunks is the KDB
  // encoder path (level 19 OOMs the binding's wasm heap; use <= 3).
  export interface ZstdStreaming {
    compressChunks(
      chunks: Uint8Array[],
      sizeHint?: number,
      compressionLevel?: number,
    ): Uint8Array | null;
    compress(content: Uint8Array, compressionLevel?: number): Uint8Array | null;
    decompress(content: Uint8Array, sizeHint?: number): Uint8Array | null;
  }
  export interface ZstdApi {
    Streaming: new () => ZstdStreaming;
    Simple: new () => {
      compress(content: Uint8Array, compressionLevel?: number): Uint8Array | null;
      decompress(content: Uint8Array): Uint8Array | null;
    };
  }
  export const ZstdCodec: {
    run: (callback: (zstd: ZstdApi) => void) => void;
  };
}
