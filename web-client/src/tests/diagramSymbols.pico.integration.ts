import { demoProjectZip } from './demoProject';

const picoTreeFiles = import.meta.glob(
  '../../../examples/projects/picorv32-hello/**/*',
  { query: '?raw', import: 'default', eager: true },
) as Record<string, string>;
import cmosSource from '../../../examples/synth-gates/cmos_cells.v?raw';
import React from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { BlockDiagramWindow } from '../components/BlockDiagramWindow';
import { indexedDBManager } from '../core/storage/indexedDB';
import { get_source_file_content_by_range } from '../core/storage/kdbStorage';
import { buildBlock, computeRects, extensionTargets, pinPoint, type ConnCache } from '../modules/diagram/diagramModel';
import { diagramSymbolForModule, resolveDiagramSymbols } from '../modules/diagram/diagramSymbols';
import { PortDirection } from '../types/kdb';
import { EMPTY_DIAGRAM, type DiagramState } from '../modules/diagram/diagramTypes';
import { kdbManager } from '../modules/knowledge/kdbManager';
import * as project from '../modules/sim/projectService';
import * as store from '../modules/sim/projectStore';
import * as shell from '../modules/shell/shellService';
import { runPicoGateNavigationRegression } from './picoGateNavigation.integration';
import { initWasm } from '../wasm/waveformProvider';

const output = document.querySelector<HTMLElement>('#results')!;
let name = `cmos-pico-test-${Date.now()}`;
let kdbId = '';
let roundTripName = '';
let manifestlessName = '';
let dutDiagramRoot: Root | null = null;
let dutDiagramMount: HTMLElement | null = null;
const log = (message: string) => { output.textContent += `\n${message}`; };
function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

async function run(): Promise<void> {
  let entered = false;
  let created = false;
  let storedKdb = false;
  let dutInstanceId = 0;
  const dutConnectionCache: ConnCache = new Map();
  let dutDiagramState: DiagramState | null = null;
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
    const imported = await store.importProjectZip(
      demoProjectZip(picoTreeFiles, '../../../examples/projects/picorv32-hello/'),
      name, 'symbol-integration-test');
    name = imported.name;
    kdbId = `${name}.kdb`;
    created = true;
    assert(imported.hasManifest, 'Demo archive manifest was not recognized by the project importer');
    const script = await store.readProjectFile(name, 'synth-gates.ys');
    assert(script?.includes('write_verilog -noattr build/synth-gates.v'),
      'Project import did not preserve the root synth-gates.ys script');
    assert((await store.listProjectTree(name)).some(entry => entry.path === 'synth-gates.ys'),
      'Imported synth-gates.ys is absent from the project file tree');
    const binaryAsset = new Uint8Array([0, 255, 17, 128, 42]);
    const workspaceState = { zipRuleTest: 'preserved' };
    await store.writeProjectBytes(name, 'assets/future-format.bin', binaryAsset);
    await store.writeProjectBytes(name, 'build/zip-exclusion-check.bin', new Uint8Array([1, 2, 3]));
    await store.writeProjectState(name, workspaceState);
    const exportedZip = await store.exportProjectZip(name);
    const exportedEntries = await store.readZip(exportedZip);
    const exportedScript = exportedEntries.find(entry => entry.name === 'synth-gates.ys');
    assert(exportedScript && new TextDecoder().decode(exportedScript.data) === script,
      'Project export did not preserve the imported Yosys script');
    const exportedAsset = exportedEntries.find(entry => entry.name === 'assets/future-format.bin');
    assert(exportedAsset && exportedAsset.data.every((byte, index) => byte === binaryAsset[index]),
      'Project export did not preserve an arbitrary binary file');
    assert(exportedEntries.some(entry => entry.name === 'what-state.json'),
      'Project export did not preserve workspace state');
    assert(!exportedEntries.some(entry => entry.name.startsWith('build/')),
      'Project export included a file under root build/');
    const roundTrip = await store.importProjectZip(exportedZip, `${name}-roundtrip`, 'zip-round-trip-test');
    roundTripName = roundTrip.name;
    const restoredAsset = await store.readProjectBytes(roundTripName, 'assets/future-format.bin');
    assert(restoredAsset?.every((byte, index) => byte === binaryAsset[index]),
      'ZIP import did not preserve an arbitrary binary file');
    assert(JSON.stringify(await store.readProjectState(roundTripName)) === JSON.stringify(workspaceState),
      'ZIP import did not preserve workspace state');
    assert(await store.readProjectBytes(roundTripName, 'build/zip-exclusion-check.bin') === null,
      'ZIP import restored a file under root build/');
    const importedLooseZip = await store.importProjectZip(store.makeZip([
      { name: 'build/generated.v', data: new TextEncoder().encode('module generated; endmodule') },
      { name: 'assets/import-note.txt', data: new TextEncoder().encode('keep me') },
    ]), `${name}-manifestless`, 'zip-rule-test');
    manifestlessName = importedLooseZip.name;
    assert(
      (await store.readProjectBytes(manifestlessName, 'build/generated.v')) === null &&
      (await store.readProjectBytes(manifestlessName, 'src/generated.v')) === null,
      'Manifest-less ZIP import adopted an HDL file from root build/'
    );
    const importedNote = await store.readProjectBytes(manifestlessName, 'assets/import-note.txt');
    assert(
      new TextDecoder().decode(importedNote ?? new Uint8Array()) === 'keep me',
      'Manifest-less ZIP import did not preserve a non-build asset'
    );
    log('PASS ZIP preserves arbitrary files and excludes root build/ on import and export');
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

    const leafName = (moduleName: string) => moduleName.replace(/^work@/, '').split('.').pop() ?? '';
    for (let id = 1;; ++id) {
      const module = kdbManager.getModuleById(id);
      if (!module) break;
      const definition = module.isInstance ? kdbManager.getModuleById(module.defModuleId) : null;
      if (module.isInstance && leafName(module.name) === 'cpu'
          && leafName(definition?.name ?? '') === 'picorv32_gate_top') {
        dutInstanceId = id;
        break;
      }
    }
    assert(dutInstanceId > 0, 'Generated gate-level KDB has no PicoRV32 DUT instance');
    const dutBlock = await buildBlock(dutInstanceId, 80, 60, dutConnectionCache);
    const clockPin = dutBlock.pins.find(pin => pin.members.some(member =>
      member.name === 'clk' && member.direction === PortDirection.INPUT));
    const addressPin = dutBlock.pins.find(pin => pin.members.some(member =>
      member.name === 'mem_addr' && member.direction === PortDirection.OUTPUT));
    assert(clockPin && addressPin, 'PicoRV32 DUT is missing its clock input or memory-address output pin');
    const clockTargets = await extensionTargets(dutBlock, clockPin, PortDirection.INPUT, 'inner', dutConnectionCache);
    const addressTargets = await extensionTargets(dutBlock, addressPin, PortDirection.OUTPUT, 'inner', dutConnectionCache);
    const coreTarget = clockTargets.modules.find(id => {
      const module = kdbManager.getModuleById(id);
      const definition = module?.isInstance ? kdbManager.getModuleById(module.defModuleId) : null;
      const definitionName = definition?.name ?? '';
      return leafName(module?.name ?? '') === 'cpu'
        && definitionName.includes('picorv32') && !definitionName.includes('picorv32_gate_top');
    });
    assert(coreTarget && addressTargets.modules.includes(coreTarget),
      `DUT clk/mem_addr did not resolve to the nested PicoRV32 core; clk targets=${clockTargets.modules.map(id => kdbManager.getModuleById(id)?.name)}, mem_addr targets=${addressTargets.modules.map(id => kdbManager.getModuleById(id)?.name)}`);

    dutDiagramMount = document.querySelector<HTMLElement>('#dut-diagram-test');
    assert(dutDiagramMount, 'PicoRV32 DUT diagram test mount is missing');
    dutDiagramState = { ...EMPTY_DIAGRAM, blocks: [dutBlock], seedModuleId: dutInstanceId };
    const renderDutDiagram = () => {
      if (!dutDiagramRoot || !dutDiagramState) return;
      dutDiagramRoot.render(React.createElement(BlockDiagramWindow, {
        storeKey: `${kdbId}:dut-io-test`,
        state: dutDiagramState,
        onChange: next => { dutDiagramState = next; renderDutDiagram(); },
        selectedModuleId: dutInstanceId,
        onReseed: () => {},
        onMessage: message => log(`DUT diagram message: ${message}`),
        onBlockDoubleClick: () => {},
      }));
    };
    dutDiagramRoot = createRoot(dutDiagramMount);
    renderDutDiagram();
    await new Promise(resolve => setTimeout(resolve, 100));
    const dutRect = computeRects([dutBlock]).get(dutInstanceId);
    assert(dutRect, 'Could not calculate the PicoRV32 DUT diagram bounds');
    const clockAnchor = pinPoint(dutRect, clockPin, PortDirection.INPUT);
    const clockKnob = Array.from(dutDiagramMount.querySelectorAll<SVGCircleElement>('svg circle')).find(circle => {
      const title = circle.querySelector('title')?.textContent ?? '';
      return title.includes('input — click to extend')
        && Math.abs(Number(circle.getAttribute('cx')) - clockAnchor.x) < 0.1
        && Math.abs(Number(circle.getAttribute('cy')) - clockAnchor.y) < 0.1;
    });
    assert(clockKnob, 'Could not find the rendered PicoRV32 DUT clk input knob');
    clockKnob.dispatchEvent(new MouseEvent('click', { bubbles: true, clientX: 180, clientY: 160 }));
    const expectedCpuBlock = () => dutDiagramState?.blocks.some(
      block => block.moduleId === coreTarget && block.parentId === dutInstanceId,
    ) ?? false;
    let cpuMenuItemClicked = false;
    const expansionDeadline = Date.now() + 30_000;
    while (!expectedCpuBlock() && Date.now() < expansionDeadline) {
      const cpuMenuItem = dutDiagramMount.querySelector<HTMLButtonElement>(
        `.extend-menu-btn[data-side="inner"][data-module="${coreTarget}"]`,
      );
      if (cpuMenuItem && !cpuMenuItemClicked) {
        cpuMenuItem.click();
        cpuMenuItemClicked = true;
      }
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    assert(expectedCpuBlock(),
      'Clicking the PicoRV32 DUT clk input did not expand its nested CPU core');
    log('PASS clicking the RISC-V DUT clk input expands the nested CPU core; mem_addr output resolves to the same core');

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
    const reloadedDut = await buildBlock(dutInstanceId, 80, 60, dutConnectionCache);
    const reloadedClockPin = reloadedDut.pins.find(pin => pin.members.some(member =>
      member.name === 'clk' && member.direction === PortDirection.INPUT));
    assert(reloadedClockPin, 'Reopened RISC-V DUT lost its clk input');
    const reloadedTargets = await extensionTargets(
      reloadedDut, reloadedClockPin, PortDirection.INPUT, 'inner', dutConnectionCache,
    );
    assert(reloadedTargets.modules.includes(coreTarget), 'Reopened RISC-V DUT clk input could not expand to its CPU core');
    log('PASS reopened RISC-V DUT I/O ports still resolve to the CPU core');
  } finally {
    dutDiagramRoot?.unmount();
    dutDiagramMount?.replaceChildren();
    offOutput();
    if (entered) await project.exitProject();
    if (created) await store.deleteProject(name);
    if (roundTripName) await store.deleteProject(roundTripName);
    if (manifestlessName) await store.deleteProject(manifestlessName);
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
