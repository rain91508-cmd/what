// SharedArrayBuffer protocol for the env.smt_eval guest bridge
// (docs/z3.md): a wasirun guest calls the synchronous host import
// env.smt_eval(ptr, len, outPtr, outCap) -> len; the guest worker
// (verilatorWorker runSim) copies the request into this SAB,
// notifies, and blocks in Atomics.wait; the page-side mediator
// (z3Command.createSmtBridge) wakes via Atomics.waitAsync, runs
// the request on the async z3 worker session, copies the response
// back, and notifies. One request in flight per guest.
//
// Layout: Int32 control at offset 0 — [0] state, [1] payload
// length in bytes; payload bytes at SMT_BRIDGE_HEADER_BYTES.
// States: 0 idle, 1 request ready, 2 response ready, 3 host
// error (payload is the message), 9 closed (mediator gone).

export const SMT_BRIDGE_BYTES = 1024 * 1024;
export const SMT_BRIDGE_HEADER_BYTES = 64;
export const SMT_BRIDGE_MAX_PAYLOAD =
  SMT_BRIDGE_BYTES - SMT_BRIDGE_HEADER_BYTES;

export const SMT_STATE_IDLE = 0;
export const SMT_STATE_REQUEST = 1;
export const SMT_STATE_RESPONSE = 2;
export const SMT_STATE_ERROR = 3;
export const SMT_STATE_CLOSED = 9;

export function smtBridgeControl(sab: SharedArrayBuffer): Int32Array {
  return new Int32Array(sab, 0, 2);
}

export function smtBridgePayload(sab: SharedArrayBuffer): Uint8Array {
  return new Uint8Array(sab, SMT_BRIDGE_HEADER_BYTES, SMT_BRIDGE_MAX_PAYLOAD);
}
