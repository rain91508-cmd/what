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
const allowed = ['picorv32-hello', 'e203-hello', 'veer-eh2-hello', 'ibex-hello', 'cv32e40p-hello', 'cva6-hello'];
const expected: Record<string, string> = {
  'picorv32-hello': 'Hello from PicoRV32!',
  'e203-hello': 'Hello from E203 Hummingbird v2! fib(12) = 144',
  'veer-eh2-hello': 'Hello from VeeR EH2!',
  'ibex-hello': 'Hello from Ibex!',
  'cv32e40p-hello': 'Hello from CV32E40P',
  'cva6-hello': 'Hello from CVA6!',
};
const results: string[] = [];
let importedName: string | null = null;
let lastLog = '';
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
projectService.subscribe(() => {
  const cur = projectService.getCurrent();
  if (!cur) return;
  const logs = cur.building ? cur.compileLog : cur.simulating ? cur.simulateLog : [];
  const text = logText(logs);
  if (text && text !== lastLog) {
    const delta = text.startsWith(lastLog) ? text.slice(lastLog.length) : text;
    if (delta.trim()) line(delta.slice(-5000));
    lastLog = text;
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
    lastLog = '';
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
      debugSession.resume();
      const resumeDeadline = Date.now() + 120000;
      while (Date.now() < resumeDeadline && ['starting', 'running'].includes(debugSession.getState().status)) {
        await new Promise((resolve) => setTimeout(resolve, 200));
      }
      const resumed = debugSession.getState();
      // stdout is dispatched independently of the DM terminal event.
      for (let i = 0; i < 50 && !debugOutput.includes(expected[project]); i++) await new Promise((r) => setTimeout(r, 100));
      const terminal = resumed.snapshot;
      const registers = terminal?.regs ?? [];
      const terminalDetail = terminal
        ? `pc=0x${terminal.pc.toString(16)} cause=${terminal.cause} shimCause=${terminal.shimCause} x1=${registers[1]?.toString(16)} x2=${registers[2]?.toString(16)} x5=${registers[5]?.toString(16)} x6=${registers[6]?.toString(16)} x8=${registers[8]?.toString(16)}`
        : 'no terminal snapshot';
      mark(resumed.status === 'finished' && debugOutput.includes(expected[project]), 'interactive Debug step then resume to UART completion', `${resumed.status} ${resumed.detail} ${terminalDetail} stdout=${debugOutput.slice(-500)}`);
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
