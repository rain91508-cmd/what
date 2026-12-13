import demoUrl from '../../../examples/projects/picorv32-hello.zip?url';
import cmosSource from '../../../examples/synth-gates/cmos_cells.v?raw';
import { indexedDBManager } from '../core/storage/indexedDB';
import { get_source_file_content_by_range } from '../core/storage/kdbStorage';
import { buildBlock } from '../modules/diagram/diagramModel';
import { diagramSymbolForModule, resolveDiagramSymbols } from '../modules/diagram/diagramSymbols';
import { kdbManager } from '../modules/knowledge/kdbManager';
import * as project from '../modules/sim/projectService';
import * as store from '../modules/sim/projectStore';
import * as shell from '../modules/shell/shellService';
import { runPicoGateNavigationRegression } from './picoGateNavigation.integration';
import { initWasm } from '../wasm/waveformProvider';

const output = document.querySelector<HTMLElement>('#results')!;
const name = `cmos-pico-test-${Date.now()}`;
const kdbId = `${name}.kdb`;
const log = (message: string) => { output.textContent += `\n${message}`; };
function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

async function run(): Promise<void> {
  let entered = false;
  let created = false;
  let storedKdb = false;
  let yosysScriptSeen = false;
  const offOutput = shell.onOutput(text => {
    if (text.includes('[yosys]') || text.includes('[synth-gates]') || text.includes('ERROR')) {
      if (text.includes('-s synth-gates.ys')) yosysScriptSeen = true;
      log(text.trim());
    }
  });
  try {
    await initWasm();
    await indexedDBManager.initialize();
    const response = await fetch(demoUrl);
    assert(response.ok, `Cannot read demo archive: ${response.status}`);
    const entries = await store.readZip(new Uint8Array(await response.arrayBuffer()));
    const manifestEntry = entries.find(entry => entry.name === 'what-project.json');
    assert(manifestEntry, 'Demo archive has no manifest');
    await store.createProject(name, 'symbol-integration-test');
    created = true;
    const decoder = new TextDecoder();
    const manifest = JSON.parse(decoder.decode(manifestEntry.data));
    manifest.name = name;
    await store.saveManifest(name, manifest);
    for (const entry of entries) {
      if (entry.name !== 'what-project.json') await store.writeProjectFile(name, entry.name, decoder.decode(entry.data));
    }
    await project.enterProject(name);
    entered = true;
    log('Running the demo’s standard yosys -s synthesis recipe and gate compilation…');
    assert(await shell.runLine('make synth-gates') === 0, 'PicoRV32 gate synthesis failed');
    assert(yosysScriptSeen, 'PicoRV32 Makefile did not invoke yosys -s synth-gates.ys');
    assert(await shell.runLine('make compile-gates') === 0, 'PicoRV32 gate KDB compilation failed');
    const bytes = await store.readArtifact(name, 'gates.kdb');
    assert(bytes, 'The demo did not produce gates.kdb');
    assert(await kdbManager.loadKdbFromLocalFile(new File([new Uint8Array(bytes).buffer], kdbId), undefined, { projectOriginated: true }),
      'Could not load the generated gate KDB');
    storedKdb = true;

    const sourceFiles = await kdbManager.getAllSourceFileInfo();
    log(`Generated gate KDB source files: ${sourceFiles.map(file => file.path).join(', ')}`);
    let cpuGateSourceFound = false;
    for (let id = 1;; ++id) {
      const module = kdbManager.getModuleById(id);
      if (!module) break;
      const definition = module.isInstance ? kdbManager.getModuleById(module.defModuleId) : module;
      if (module.name === 'cpu' || definition?.name === 'picorv32') {
        const range = kdbManager.getDisplayRange(id);
        const source = range && sourceFiles.find(file => file.id === range.fileId);
        log(`CPU hierarchy source: instance=${module.name}, definition=${definition?.name ?? '(missing)'}, file=${source?.path ?? '(unmapped)'}, line=${range?.startLine ?? '(missing)'}`);
        if (module.name === 'cpu' && definition?.name.includes('picorv32')) {
          assert(source?.path === '/build/synth-gates.v',
            `CPU definition did not resolve to gate-level source: ${source?.path ?? '(unmapped)'}`);
          cpuGateSourceFound = true;
        }
      }
    }
    assert(cpuGateSourceFound, 'No CPU hierarchy instance resolved to build/synth-gates.v');
    log('PASS CPU hierarchy definitions resolve to the generated gate-level Verilog source');

    const navigationMount = document.querySelector<HTMLElement>('#navigation-test');
    assert(navigationMount, 'Pico hierarchy navigation test mount is missing');
    await runPicoGateNavigationRegression(navigationMount, log);

    const instances: Array<{ id: number; defId: number }> = [];
    for (let id = 1;; ++id) {
      const module = kdbManager.getModuleById(id);
      if (!module) break;
      const definition = module.isInstance ? kdbManager.getModuleById(module.defModuleId) : null;
      if (definition && /^(work@)?(BUF|NOT|NAND|NOR|DFF|DFFSR)$/.test(definition.name)) {
        instances.push({ id, defId: module.defModuleId });
      }
    }
    assert(instances.length > 0, 'No CMOS instances in the generated KDB');
    await resolveDiagramSymbols(instances.map(instance => instance.id));
    const kinds: Record<string, number> = {};
    for (const instance of instances) {
      const symbol = diagramSymbolForModule(instance.id);
      assert(symbol, `Real instance ${instance.id} was not recognized`);
      kinds[symbol.kind] = (kinds[symbol.kind] ?? 0) + 1;
    }
    for (const kind of Object.keys(kinds)) {
      const instance = instances.find(item => diagramSymbolForModule(item.id)?.kind === kind)!;
      const symbol = diagramSymbolForModule(instance.id)!;
      const block = await buildBlock(instance.id, 0, 0, new Map());
      const names = block.pins.flatMap(pin => pin.members.map(member => member.name)).sort();
      assert(JSON.stringify(names) === JSON.stringify(Object.keys(symbol.ports).sort()),
        `Real ${kind} instance has the wrong named ports`);
    }
    log(`PASS ${instances.length} actual synthesized gate instances and named ports: ${JSON.stringify(kinds)}`);

    const sample = instances[0];
    const definition = kdbManager.getModuleById(sample.defId)!;
    const fileId = definition.definition!.fileId;
    const source = await kdbManager.getSourceFileContent(fileId);
    assert(source === cmosSource, 'Source read crossed a file boundary or returned the wrong library');
    const range = await get_source_file_content_by_range(fileId, 0, cmosSource.length + 300, kdbId);
    assert(new TextDecoder().decode(range) === cmosSource, 'Source range read crossed the file boundary');
    log('PASS full and ranged source reads stop at the CMOS source-file boundary');

    await project.exitProject();
    entered = false;
    // Seed an intentionally stale entry to exercise the real manager's cache on reload.
    const cache = (kdbManager as unknown as { signalDefsCache: Map<number, unknown> }).signalDefsCache;
    cache.set(sample.defId, [{ name: 'stale' }]);
    assert(await kdbManager.openCachedKdb(kdbId), 'Could not reopen the generated KDB');
    assert(!(await kdbManager.getSignalDefs(sample.defId)).some(port => port.name === 'stale'),
      'Reopening the KDB reused stale signal definitions');
    await resolveDiagramSymbols([sample.id]);
    assert(diagramSymbolForModule(sample.id), 'Real symbol did not re-resolve after KDB reload');
    log('PASS real KDB reload refreshes signal definitions and symbol recognition');
  } finally {
    offOutput();
    if (entered) await project.exitProject();
    if (created) await store.deleteProject(name);
    if (storedKdb) {
      const db = (indexedDBManager as unknown as { db: { delete: (store: string, key: string) => Promise<void> } }).db;
      await db.delete('knowledge-base', kdbId);
      await db.delete('source-file-info', kdbId);
      const root = await navigator.storage.getDirectory();
      const kdbDir = await root.getDirectoryHandle('kdb');
      await kdbDir.removeEntry(kdbId, { recursive: true });
    }
  }
}

void run().then(() => { document.body.dataset.status = 'passed'; }).catch(error => {
  log(`FAIL ${error instanceof Error ? error.stack || error.message : String(error)}`);
  document.body.dataset.status = 'failed';
});
