// WHAT Phase-1 WASM e2e: ivlpp -> ivl(tgt-vvp) -> vvp -fst, and ivl(tgt-kdb).
import initIvlpp from './ivlpp.js';
import initIvl from './ivl.js';
import initVvp from './vvp.js';
import { readFileSync, writeFileSync, mkdirSync } from 'node:fs';

mkdirSync('/tmp/wasm_e2e', { recursive: true });
const quiet = { print: () => {}, printErr: () => {} };
const loud = (tag) => ({ print: s => console.log(`[${tag}]`, s), printErr: s => console.log(`[${tag}!]`, s) });

async function preprocess(files) {
  const pp = await initIvlpp(quiet);
  for (const [name, content] of files) pp.FS.writeFile(name, content);
  const rc = pp.callMain(['-o/pre.v', '-L', ...files.map(f => f[0])]);
  if (rc !== 0) throw new Error('ivlpp rc=' + rc);
  return pp.FS.readFile('/pre.v', { encoding: 'utf8' });
}

const VVP_CONF = `basedir:/
module:system.vpi
generation:2005
generation:no-specify
out:/sim.vvp
iwidth:32
widthcap:65536
functor:cprop
functor:nodangle
flag:DLL=vvp.tgt
`;
const KDB_CONF = `basedir:/
generation:2005
generation:no-specify
out:/design.kdb
iwidth:32
widthcap:65536
flag:DLL=kdb.tgt
`;

async function compileKdb(pre, files) {
  const ivl = await initIvl(loud('ivl-kdb'));
  ivl.FS.writeFile('/ivl_kdb.conf', KDB_CONF);
  ivl.FS.writeFile('/pre.v', pre);
  for (const [name, content] of files) ivl.FS.writeFile(name, content);
  const rc = ivl.callMain(['-C/ivl_kdb.conf', '--', '/pre.v']);
  if (rc !== 0) throw new Error('ivl kdb rc=' + rc);
  return ivl.FS.readFile('/design.kdb');
}

// ---------- smoke design: full sim path ----------
const design = readFileSync('/tmp/fsttest/design.v', 'utf8');
const tb = readFileSync('/tmp/fsttest/tb.v', 'utf8');
const files = [['/design.v', design], ['/tb.v', tb]];
const pre = await preprocess(files);
console.log('preprocessed bytes:', pre.length);

const ivl = await initIvl(loud('ivl'));
ivl.FS.writeFile('/ivl_vvp.conf', VVP_CONF);
ivl.FS.writeFile('/pre.v', pre);
let rc = ivl.callMain(['-C/ivl_vvp.conf', '--', '/pre.v']);
console.log('ivl(vvp) rc:', rc);
const vvpCode = ivl.FS.readFile('/sim.vvp');
console.log('sim.vvp bytes:', vvpCode.length);

const kdb = await compileKdb(pre, files);
writeFileSync('/tmp/wasm_e2e/smoke.kdb', kdb);
console.log('smoke.kdb bytes:', kdb.length, 'magic:', Buffer.from(kdb.slice(0, 4)).toString('latin1'));

const out = [];
const vvp = await initVvp({ print: s => out.push(s), printErr: s => out.push('[e] ' + s) });
vvp.FS.writeFile('/sim.vvp', vvpCode);
rc = vvp.callMain(['/sim.vvp', '-fst']);
console.log('vvp rc:', rc, '| output:', out.join(' ').slice(0, 200));
const fst = vvp.FS.readFile('/smoke.fst');
writeFileSync('/tmp/wasm_e2e/dump.fst', fst);
console.log('dump.fst bytes:', fst.length);

// ---------- picorv32: kdb path on a real design ----------
const pico = readFileSync('/Local/chenpeng/rebuild/picorv32/src/picorv32.v', 'utf8');
const picoFiles = [['/picorv32.v', pico]];
const picoPre = await preprocess(picoFiles);
console.log('picorv32 preprocessed bytes:', picoPre.length);
const picoKdb = await compileKdb(picoPre, picoFiles);
writeFileSync('/tmp/wasm_e2e/pico.kdb', picoKdb);
console.log('pico.kdb bytes:', picoKdb.length, 'magic:', Buffer.from(picoKdb.slice(0, 4)).toString('latin1'));
console.log('E2E_DONE');
