// WHAT Phase-1 WASM e2e: ivlpp -> ivl(tgt-vvp) -> vvp -fst, and ivl(tgt-kdb).
// Driver over run_stage.mjs — one stage per process (fresh module instance
// per stage, like a fresh Worker). Re-instantiating the MODULARIZE factory
// twice in one Node process aborts ('preloadPlugins' was not exported), so
// the stages must NOT share a process; the previous in-process harness
// failed identically on shipped and rebuilt binaries for that reason.
// Usage (from $W/out, where ivlpp.js/ivl.js/vvp.js + run_stage.mjs live):
//   node test_what_e2e.mjs [picorv32.v]
// Fixtures ship in ./fixtures/smoke/; picorv32.v is an optional CLI argument
// (if absent, that section is skipped with a clear message). No host-absolute
// paths: all inputs resolve relative to this script.
import { spawnSync } from 'node:child_process';
import { readFileSync, writeFileSync, mkdirSync, existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));
const runStage = join(here, 'run_stage.mjs');

function stage(name, work, srcs) {
  const r = spawnSync(process.execPath, [runStage, name, work, ...srcs],
    { encoding: 'utf8' });
  const out = (r.stdout || '') + (r.stderr || '');
  if (r.status !== 0) {
    throw new Error(`${name} failed (status ${r.status}):\n${out.slice(0, 2000)}`);
  }
  return out;
}

function assertMagic(path, label) {
  const b = readFileSync(path);
  const magic = Buffer.from(b.subarray(0, 4)).toString('latin1');
  console.log(`${label} bytes: ${b.length} magic: ${magic}`);
  if (magic !== 'CWDK') throw new Error(`${label} magic is ${magic}, expected CWDK`);
  return b.length;
}

// ---------- smoke design: full sim path ----------
const smokeWork = join(here, 'e2e-work');
mkdirSync(smokeWork, { recursive: true });
const design = join(here, 'fixtures', 'smoke', 'design.v');
const tb = join(here, 'fixtures', 'smoke', 'tb.v');
for (const f of [design, tb]) if (!existsSync(f)) throw new Error('missing fixture ' + f);

stage('pp', smokeWork, [design, tb]);
const pre = readFileSync(join(smokeWork, 'pre.v'));
console.log('preprocessed bytes:', pre.length);

stage('ivl-vvp', smokeWork, []);
const simVvp = readFileSync(join(smokeWork, 'sim.vvp'));
console.log('sim.vvp bytes:', simVvp.length);

stage('ivl-kdb', smokeWork, [design, tb]);
assertMagic(join(smokeWork, 'design.kdb'), 'smoke.kdb');
const vvpLog = stage('vvp', smokeWork, []);
const fst = readFileSync(join(smokeWork, 'dump.fst'));
console.log('dump.fst bytes:', fst.length);
if (!/SMOKE count=\d+/.test(vvpLog)) throw new Error('smoke stdout missing SMOKE count line: ' + vvpLog.slice(0, 500));
console.log('smoke stdout ok');

// ---------- picorv32: kdb path on a real design ----------
const picoArg = process.argv[2];
if (!picoArg) {
  console.log('picorv32 section SKIPPED: no picorv32.v path given (node test_what_e2e.mjs [picorv32.v])');
} else {
  const picoWork = join(here, 'e2e-work-pico');
  mkdirSync(picoWork, { recursive: true });
  stage('pp', picoWork, [picoArg]);
  const picoPre = readFileSync(join(picoWork, 'pre.v'));
  console.log('picorv32 preprocessed bytes:', picoPre.length);
  stage('ivl-kdb', picoWork, [picoArg]);
  assertMagic(join(picoWork, 'design.kdb'), 'pico.kdb');
}
console.log('E2E_DONE');
