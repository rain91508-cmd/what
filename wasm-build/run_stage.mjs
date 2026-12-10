// One WASM stage per process (fresh module instance, like a fresh Worker).
// Usage: node run_stage.mjs pp|ivl-vvp|ivl-kdb|vvp  <workdir> [srcfile ...]
import { readFileSync, writeFileSync } from 'node:fs';
import { basename } from 'node:path';

const [stage, work, ...srcs] = process.argv.slice(2);
const quiet = { print: () => {}, printErr: () => {} };
const loud = (tag) => ({ print: s => console.log(`[${tag}]`, s), printErr: s => console.log(`[${tag}!]`, s) });

if (stage === 'pp') {
  const { default: init } = await import('./ivlpp.js');
  const m = await init(quiet);
  const names = [];
  for (const f of srcs) {
    const name = '/' + basename(f);
    m.FS.writeFile(name, readFileSync(f));
    names.push(name);
  }
  const rc = m.callMain(['-o/pre.v', '-L', ...names]);
  if (rc !== 0) throw new Error('ivlpp rc=' + rc);
  writeFileSync(work + '/pre.v', m.FS.readFile('/pre.v'));
  console.log('pp ok');
} else if (stage === 'ivl-vvp' || stage === 'ivl-kdb') {
  const { default: init } = await import('./ivl.js');
  const m = await init(loud(stage));
  const isKdb = stage === 'ivl-kdb';
  const conf = isKdb
    ? 'basedir:/\ngeneration:2005\ngeneration:no-specify\nout:/design.kdb\niwidth:32\nwidthcap:65536\nflag:DLL=kdb.tgt\n'
    : 'basedir:/\nmodule:system.vpi\ngeneration:2005\ngeneration:no-specify\nout:/sim.vvp\niwidth:32\nwidthcap:65536\nfunctor:cprop\nfunctor:nodangle\nflag:DLL=vvp.tgt\n';
  m.FS.writeFile('/ivl.conf', conf);
  m.FS.writeFile('/pre.v', readFileSync(work + '/pre.v'));
  if (isKdb) for (const f of srcs) m.FS.writeFile('/' + basename(f), readFileSync(f));
  const rc = m.callMain(['-C/ivl.conf', '--', '/pre.v']);
  if (rc !== 0) throw new Error(stage + ' rc=' + rc);
  writeFileSync(work + (isKdb ? '/design.kdb' : '/sim.vvp'),
                m.FS.readFile(isKdb ? '/design.kdb' : '/sim.vvp'));
  console.log(stage + ' ok');
} else if (stage === 'vvp') {
  // F3: forward the DBG_VPI_DIAG env var to the module's globalThis flag
  // (the module reads globalThis.__dbg_diag fresh on every diag print;
  // getenv is dead in this Emscripten build — see README).
  if (process.env.DBG_VPI_DIAG && process.env.DBG_VPI_DIAG !== '0')
    globalThis.__dbg_diag = 1;
  const { default: init } = await import('./vvp.js');
  const out = [];
  const m = await init({ print: s => out.push(s), printErr: s => out.push('[e] ' + s) });
  m.FS.writeFile('/sim.vvp', readFileSync(work + '/sim.vvp'));
  const rc = m.callMain(['/sim.vvp', '-fst']);
  console.log('vvp rc:', rc, '|', out.join(' ').slice(0, 160));
  writeFileSync(work + '/dump.fst', m.FS.readFile('/smoke.fst'));
  console.log('vvp ok');
} else {
  throw new Error('unknown stage ' + stage);
}
