// Browser E2E for a real demo archive. Serve the ZIPs at ?fixtures=<base>
// and open tests/demoProjects.e2e.html?project=<name>. Each run imports a
// fresh copy and removes only that test project afterwards.
import * as store from '../modules/sim/projectStore';
import * as projectService from '../modules/sim/projectService';
import '../modules/shell/shellService'; // register the same make runner as the app
import { debugSession } from '../modules/debug/debugSession';

const output = document.querySelector<HTMLElement>('#results')!;
const params = new URLSearchParams(location.search);
const project = params.get('project') ?? 'picorv32-hello';
const fixtureBase = (params.get('fixtures') ?? '/demo-fixtures/').replace(/\/?$/, '/');
const allowed = ['picorv32-hello', 'veer-eh2-hello', 'ibex-hello', 'cv32e40p-hello', 'cva6-hello'];
const expected: Record<string, string> = {
  'picorv32-hello': 'Hello from PicoRV32!',
  'veer-eh2-hello': 'Hello from VeeR EH2!',
  'ibex-hello': 'Hello from Ibex!',
  'cv32e40p-hello': 'Hello from CV32E40P',
  'cva6-hello': 'Hello from CVA6!',
};
const results: string[] = [];
let importedName: string | null = null;

let debugOutput = '';
debugSession.setConsoleHandler((event) => { if (event.type === 'output') debugOutput += event.text; });
let waveEventBytes = 0;
let kdbEventBytes = 0;
function line(message: string): void {
  output.textContent += message + '\n';
}
function mark(ok: boolean, stage: string, detail = ''): void {
  const message = `${ok ? 'PASS' : 'FAIL'} ${project} ${stage}${detail ? ': ' + detail : ''}`;
  results.push(message);
  line(message);
}
function logText(lines: Array<{ text: string }>): string { return lines.map((x) => x.text).join('\n'); }
projectService.onEvent((e) => {
  if (e.type === 'waveReady') waveEventBytes = e.fst.byteLength;
  if (e.type === 'kdbReady') kdbEventBytes = e.kdb.byteLength;
});
let observedLog: Array<{ text: string }> | null = null;
let logIndex = 0;
projectService.subscribe(() => {
  const cur = projectService.getCurrent();
  if (!cur) return;
  const logs = cur.building ? cur.compileLog : cur.simulating ? cur.simulateLog : null;
  if (!logs) return;
  if (logs !== observedLog) { observedLog = logs; logIndex = 0; }
  while (logIndex < logs.length) {
    const text = logs[logIndex++].text;
    if (/^(?:verilator --|clang\+\+ |what-kdb |elf2hex |wasirun |\[verilator\] wrote|\[clang\+\+\]|\[what-kdb\]|— compile)/.test(text)) line('STAGE ' + text.slice(0, 700));
    if (/^%(?:Error|Fatal)/.test(text)) line('ERROR ' + text.slice(0, 700));
  }
});

async function waitForDebugPause(timeoutMs: number): Promise<boolean> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const s = debugSession.getState();
    if (s.status === 'paused') return true;
    if (['error', 'finished', 'trapped', 'timeout', 'dm-timeout', 'stopped'].includes(s.status)) return false;
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  return false;
}
async function run(): Promise<void> {
  output.textContent = '';
  if (!allowed.includes(project)) throw new Error(`unknown demo ${project}`);
  const response = await fetch(`${fixtureBase}${project}.zip`);
  if (!response.ok) throw new Error(`fetch demo ZIP: HTTP ${response.status}`);
  const imported = await store.importProjectZip(new Uint8Array(await response.arrayBuffer()), project, 'WHAT demo E2E');
  importedName = imported.name;
  await projectService.enterProject(importedName);
  mark(imported.hasManifest, 'import', `${imported.manifest.files.length} sources`);
  line(`START ${project} toolbar Compile`);
  const compiled = await projectService.compile();
  const cur = projectService.getCurrent()!;
  const compileLog = logText(cur.compileLog);
  const kdb = await store.readArtifact(importedName, 'design.kdb');
  mark(compiled.ok, 'compile', compiled.ok ? '' : compileLog.slice(-4000));
  mark(Boolean(kdb && kdb.byteLength > 100 && kdbEventBytes > 100), 'KDB generation + adoption',
    `artifact=${kdb?.byteLength ?? 0} bytes, kdbReady=${kdbEventBytes} bytes`);
  if (compiled.ok) {
    line(`START ${project} toolbar Simulate`);
    const simulated = await projectService.simulate();
    const simLog = logText(cur.simulateLog);
    const greetingCount = simLog.split(expected[project]).length - 1;
    const uartOk = project === 'veer-eh2-hello' ? greetingCount === 1 : greetingCount > 0;
    mark(simulated.ok && uartOk, 'simulate firmware/UART', simulated.ok ? simLog.slice(-800) : simLog.slice(-4000));
    const wave = await store.readArtifact(importedName, 'dump.fst');
    mark(Boolean(wave && wave.byteLength > 100 && waveEventBytes > 100), 'FST waveform generation + adoption',
      `artifact=${wave?.byteLength ?? 0} bytes, waveReady=${waveEventBytes} bytes`);
  } else {
    mark(false, 'simulate firmware/UART', 'compile failed');
    mark(false, 'FST waveform generation + adoption', 'compile failed');
  }
  if (params.get('skipDebug') === '1') {
    line(`SKIP ${project} interactive Debug (separate backend work)`);
    return;
  }
  line(`START ${project} Debug`);
  await debugSession.start({ projectName: importedName });
  const paused = await waitForDebugPause(120000);
  const state = debugSession.getState();
  mark(paused && !!state.snapshot, 'interactive Debug entry pause + snapshot', `${state.status} ${state.detail}`);
  if (paused) {
    const seq = state.pauseSeq;
    debugSession.step();
    const deadline = Date.now() + 60000;
    while (Date.now() < deadline && debugSession.getState().pauseSeq === seq && debugSession.getState().status !== 'error') {
      await new Promise((resolve) => setTimeout(resolve, 200));
    }
    const stepped = debugSession.getState();
    const stepOk = stepped.status === 'paused' && stepped.pauseSeq === seq + 1 && !!stepped.snapshot && stepped.snapshot.pc > state.snapshot!.pc && stepped.snapshot.pc - state.snapshot!.pc <= 4;
    mark(stepOk, 'interactive Debug single-step with PC advance', `entry=${state.snapshot?.pc} stepped=${stepped.snapshot?.pc} seq=${stepped.pauseSeq} ${stepped.status} ${stepped.detail}`);
    if (stepOk) {
      if (project === 'veer-eh2-hello') {
        // The checked-in firmware starts with two SP setup instructions,
        // then `li t0,44`; its live x5 distinguishes the native GPR port
        // from the unrelated Debug-ROM save slots.
        for (let i = 0; i < 2; i++) {
          const before = debugSession.getState();
          debugSession.step();
          const limit = Date.now() + 60000;
          while (Date.now() < limit && debugSession.getState().pauseSeq === before.pauseSeq && debugSession.getState().status !== 'error') {
            await new Promise((resolve) => setTimeout(resolve, 200));
          }
          const after = debugSession.getState();
          mark(after.status === 'paused' && after.pauseSeq === before.pauseSeq + 1 && after.snapshot?.pc === (before.snapshot?.pc ?? -4) + 4,
            `interactive Debug repeated step ${i + 2}`, `pc=${after.snapshot?.pc} ${after.status} ${after.detail}`);
        }
        const snap = debugSession.getState().snapshot;
        mark(snap?.pc === 12 && snap.regs[5] === 44, 'native GPR snapshot after li t0,44',
          `pc=${snap?.pc} x5=${snap?.regs[5]} x6=${snap?.regs[6]} x8=${snap?.regs[8]}`);
        for (const reg of [5, 7]) {
          debugSession.writeRegister(reg, '0x12345678');
          const limit = Date.now() + 15000;
          while (Date.now() < limit && debugSession.getState().registerWrite?.reg !== reg) {
            await new Promise((resolve) => setTimeout(resolve, 100));
          }
          const write = debugSession.getState().registerWrite;
          mark(write?.reg === reg && !write.ok && write.cmderr === 2,
            `unsupported native GPR x${reg} write rejected`, JSON.stringify(write));
        }
      }
      debugSession.resume();
      const resumeDeadline = Date.now() + 120000;
      while (Date.now() < resumeDeadline && ['starting', 'running'].includes(debugSession.getState().status)) {
        await new Promise((resolve) => setTimeout(resolve, 200));
      }
      const resumed = debugSession.getState();
      // stdout is dispatched independently of the DM terminal event.
      for (let i = 0; i < 50 && !debugOutput.includes(expected[project]); i++) await new Promise((r) => setTimeout(r, 100));
      mark(resumed.status === 'finished' && debugOutput.includes(expected[project]), 'interactive Debug step then resume to UART completion', `${resumed.status} ${resumed.detail} stdout=${debugOutput.slice(-500)}`);
    } else mark(false, 'interactive Debug step then resume to UART completion', 'single-step failed');
  } else mark(false, 'interactive Debug single-step', 'no Debug entry pause');
}
void run().catch((error) => {
  mark(false, 'unexpected error', error instanceof Error ? error.stack ?? error.message : String(error));
}).finally(async () => {
  await debugSession.stop().catch(() => undefined);
  await projectService.exitProject().catch(() => undefined);
  if (importedName) await store.deleteProject(importedName).catch(() => undefined);
  document.body.dataset.status = results.some((r) => r.startsWith('FAIL')) ? 'failed' : 'passed';
  line(`DONE ${project}: ${document.body.dataset.status}`);
});
