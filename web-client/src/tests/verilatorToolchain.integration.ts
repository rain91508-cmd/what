// Browser integration tests for the Verilator toolchain backend (phase 1).
// Run via tests/verilatorToolchain.integration.html against the dev server.
// Query params:
//   ?tc=<base>       toolchain package base override (node_modules/ layout),
//                    for local E2E where the CDN is unreachable
//   ?runtime=<base>  vendored runtime base override (default /verilator/)
import {
  compileVerilator,
  computeModelCacheKey,
  runVerilatorSim,
  VerilatorCompileError,
} from '../modules/sim/verilatorToolchain';
import { clearModelCache, getCachedModel } from '../modules/sim/modelCache';

const output = document.querySelector<HTMLElement>('#results')!;
const cases: string[] = [];
const params = new URLSearchParams(location.search);
const toolchainBase = params.get('tc') ?? undefined;
const runtimeBase = params.get('runtime') ?? undefined;

function line(text: string): void {
  output.textContent += `${text}\n`;
}

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

const encoder = new TextEncoder();

const TOP_SV = `
// Tier B wrapper: contract ports clk/rst in, uart_valid/uart_data/done out.
module what_test_top(
  input  logic       clk,
  input  logic       rst,
  output logic       uart_valid,
  output logic [7:0] uart_data,
  output logic       done
);
  logic [3:0] count;
  always_ff @(posedge clk) begin
    if (rst) begin
      count <= 4'd0;
      uart_valid <= 1'b0;
      uart_data <= 8'd0;
      done <= 1'b0;
    end else begin
      count <= count + 4'd1;
      uart_valid <= 1'b0;
      done <= 1'b0;
      if (count == 4'd2) begin
        uart_valid <= 1'b1;
        uart_data <= "H";
      end else if (count == 4'd3) begin
        uart_valid <= 1'b1;
        uart_data <= "i";
      end else if (count == 4'd5) begin
        done <= 1'b1;
      end
    end
  end
endmodule
`;

const BAD_SV = `
module bad_top(
  input  logic       clk,
  input  logic       rst,
  output logic       uart_valid,
  output logic [7:0] uart_data,
  output logic       done
);
  assign uart_valid = 1'b0;
  assign uart_data = ;
  assign done = rst;
endmodule
`;

const compileOpts = {
  top: 'what_test_top',
  timeoutCycles: 1000,
  resetCycles: 4,
  toolchainBase,
  runtimeBase,
};

async function run(): Promise<void> {
  await clearModelCache();

  // Diagnostics: a syntax error surfaces as file:line, not a bare failure.
  let diagnosticError: unknown = null;
  try {
    await compileVerilator(
      { 'bad.sv': encoder.encode(BAD_SV) },
      { ...compileOpts, top: 'bad_top' },
    );
  } catch (error) {
    diagnosticError = error;
  }
  assert(
    diagnosticError instanceof VerilatorCompileError,
    `bad design did not raise VerilatorCompileError: ${String(diagnosticError)}`,
  );
  const located = diagnosticError.diagnostics.find(
    (d) => d.severity === 'error' && d.file === 'bad.sv' && (d.line ?? 0) >= 1,
  );
  assert(
    located,
    `no file:line diagnostic for bad.sv: ${JSON.stringify(diagnosticError.diagnostics)}`,
  );
  cases.push(
    `PASS diagnostics error case reports ${located.file}:${located.line} (${located.message})`,
  );

  // Compile + run the Tier B counter design.
  const files = { 'what_test_top.sv': encoder.encode(TOP_SV) };
  const progressStages: string[] = [];
  const first = await compileVerilator(files, compileOpts, {
    onProgress: (p) => {
      if (progressStages[progressStages.length - 1] !== p.stage) progressStages.push(p.stage);
    },
    onLog: (_stream, text) => line(text.trimEnd()),
  });
  assert(!first.cacheHit, 'first compile after cache clear reported a cache hit');
  assert(first.wasm.byteLength > 0, 'first compile produced empty sim.wasm');
  assert(
    progressStages.includes('verilate') && progressStages.includes('compile'),
    `progress stages missing verilate/compile: ${progressStages.join(',')}`,
  );
  const runResult = await runVerilatorSim(first.wasm);
  assert(runResult.code === 0, `sim exited ${runResult.code}: ${runResult.output} ${runResult.stderr}`);
  assert(runResult.output.includes('Hi'), `UART output missing "Hi": ${JSON.stringify(runResult.output)}`);
  assert(runResult.done && !runResult.timeout, `harness did not report WHAT_DONE: ${runResult.output}`);
  assert((runResult.cycles ?? 0) > 0, 'harness reported no cycle count');
  cases.push(
    `PASS compile+run Tier B design: output ${JSON.stringify(runResult.output.trim())} ` +
      `wasm=${first.wasm.byteLength}B verilate=${Math.round(first.timings.verilateMs ?? 0)}ms ` +
      `compile=${Math.round(first.timings.compileMs ?? 0)}ms`,
  );

  // Second compile of the identical design is an OPFS cache hit.
  const second = await compileVerilator(files, compileOpts);
  assert(second.cacheHit, 'second compile of identical design was not a cache hit');
  assert(second.key === first.key, 'cache key changed between identical compiles');
  assert(
    second.wasm.byteLength === first.wasm.byteLength,
    'cached wasm size differs from compiled wasm',
  );
  const cachedRun = await runVerilatorSim(second.wasm);
  assert(cachedRun.output.includes('Hi') && cachedRun.done, 'cached model did not run correctly');
  cases.push(`PASS second compile is a cache hit (key ${second.key.slice(0, 12)}…) and runs`);

  // Trace (grill G3) via the per-TU pool path (unity threshold forced to 0):
  // run must produce wave.fst through the WASI preopen.
  const traced = await compileVerilator(files, {
    ...compileOpts,
    trace: true,
    traceDepth: 2,
    unityThresholdBytes: 0,
  });
  assert(!traced.cacheHit, 'trace compile reported a cache hit on first trace build');
  const tracedRun = await runVerilatorSim(traced.wasm);
  assert(
    tracedRun.done && tracedRun.output.includes('Hi'),
    `trace run failed: code=${tracedRun.code} error=${tracedRun.error ?? ''} ` +
      `output=${JSON.stringify(tracedRun.output)} stderr=${JSON.stringify(tracedRun.stderr)} ` +
      `files=${Object.entries(tracedRun.files).map(([p, b]) => `${p}:${b.byteLength}`).join(',')}`,
  );
  const wave = tracedRun.files['wave.fst'];
  assert(wave && wave.byteLength > 100, `wave.fst missing or tiny: ${wave?.byteLength ?? 'absent'}`);
  cases.push(
    `PASS trace compile (per-TU pool) + run produces wave.fst (${wave.byteLength}B)`,
  );

  // Cancel during compile: abort rejects, and no partial cache entry remains.
  const cancelFiles = {
    'what_test_top.sv': encoder.encode(`${TOP_SV}\n// cancel variant ${Date.now()}\n`),
  };
  const cancelKey = await computeModelCacheKey(cancelFiles, compileOpts);
  const controller = new AbortController();
  let cancelError: unknown = null;
  try {
    await compileVerilator(
      cancelFiles,
      compileOpts,
      {
        onProgress: (p) => {
          if (p.stage === 'compile') controller.abort();
        },
      },
      controller.signal,
    );
  } catch (error) {
    cancelError = error;
  }
  assert(
    cancelError instanceof DOMException && cancelError.name === 'AbortError',
    `cancel during compile did not reject with AbortError: ${String(cancelError)}`,
  );
  assert(
    (await getCachedModel(cancelKey)) === null,
    'cancelled compile left a partial cache entry',
  );
  cases.push('PASS cancel during compile aborts and leaves no partial cache entry');

  line(cases.join('\n'));
  document.body.dataset.status = 'passed';
  (window as any).__verilatorTest = { done: true, passed: true, cases };
}

void run().catch((error) => {
  line(cases.join('\n'));
  line(`FAIL ${error instanceof Error ? error.stack || error.message : String(error)}`);
  document.body.dataset.status = 'failed';
  (window as any).__verilatorTest = {
    done: true,
    passed: false,
    cases,
    error: String(error),
  };
});
