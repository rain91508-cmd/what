declare namespace wasm_bindgen {
    /* tslint:disable */
    /* eslint-disable */

    /**
     * Cache/source statistics as JSON (diagnostics + regression
     * checks): {"pages": n, "bytes": n, "sources": n}.
     */
    export function core_stats(): string;

    /**
     * Handle one /api/wave/* request exactly as the server would.
     * Returns a JS object: { status, headers: [[k, v], ...], body:
     * Uint8Array }. If the pass hit an uncached page, returns
     * { status: 0, need: { wave, offset }, headers: [], body: empty }
     * instead — the host fetches a window starting at `offset`,
     * calls supply_range, and re-invokes with the same arguments.
     */
    export function handle_request(method: string, url: string, range: string | null | undefined, body: Uint8Array | number[]): Promise<any>;

    /**
     * Register a wave by name and file length (the service worker
     * calls this once it knows the wave's byte source — an OPFS file
     * or a local Blob; both report their size without being read).
     */
    export function register_wave(name: string, len: number): void;

    /**
     * Supply bytes the host fetched for a wave after a page miss:
     * `bytes` covers [offset, offset + bytes.len()) of the file.
     */
    export function supply_range(name: string, offset: number, bytes: Uint8Array | number[]): void;

}
declare type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

declare interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly core_stats: () => [number, number];
    readonly handle_request: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number) => any;
    readonly register_wave: (a: number, b: number, c: number) => void;
    readonly supply_range: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly wasm_bindgen_5250fd6ed7aeca90___convert__closures_____invoke___js_sys_8474032e6bed6b4a___Function_fn_wasm_bindgen_5250fd6ed7aeca90___JsValue_____wasm_bindgen_5250fd6ed7aeca90___sys__Undefined___js_sys_8474032e6bed6b4a___Function_fn_wasm_bindgen_5250fd6ed7aeca90___JsValue_____wasm_bindgen_5250fd6ed7aeca90___sys__Undefined_______true_: (a: number, b: number, c: any, d: any) => void;
    readonly wasm_bindgen_5250fd6ed7aeca90___convert__closures_____invoke___wasm_bindgen_5250fd6ed7aeca90___JsValue__core_6a51abefd5362b2___result__Result_____wasm_bindgen_5250fd6ed7aeca90___JsError___true_: (a: number, b: number, c: any) => [number, number];
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_destroy_closure: (a: number, b: number) => void;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __externref_table_dealloc: (a: number) => void;
    readonly __wbindgen_start: () => void;
}

declare type SyncInitInput = BufferSource | WebAssembly.Module;

declare namespace wasm_bindgen {
    /**
     * Instantiates the given `module`, which can either be bytes or
     * a precompiled `WebAssembly.Module`.
     *
     * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
     *
     * @returns {InitOutput}
     */
    export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;
}

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
declare function wasm_bindgen (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
