// Browser integration tests for the Verilator simulate flow (phase 2):
// projectService compile()/simulate() with backend=verilator, Tier A
// templates, firmware seeding, waveform registration event, cache hit,
// cancel. Fixtures are fetched from ?fixture=<base> (picorv32/, cva6/)
// and the toolchain from ?tc=<base> (local mirror; CDN in production).
import * as store from '../modules/sim/projectStore';
import * as projectService from '../modules/sim/projectService';
import { clearModelCache } from '../modules/sim/modelCache';
import { kdbManager } from '../modules/knowledge/kdbManager';
import { convertVerilatorJsonToKdb } from '../modules/sim/verilatorKdb';
import { indexedDBManager } from '../core/storage/indexedDB';

const output = document.querySelector<HTMLElement>('#results')!;
const cases: string[] = [];
const params = new URLSearchParams(location.search);
const fixtureBase = (params.get('fixture') ?? '/fixture/').replace(/\/?$/, '/');
const toolchainBase = params.get('tc') ?? undefined;
if (toolchainBase) localStorage.setItem('what:toolchainBase', toolchainBase);

function line(text: string): void {
  output.textContent += `${text}\n`;
}
function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}
async function fetchText(path: string): Promise<string> {
  const r = await fetch(fixtureBase + path);
  assert(r.ok, `fixture fetch ${path}: ${r.status}`);
  return r.text();
}
async function fetchBytes(path: string): Promise<Uint8Array> {
  const r = await fetch(fixtureBase + path);
  assert(r.ok, `fixture fetch ${path}: ${r.status}`);
  return new Uint8Array(await r.arrayBuffer());
}

let waveEvents: Array<{ fstName: string; bytes: number }> = [];
let kdbEvents: Array<{ bytes: number; magic: string }> = [];
projectService.onEvent((e) => {
  if (e.type === 'waveReady') waveEvents.push({ fstName: e.fstName, bytes: e.fst.byteLength });
  if (e.type === 'kdbReady') {
    kdbEvents.push({
      bytes: e.kdb.byteLength,
      magic: new TextDecoder().decode(e.kdb.subarray(0, 4)),
    });
  }
});

async function assertViewerOpens(
  projName: string,
  kdbBytes: Uint8Array,
  expectedTop: string,
): Promise<{ modules: number; topSignals: number; sourcePaths: string[] }> {
  const ok = await kdbManager.loadKdbFromLocalFile(
    new File([kdbBytes as BlobPart], `local-${projName}.kdb`),
    undefined,
    { projectOriginated: true },
  );
  assert(ok && kdbManager.isLoaded(), `viewer KDB load failed for ${projName}`);
  assert(
    kdbManager.getCurrentKdbId() === `local-${projName}.kdb`,
    `kdbId wrong: ${kdbManager.getCurrentKdbId()}`,
  );
  const tops = await kdbManager.getTopLevelModules();
  assert(
    tops.length === 1 && tops[0].name === expectedTop,
    `hierarchy top wrong: ${JSON.stringify(tops.map((t) => t.name))}`,
  );
  const signals = await kdbManager.getSignalDefs(tops[0].id);
  assert(signals.length > 0, 'top module has no signal defs in viewer');
  const infos = await kdbManager.getAllSourceFileInfo();
  return {
    modules: kdbManager.getAllModules().length,
    topSignals: signals.length,
    sourcePaths: infos.map((i: any) => i.path),
  };
}

async function makeProject(
  name: string,
  manifestPatch: Record<string, unknown>,
  srcFiles: Array<{ name: string; content: string }>,
  includeFiles: Array<{ dir: string; name: string; content: string }>,
  firmwareElf: Uint8Array,
): Promise<void> {
  await store.deleteProject(name).catch(() => undefined);
  await store.createProject(name, 'verilator phase2 integration');
  for (const f of srcFiles) {
    await store.writeProjectFile(name, store.srcRelPath(f.name), f.content);
  }
  for (const inc of includeFiles) {
    await store.writeProjectFile(name, store.includeRelPath(inc.dir, inc.name), inc.content);
  }
  await store.writeProjectBytes(name, 'build/hello.elf', firmwareElf);
  const manifest = await store.loadManifest(name);
  Object.assign(manifest, {
    backend: 'verilator',
    files: srcFiles.map((f) => f.name),
    includeFiles: includeFiles.map((x) => ({ dir: x.dir, name: x.name })),
    ...manifestPatch,
  });
  await store.saveManifest(name, manifest);
  await projectService.enterProject(name);
}

function logText(lines: Array<{ text: string }>): string {
  return lines.map((l) => l.text).join('\n');
}

async function run(): Promise<void> {
  await indexedDBManager.initialize();
  await clearModelCache();

  // --- picorv32 Tier A parity ---
  const picoSrc = await fetchText('picorv32/picorv32.v');
  const picoElf = await fetchBytes('picorv32/hello.elf');
  await makeProject(
    'verilator-picorv32-test',
    {
      top: 'soc',
      verilator: {
        trace: true, traceDepth: 1, timeoutCycles: 1000000, resetCycles: 10,
        template: 'picorv32', firmware: '', ramBase: 0, ramSize: 131072,
      },
    },
    [{ name: 'picorv32.v', content: picoSrc }],
    [],
    picoElf,
  );
  let t0 = performance.now();
  let r = await projectService.compile();
  const proj = projectService.getCurrent()!;
  assert(r.ok, `picorv32 compile failed: ${logText(proj.compileLog)}`);
  const compileSecs = ((performance.now() - t0) / 1000).toFixed(1);
  assert(
    kdbEvents.length === 1 && kdbEvents[0].magic === 'CWDK' && kdbEvents[0].bytes > 100,
    `kdbReady event wrong: ${JSON.stringify(kdbEvents)} log: ${logText(proj.compileLog)}`,
  );
  const picoKdb = await store.readArtifact(proj.name, 'design.kdb');
  assert(picoKdb && picoKdb.byteLength === kdbEvents[0].bytes, 'design.kdb artifact mismatch');
  assert(
    logText(proj.compileLog).includes('KDB generated'),
    `KDB generation log missing: ${logText(proj.compileLog)}`,
  );
  const picoViewer = await assertViewerOpens(proj.name, picoKdb, 'soc');
  assert(
    picoViewer.sourcePaths.includes('/src/picorv32.v'),
    `KDB source paths wrong: ${JSON.stringify(picoViewer.sourcePaths)}`,
  );
  cases.push(
    `PASS picorv32 KDB generated + viewer opens (kdb ${kdbEvents[0].bytes}B, ` +
      `modules ${picoViewer.modules}, top signals ${picoViewer.topSignals})`,
  );
  waveEvents = [];
  r = await projectService.simulate();
  assert(r.ok, `picorv32 simulate failed: ${logText(proj.simulateLog)}`);
  const simLog = logText(proj.simulateLog);
  assert(
    simLog.includes('Hello from PicoRV32! fib(12) = 144'),
    `picorv32 UART parity missing: ${simLog}`,
  );
  assert(/simulate ok \(verilator, \d+ cycles\)/.test(simLog), `done/cycles naming missing: ${simLog}`);
  assert(
    waveEvents.length === 1 && waveEvents[0].fstName === 'dump.fst' && waveEvents[0].bytes > 100,
    `waveReady event wrong: ${JSON.stringify(waveEvents)}`,
  );
  const dump = await store.readArtifact(proj.name, 'dump.fst');
  assert(dump && dump.byteLength === waveEvents[0].bytes, 'build/dump.fst artifact mismatch');
  cases.push(
    `PASS picorv32 Tier A compile+simulate parity (compile ${compileSecs}s, ` +
      `wave dump.fst ${waveEvents[0].bytes}B)`,
  );

  // --- cache hit rerun: touch a source comment-free (manifest hash same,
  // model cache key same) -> second compile is a model cache hit. ---
  kdbEvents = [];
  t0 = performance.now();
  r = await projectService.compile();
  assert(r.ok, `picorv32 recompile failed: ${logText(proj.compileLog)}`);
  assert(
    logText(proj.compileLog).includes('KDB cache hit') &&
      !logText(proj.compileLog).includes('KDB generated'),
    `cache-hit KDB regenerated or missing: ${logText(proj.compileLog)}`,
  );
  assert(kdbEvents.length === 1, `cache-hit kdbReady missing: ${JSON.stringify(kdbEvents)}`);
  assert(
    logText(proj.compileLog).includes('cache hit'),
    `second compile not a cache hit: ${logText(proj.compileLog)}`,
  );
  cases.push(
    `PASS cache hit rerun (${((performance.now() - t0) / 1000).toFixed(1)}s)`,
  );

  // --- cancel during compile ---
  await makeProject(
    'verilator-cancel-test',
    {
      top: 'soc',
      verilator: {
        trace: false, traceDepth: 1, timeoutCycles: 1000, resetCycles: 4,
        template: 'picorv32', firmware: '', ramBase: 0, ramSize: 131072,
      },
    },
    [{ name: 'picorv32.v', content: `${picoSrc}\n// cancel variant ${Date.now()}\n` }],
    [],
    picoElf,
  );
  const cancelProj = projectService.getCurrent()!;
  const compilePromise = projectService.compile();
  // Stop once compile is underway (toolchain/verilate stage).
  const stopTimer = setInterval(() => {
    if (cancelProj.compileLog.length > 2) {
      clearInterval(stopTimer);
      projectService.stopCurrent();
    }
  }, 100);
  r = await compilePromise;
  clearInterval(stopTimer);
  assert(!r.ok && r.error === 'stopped', `cancel did not stop compile: ${JSON.stringify(r)}`);
  assert(
    logText(cancelProj.compileLog).includes('compile stopped'),
    `cancel log missing: ${logText(cancelProj.compileLog)}`,
  );
  cases.push('PASS cancel during compile stops with named log line');

  // --- KDB failure modes are errors the compile path treats non-fatally ---
  let capThrew = false;
  try {
    await convertVerilatorJsonToKdb(
      new Uint8Array(65 * 1024 * 1024), new Uint8Array(2), 'soc', [],
      async () => new Uint8Array(0),
    );
  } catch (e) {
    capThrew = String(e).includes('cap');
  }
  assert(capThrew, 'oversize AST JSON not refused by cap');
  let brokenThrew = false;
  try {
    await convertVerilatorJsonToKdb(
      new TextEncoder().encode('{"type":'), new TextEncoder().encode('{"files":{}}'),
      'soc', [], async () => new Uint8Array(0),
    );
  } catch {
    brokenThrew = true;
  }
  assert(brokenThrew, 'broken AST JSON did not throw');
  cases.push('PASS KDB oversize cap refusal + broken JSON throw (non-fatal upstream)');

  // --- CVA6 Tier A source-compile boot (G1) ---
  const index = JSON.parse(await fetchText('cva6/index.json')) as {
    files: string[];
    headers: string[];
  };
  const srcFiles = await Promise.all(
    index.files.map(async (name) => ({
      name,
      content: await fetchText(`cva6/src/${name}`),
    })),
  );
  const includeFiles = await Promise.all(
    index.headers.map(async (name) => ({
      dir: 'headers',
      name,
      content: await fetchText(`cva6/headers/${name}`),
    })),
  );
  const cva6Elf = await fetchBytes('cva6/hello.elf');
  await makeProject(
    'verilator-cva6-test',
    {
      top: 'soc',
      defines: ['XSIM'],
      includeDirs: ['headers'],
      verilator: {
        trace: true, traceDepth: 1, timeoutCycles: 1000000, resetCycles: 10,
        template: 'cva6', firmware: '', ramBase: 0x80000000, ramSize: 1048576,
      },
    },
    srcFiles,
    includeFiles,
    cva6Elf,
  );
  const cva6Proj = projectService.getCurrent()!;
  t0 = performance.now();
  r = await projectService.compile();
  assert(r.ok, `cva6 compile failed: ${logText(cva6Proj.compileLog).slice(-4000)}`);
  const cva6CompileSecs = ((performance.now() - t0) / 1000).toFixed(1);
  const cva6KdbLog = logText(cva6Proj.compileLog);
  const kdbLine = cva6KdbLog.split('\n').find((l) => l.includes('KDB generated')) ?? '';
  assert(kdbLine, `cva6 KDB generation log missing: ${cva6KdbLog.slice(-2000)}`);
  const cva6Kdb = await store.readArtifact(cva6Proj.name, 'design.kdb');
  assert(cva6Kdb && cva6Kdb.byteLength > 10000, 'cva6 design.kdb artifact missing/small');
  const cva6Viewer = await assertViewerOpens(cva6Proj.name, cva6Kdb, 'soc');
  cases.push(
    `PASS cva6 KDB generated + viewer opens (kdb ${cva6Kdb.byteLength}B, ` +
      `modules ${cva6Viewer.modules}, log: ${kdbLine.trim()})`,
  );
  waveEvents = [];
  t0 = performance.now();
  r = await projectService.simulate();
  const cva6SimLog = logText(cva6Proj.simulateLog);
  assert(r.ok, `cva6 simulate failed: ${cva6SimLog.slice(-2000)}`);
  assert(
    cva6SimLog.includes('Hello from CVA6! fib(12) = 144'),
    `cva6 UART missing: ${cva6SimLog}`,
  );
  assert(
    waveEvents.length === 1 && waveEvents[0].bytes > 100,
    `cva6 waveReady wrong: ${JSON.stringify(waveEvents)}`,
  );
  cases.push(
    `PASS cva6 Tier A source-compile boot (compile ${cva6CompileSecs}s, ` +
      `simulate ${((performance.now() - t0) / 1000).toFixed(1)}s, wave ${waveEvents[0].bytes}B)`,
  );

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
