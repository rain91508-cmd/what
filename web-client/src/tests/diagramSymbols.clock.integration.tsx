import React from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { demoProjectZip } from './demoProject';

const clockTreeFiles = import.meta.glob(
  '../../../examples/projects/digital-clock/**/*',
  { query: '?raw', import: 'default', eager: true },
) as Record<string, string>;
import { PortDirection } from '../types/kdb';
import { indexedDBManager } from '../core/storage/indexedDB';
import { BlockDiagramWindow } from '../components/BlockDiagramWindow';
import {
  buildBlock, computeRects, computeWires, extensionTargets, pinPoint, pinSeqValue,
  type ConnCache,
} from '../modules/diagram/diagramModel';
import { diagramSymbolForModule, resolveDiagramSymbols } from '../modules/diagram/diagramSymbols';
import { kdbManager } from '../modules/knowledge/kdbManager';
import * as project from '../modules/sim/projectService';
import * as store from '../modules/sim/projectStore';
import * as shell from '../modules/shell/shellService';
import { EMPTY_DIAGRAM, type DiagramState } from '../modules/diagram/diagramTypes';
import { initWasm } from '../wasm/waveformProvider';

const output = document.querySelector<HTMLElement>('#results')!;
function log(message: string): void {
  output.textContent += `\n${message}`;
}
function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}
function sleep(ms: number): Promise<void> {
  return new Promise(resolve => setTimeout(resolve, ms));
}
function cellName(name: string): string {
  return name.replace(/^work@/, '');
}

async function run(): Promise<void> {
  const name = `digital-clock-diagram-test-${Date.now()}`;
  const kdbId = `${name}.kdb`;
  let created = false;
  let entered = false;
  let storedKdb = false;
  let diagramRoot: Root | null = null;
  let diagramMount: HTMLDivElement | null = null;
  let diagramState: DiagramState | null = null;
  let passed = false;
  const connectionCache: ConnCache = new Map();
  try {
    await initWasm();
    await indexedDBManager.initialize();
    const entries = await store.readZip(demoProjectZip(
      clockTreeFiles, '../../../examples/projects/digital-clock/'));
    const manifestEntry = entries.find(entry => entry.name === 'what-project.json');
    assert(manifestEntry, 'Digital-clock demo archive has no manifest');

    await store.createProject(name, 'digital-clock-diagram-test');
    created = true;
    const decoder = new TextDecoder();
    const manifest = JSON.parse(decoder.decode(manifestEntry.data));
    manifest.name = name;
    await store.saveManifest(name, manifest);
    for (const entry of entries) {
      if (entry.name !== 'what-project.json') {
        await store.writeProjectFile(name, entry.name, decoder.decode(entry.data));
      }
    }
    await project.enterProject(name);
    entered = true;

    log('Running digital-clock make synth-gates and make compile-gates to produce the real gate-level KDB…');
    const synthCode = await shell.runLine('make synth-gates');
    assert(synthCode === 0, `Digital-clock gate synthesis failed with exit code ${synthCode}`);
    const compileCode = await shell.runLine('make compile-gates');
    assert(compileCode === 0, `Digital-clock gate KDB compilation failed with exit code ${compileCode}`);
    const netlist = await store.readArtifact(name, 'synth-gates.v');
    assert(netlist, 'The generated gate netlist is missing');
    const netlistText = decoder.decode(netlist);
    const secDrivers = [...netlistText.matchAll(/\bDFFSR\s+([A-Za-z_$][\w$]*)\s*\(([\s\S]*?)\)\s*;/g)]
      .flatMap(match => {
        const q = /\.Q\s*\(\s*sec\s*\[\s*(\d+)\s*\]\s*\)/.exec(match[2]);
        return q ? [{ name: match[1], bit: Number(q[1]) }] : [];
      });
    assert(secDrivers.length === 6 && new Set(secDrivers.map(driver => driver.bit)).size === 6
      && secDrivers.every(driver => driver.bit >= 0 && driver.bit < 6),
    `The synthesized netlist does not have one DFFSR driver for each sec bit: ${JSON.stringify(secDrivers)}`);
    const bytes = await store.readArtifact(name, 'gates.kdb');
    assert(bytes, 'Digital-clock compile-gates did not produce build/gates.kdb');
    const loaded = await kdbManager.loadKdbFromLocalFile(
      new File([new Uint8Array(bytes).buffer], kdbId), undefined, { projectOriginated: true },
    );
    assert(loaded, 'Could not load the real digital-clock gate-level KDB');
    storedKdb = true;

    let dutId = 0;
    let dutDefinitionName = '';
    for (let id = 1;; id++) {
      const module = kdbManager.getModuleById(id);
      if (!module) break;
      const definition = module.isInstance && module.defModuleId > 0
        ? kdbManager.getModuleById(module.defModuleId) : null;
      if (module.isInstance && (module.name === 'dut' || module.name.endsWith('.dut'))
          && cellName(definition?.name ?? '') === 'digital_clock') {
        dutId = id;
        dutDefinitionName = definition?.name ?? '';
        break;
      }
    }
    assert(dutId > 0, 'Real gate-level KDB has no dut instance of the digital_clock definition');
    log(`Found digital-clock DUT instance ${dutId} (${dutDefinitionName})`);

    await resolveDiagramSymbols([dutId]);
    const dutBlock = await buildBlock(dutId, 80, 60, connectionCache);
    const secPin = dutBlock.pins.find(pin => pin.members.some(member =>
      member.direction === PortDirection.OUTPUT
        && member.name.split('.').pop()!.replace(/\[.*$/, '') === 'sec'));
    assert(secPin, `DUT block has no output pin for sec; pins: ${dutBlock.pins.map(pin => pin.autoName).join(', ')}`);

    const inner = await extensionTargets(dutBlock, secPin, PortDirection.OUTPUT, 'inner', connectionCache);
    assert(inner.modules.length > 0, 'DUT sec output has no inner expansion targets in the real gate-level KDB');
    await resolveDiagramSymbols(inner.modules);
    const gateTargets = inner.modules.filter(id => diagramSymbolForModule(id) !== null);
    const gateByName = new Map(gateTargets.map(id => [kdbManager.getModuleById(id)?.name, id]));
    const expectedGates = secDrivers.map(driver => gateByName.get(driver.name));
    assert(expectedGates.every((id): id is number => id !== undefined),
      `DUT sec expansion is missing synthesized DFFSR drivers: ${secDrivers.filter(driver => !gateByName.has(driver.name)).map(driver => driver.name).join(', ')}`);
    for (const gateId of expectedGates) {
      const gate = kdbManager.getModuleById(gateId)!;
      const qIndex = (await kdbManager.getSignalDefs(gateId)).findIndex(def => def.name === 'Q');
      const qGid = gate.signalInstsStartId + qIndex;
      assert(qIndex >= 0 && (inner.pairMap.get(gateId) ?? []).some(([from, to]) =>
        secPin.members.some(member => member.gid === from) && to === qGid),
      `DUT sec expansion did not connect ${gate.name}.Q to the output`);
    }

    diagramState = {
      ...EMPTY_DIAGRAM,
      blocks: [dutBlock],
      seedModuleId: dutId,
      nextPinSeq: pinSeqValue(),
      hiddenWires: [],
      shownConns: [],
    };
    diagramMount = document.createElement('div');
    diagramMount.style.cssText = 'position:relative;width:1200px;height:700px;';
    document.body.appendChild(diagramMount);
    diagramRoot = createRoot(diagramMount);
    const messages: string[] = [];
    const renderDiagram = () => {
      if (!diagramRoot || !diagramState) return;
      diagramRoot.render(
        <BlockDiagramWindow
          storeKey={kdbId}
          state={diagramState}
          onChange={next => { diagramState = next; renderDiagram(); }}
          selectedModuleId={dutId}
          onReseed={() => {}}
          onMessage={message => { messages.push(message); log(`Diagram message: ${message}`); }}
          onBlockDoubleClick={() => {}}
        />,
      );
    };
    renderDiagram();
    await sleep(100);

    const rect = computeRects([dutBlock]).get(dutId);
    assert(rect, 'Could not calculate the DUT block bounds');
    const secAnchor = pinPoint(rect, secPin, PortDirection.OUTPUT);
    const outputKnob = Array.from(diagramMount.querySelectorAll<SVGCircleElement>('svg circle')).find(circle => {
      const title = circle.querySelector('title')?.textContent ?? '';
      return title.includes('output — click to extend')
        && Math.abs(Number(circle.getAttribute('cx')) - secAnchor.x) < 0.1
        && Math.abs(Number(circle.getAttribute('cy')) - secAnchor.y) < 0.1;
    });
    assert(outputKnob, 'Could not find the rendered sec output knob on the DUT block');
    outputKnob.dispatchEvent(new MouseEvent('click', {
      bubbles: true, clientX: 220, clientY: 180,
    }));
    await sleep(250);

    const drawAllButton = diagramMount.querySelector<HTMLButtonElement>(
      '.extend-menu-btn[data-side="inner"][data-module="all"]',
    );
    if (drawAllButton) {
      drawAllButton.click();
    } else {
      const oneInnerTarget = diagramMount.querySelector<HTMLButtonElement>(
        `.extend-menu-btn[data-side="inner"][data-module="${gateTargets[0]}"]`,
      );
      if (oneInnerTarget) oneInnerTarget.click();
    }
    await sleep(1200);

    assert(diagramState, 'Diagram state was lost during the extension interaction');
    const drawnChildren = diagramState.blocks.filter(block => block.parentId === dutId);
    const drawnIds = new Set(drawnChildren.map(block => block.moduleId));
    const missingTargets = expectedGates.filter(id => !drawnIds.has(id));
    assert(missingTargets.length === 0,
      `DUT sec expansion did not draw all connected CMOS gates; missing module IDs: ${missingTargets.join(', ')}`);
    assert(diagramMount.querySelectorAll('[data-symbol-port="Q"]').length >= 6,
      'DUT sec expansion did not render the six CMOS gate Q ports');
    const wires = computeWires(
      diagramState.blocks,
      connectionCache,
      new Set(diagramState.shownConns ?? []),
    );
    assert(diagramMount.querySelectorAll('.wire-hit').length >= 6,
      'DUT sec expansion did not render all six wire paths');
    for (const gateId of expectedGates) {
      assert(wires.some(wire => (wire.fromBlock === gateId && wire.toBlock === dutId)
        || (wire.fromBlock === dutId && wire.toBlock === gateId)),
      `DUT sec expansion drew ${kdbManager.getModuleById(gateId)?.name} without its output wire`);
    }
    log(`PASS clicking DUT sec output draws all six synthesized DFFSR drivers and their connecting wires`);
    passed = true;
  } catch (error) {
    log(`FAIL ${error instanceof Error ? error.stack || error.message : String(error)}`);
  } finally {
    try {
      diagramRoot?.unmount();
      diagramMount?.remove();
      if (entered) await project.exitProject();
      if (created) await store.deleteProject(name);
      if (storedKdb) {
        const db = (indexedDBManager as unknown as {
          db: { delete: (storeName: string, key: string) => Promise<void> };
        }).db;
        await db.delete('knowledge-base', kdbId);
        await db.delete('source-file-info', kdbId);
        const root = await navigator.storage.getDirectory();
        const kdbDir = await root.getDirectoryHandle('kdb');
        await kdbDir.removeEntry(kdbId, { recursive: true });
      }
    } catch (error) {
      passed = false;
      log(`FAIL cleanup: ${error instanceof Error ? error.stack || error.message : String(error)}`);
    }
    document.body.dataset.status = passed ? 'passed' : 'failed';
  }
}

void run();
