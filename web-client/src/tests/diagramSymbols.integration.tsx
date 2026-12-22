import React from 'react';
import { createRoot } from 'react-dom/client';
import { PortDirection, SignalType, type Module, type SignalDef } from '../types/kdb';
import { kdbManager } from '../modules/knowledge/kdbManager';
import { resolveParentInstanceSourceTarget } from '../modules/knowledge/sourceNavigation';
import {
  CMOS_SYMBOLS, diagramSymbolPortsMatch, diagramSymbolForDefinitionName,
} from '../modules/diagram/diagramSymbolDescriptors';
import {
  diagramSymbolForModule, resolveDiagramSymbols, verifiedDiagramSymbolForDefinition,
} from '../modules/diagram/diagramSymbols';
import {
  computeRects, computeWires, connPairKey, createdWireRoutes, routedPoints, wireEndpointsFor, wireStubSides,
  type ConnCache, type DiagramWire,
} from '../modules/diagram/diagramModel';
import {
  buildDiagramDrawio, buildDiagramSvg,
} from '../modules/diagram/diagramExport';
import { BlockDiagramWindow } from '../components/BlockDiagramWindow';
import {
  EMPTY_DIAGRAM, type DiagramBlock, type DiagramPin, type DiagramState,
} from '../modules/diagram/diagramTypes';
import cmosSource from '../../../examples/synth-gates/cmos_cells.v?raw';

const output = document.querySelector<HTMLElement>('#results')!;
const rootElement = document.querySelector<HTMLElement>('#diagram')!;
const passed: string[] = [];

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}
function samePoint(a: { x: number; y: number }, b: { x: number; y: number }): boolean {
  return Math.abs(a.x - b.x) < 1e-8 && Math.abs(a.y - b.y) < 1e-8;
}
function portsFor(name: string): { name: string; direction: PortDirection }[] {
  const inputs = name === 'NAND' || name === 'NOR' ? ['A', 'B']
    : name === 'DFF' ? ['C', 'D']
      : name === 'DFFSR' ? ['C', 'D', 'S', 'R'] : ['A'];
  const outputName = name === 'DFF' || name === 'DFFSR' ? 'Q' : 'Y';
  return [
    ...inputs.map(portName => ({ name: portName, direction: PortDirection.INPUT })),
    { name: outputName, direction: PortDirection.OUTPUT },
  ];
}
function makeSignalDefs(name: string): SignalDef[] {
  return portsFor(name).map(port => ({
    name: port.name, type: SignalType.WIRE, direction: port.direction, msb: 0, lsb: 0,
  }));
}
function assertion(name: string, condition: unknown): void {
  assert(condition, name);
}

async function run(): Promise<void> {
  const hierarchy = [
    { moduleId: 1, parentId: null },
    { moduleId: 2, parentId: 1 },
    { moduleId: 3, parentId: 1 },
    { moduleId: 4, parentId: 2 },
  ] as unknown as DiagramBlock[];
  const childToParent = wireStubSides(2, 1, hierarchy);
  assert(childToParent.from && !childToParent.to,
    'child-to-parent wire must stub only at the child endpoint');
  const parentToChild = wireStubSides(1, 2, hierarchy);
  assert(!parentToChild.from && parentToChild.to,
    'parent-to-child wire must stub only at the child endpoint');
  const siblings = wireStubSides(2, 3, hierarchy);
  assert(siblings.from && siblings.to,
    'sibling connection must leave both endpoint blocks');
  const outward = routedPoints(
    { x: 20, y: 20 }, 'right', { x: 60, y: 20 }, 'left', undefined, true, false,
  );
  assert(samePoint(outward[1], { x: 28, y: 20 })
    && samePoint(outward[outward.length - 1], { x: 60, y: 20 }),
  'external endpoint must get an 8px outward lead while the internal end remains direct');
  const direct = routedPoints(
    { x: 20, y: 20 }, 'right', { x: 60, y: 20 }, 'left', undefined, false, false,
  );
  assert(samePoint(direct[0], { x: 20, y: 20 })
    && !samePoint(direct[1], { x: 28, y: 20 }),
  'internal wire endpoint must not get an outward lead');
  passed.push('PASS hierarchy-aware I/O stubs appear only at block-external wire ends');

  const expectedPortNames: Record<string, string[]> = {
    BUF: ['A', 'Y'], NOT: ['A', 'Y'], NAND: ['A', 'B', 'Y'],
    NOR: ['A', 'B', 'Y'], DFF: ['C', 'D', 'Q'], DFFSR: ['C', 'D', 'Q', 'S', 'R'],
  };
  const expectedAnchors: Record<string, Record<string, { x: number; y: number }>> = {
    BUF: { A: { x: 12, y: 22 }, Y: { x: 32, y: 22 } },
    NOT: { A: { x: 12, y: 22 }, Y: { x: 33.2, y: 22 } },
    NAND: { A: { x: 12, y: 17 }, B: { x: 12, y: 27 }, Y: { x: 33.4, y: 22 } },
    NOR: {
      A: { x: 14.25, y: 17 }, B: { x: 14.25, y: 27 },
      Y: { x: 35.2, y: 22 },
    },
    DFF: { D: { x: 12, y: 18 }, C: { x: 12, y: 26 }, Q: { x: 32, y: 18 } },
    DFFSR: {
      D: { x: 12, y: 18 }, C: { x: 12, y: 26 }, Q: { x: 32, y: 18 },
      S: { x: 22, y: 12 }, R: { x: 22, y: 32 },
    },
  };
  assert(CMOS_SYMBOLS.length === 6, `expected six descriptors, got ${CMOS_SYMBOLS.length}`);
  for (const [cellName, expectedNames] of Object.entries(expectedPortNames)) {
    const descriptor = diagramSymbolForDefinitionName(cellName);
    assert(!!descriptor, `missing descriptor for ${cellName}`);
    assert(descriptor.width === 40 && descriptor.height === 40,
      `${cellName} is not at the compact 40×40 default size`);
    assert(!descriptor.primitives.some(primitive => primitive.kind === 'line'),
      `${cellName} contains an external connector-stub primitive`);
    assert(JSON.stringify(Object.keys(descriptor.ports).sort()) === JSON.stringify([...expectedNames].sort()),
      `${cellName} port names do not match the example cell`);
    for (const [portName, point] of Object.entries(expectedAnchors[cellName])) {
      assert(samePoint(descriptor.ports[portName], point),
        `${cellName}.${portName} is not anchored directly on the symbol outline`);
    }
    const actual = portsFor(cellName);
    assert(diagramSymbolPortsMatch(descriptor, actual, PortDirection.INPUT, PortDirection.OUTPUT),
      `${cellName} exact port contract was rejected`);
    assertion(`${cellName} descriptor and port-direction contract`, true);
  }
  passed.push('PASS all six descriptors expose the named ports and direction contracts from cmos_cells.v');

  const nandPorts = portsFor('NAND');
  assert(verifiedDiagramSymbolForDefinition('NAND', nandPorts, cmosSource)?.kind === 'nand',
    'known CMOS NAND source did not resolve');
  assert(verifiedDiagramSymbolForDefinition('NAND', nandPorts, `${cmosSource}\nmodule extra(); endmodule`)?.kind === 'nand',
    'known cell in a larger source compilation unit did not resolve');
  assert(verifiedDiagramSymbolForDefinition('NAND', nandPorts, `${cmosSource}\nmodule NAND(A,B,Y); endmodule`) === null,
    'ambiguous duplicate cell definitions were recognized');
  assert(verifiedDiagramSymbolForDefinition('NAND_variant', nandPorts, cmosSource) === null,
    'similar but unrelated cell name was recognized');
  assert(verifiedDiagramSymbolForDefinition('NAND', nandPorts, 'module NAND(input A,B, output Y); assign Y=A&B; endmodule') === null,
    'same-name user module with unrelated source was recognized');
  assert(verifiedDiagramSymbolForDefinition('NAND', [...nandPorts, { name: 'C', direction: PortDirection.INPUT }], cmosSource) === null,
    'cell with an extra port was recognized');
  assert(verifiedDiagramSymbolForDefinition('NAND', nandPorts.map(port =>
    port.name === 'Y' ? { ...port, direction: PortDirection.INPUT } : port), cmosSource) === null,
  'cell with a wrong port direction was recognized');
  passed.push('PASS exact source verification rejects similar names, colliding user modules, and incompatible ports');

  const originals = {
    getCurrentKdbId: kdbManager.getCurrentKdbId,
    getModuleGeneration: kdbManager.getModuleGeneration,
    getModuleById: kdbManager.getModuleById,
    getSignalDefs: kdbManager.getSignalDefs,
    getFileInfo: kdbManager.getFileInfo,
    getSourceFileContent: kdbManager.getSourceFileContent,
    getSignalConnections: kdbManager.getSignalConnections,
  };
  const kdbId = `diagram-symbol-integration-${Date.now()}`;
  const moduleMap = new Map<number, Module>();
  const signalMap = new Map<number, SignalDef[]>();
  const cellNames = ['BUF', 'NOT', 'NAND', 'NOR', 'DFF', 'DFFSR'];
  const instanceNames = ['BUF_0', 'NOT_0', 'NAND_14', 'NOR_0', 'DFF_0', 'DFFSR_0'];
  const definitionIdByName = new Map<string, number>();
  const instanceIdByName = new Map<string, number>();
  const sourceTexts = new Map<number, string>([[1, cmosSource], [2, 'module NAND(input A, B, output Y); assign Y = A & B; endmodule']]);
  const sourcePaths = new Map<number, string>([[1, 'project/cmos_cells.v'], [2, 'src/user_gates.v']]);

  const makeModule = (name: string, isInstance: boolean, defModuleId: number, fileId: number): Module => ({
    name,
    parentModuleId: 0,
    definition: { fileId, startLine: 1, endLine: 42 },
    signalDefs: [],
    isInstance,
    childModuleIds: [],
    defModuleId,
    signalInstsStartId: 0,
  });
  cellNames.forEach((name, index) => {
    const defId = index + 1;
    const instId = 101 + index;
    definitionIdByName.set(name, defId);
    instanceIdByName.set(name, instId);
    moduleMap.set(defId, makeModule(name, false, 0, 1));
    moduleMap.set(instId, makeModule(instanceNames[index], true, defId, 0));
    signalMap.set(defId, makeSignalDefs(name));
  });
  const userDefId = 7;
  const userInstanceId = 107;
  moduleMap.set(userDefId, makeModule('NAND', false, 0, 2));
  moduleMap.set(userInstanceId, makeModule('NAND_user', true, userDefId, 0));
  signalMap.set(userDefId, makeSignalDefs('NAND'));

  let generation = 0;
  kdbManager.getCurrentKdbId = () => kdbId;
  kdbManager.getModuleGeneration = () => generation;
  kdbManager.getModuleById = (id: number) => moduleMap.get(id) ?? null;
  kdbManager.getSignalDefs = async (id: number) => signalMap.get(id) ?? [];
  kdbManager.getFileInfo = async (id: number) => {
    const path = sourcePaths.get(id);
    return path ? { id, path, name: path.split('/').pop()!, fullName: path } : null;
  };
  kdbManager.getSourceFileContent = async (id: number) => sourceTexts.get(id) ?? null;
  kdbManager.getSignalConnections = async () => ({ drivers: [], loads: [] });

  const hierarchyDefinitions = [
    { id: 511, name: 'Top', fileId: 11 },
    { id: 512, name: 'Mid', fileId: 12 },
    { id: 513, name: 'Inner', fileId: 13 },
    { id: 514, name: 'Leaf', fileId: 14 },
  ];
  hierarchyDefinitions.forEach(({ id, name, fileId }) => {
    moduleMap.set(id, {
      ...makeModule(name, false, 0, fileId),
      definition: { fileId, startLine: 1, endLine: 80 },
    });
  });
  const hierarchyInstances = [
    { id: 501, name: 'top_i', parentId: 0, defId: 511, fileId: 11, line: 1 },
    { id: 502, name: 'mid_i', parentId: 501, defId: 512, fileId: 21, line: 31 },
    { id: 503, name: 'inner_i', parentId: 502, defId: 513, fileId: 22, line: 41 },
    { id: 504, name: 'leaf_i', parentId: 503, defId: 514, fileId: 23, line: 51 },
  ];
  hierarchyInstances.forEach(({ id, name, parentId, defId, fileId, line }) => {
    moduleMap.set(id, {
      ...makeModule(name, true, defId, fileId),
      parentModuleId: parentId,
      definition: { fileId, startLine: line, endLine: line },
    });
  });
  const climbed: number[] = [];
  let navigationModuleId = 504;
  let navigationDisplayModuleId = 514;
  while (true) {
    const target = resolveParentInstanceSourceTarget(navigationModuleId, navigationDisplayModuleId);
    if (!target) break;
    climbed.push(target.displayModuleId);
    assert(target.displayRange === null,
      'declaration in a separate include file must use a file-mode source range');
    navigationModuleId = target.displayModuleId;
    navigationDisplayModuleId = target.displayModuleId;
  }
  assert(JSON.stringify(climbed) === JSON.stringify([503, 502, 501]),
    `parent navigation stopped before the hierarchy top: ${climbed.join(' -> ')}`);
  assert(resolveParentInstanceSourceTarget(501, 501) === null,
    'top-level module incorrectly offered another parent navigation step');
  passed.push('PASS parent-instance navigation climbs through three cross-file levels and stops at the top');

  const routePin = (gid: number, edge: 'left' | 'right'): DiagramPin => ({
    id: `route-pin-${gid}`,
    members: [{ gid, name: 'P', direction: PortDirection.OUTPUT, msb: 0, lsb: 0 }],
    autoName: 'P',
    spots: { [PortDirection.OUTPUT]: { edge, pos: 40 } },
  });
  const routeBlock = (
    moduleId: number, parentId: number | null, x: number, y: number, gid: number,
    edge: 'left' | 'right',
  ): DiagramBlock => ({
    moduleId, parentId, x, y, w: 260, h: 190,
    labelDx: 0, labelDy: 0, pins: [routePin(gid, edge)], hiddenPins: [], groupRoot: 0,
  });
  const deepRouteBlocks = [
    routeBlock(801, null, 0, 0, 101, 'left'),
    routeBlock(802, 801, 110, 70, 202, 'left'),
    routeBlock(803, 802, 190, 130, 303, 'right'),
  ];
  const routeConnection = (signalGlobalId: number, moduleId: number) => ({
    signalGlobalId, moduleId, line: 1, kind: 0, edgeTriggered: false, origin: 'own' as const,
  });
  const routeCache: ConnCache = new Map([
    [303, { drivers: [], loads: [routeConnection(202, 802)] }],
    [202, { drivers: [], loads: [routeConnection(101, 801)] }],
  ]);
  const deepWires = computeWires(deepRouteBlocks, routeCache);
  assert(deepWires.length === 2 && deepWires.every(wire => wire.fromStub && !wire.toStub),
    'deep child-to-ancestor connections must mark only the child endpoint as an outward stub');
  const deepRoutes = createdWireRoutes([], null, deepRouteBlocks, null, routeCache, {});
  const deepRects = computeRects(deepRouteBlocks);
  const deepBlockMap = new Map(deepRouteBlocks.map(block => [block.moduleId, block]));
  for (const wire of deepWires) {
    const endpoints = wireEndpointsFor(wire, deepBlockMap, deepRects);
    const route = deepRoutes[wire.id];
    assert(!!endpoints && !!route, `created route missing for deep wire ${wire.id}`);
    assert(samePoint(route[route.length - 1], endpoints.b),
      `inner endpoint on ${wire.id} has an unwanted creation-time clearance stub`);
  }
  passed.push('PASS created routes preserve direct inner endpoints across deep hierarchy segments');

  let reactRoot: ReturnType<typeof createRoot> | null = null;
  try {
    const instanceIds = [...instanceIdByName.values(), userInstanceId];
    await resolveDiagramSymbols(instanceIds);
    const expectedKinds: Record<string, string> = { BUF: 'buffer', NOT: 'inverter' };
    for (const name of cellNames) {
      const moduleId = instanceIdByName.get(name)!;
      assert(diagramSymbolForModule(moduleId)?.kind === (expectedKinds[name] ?? name.toLowerCase()),
        `${instanceNames[cellNames.indexOf(name)]} did not resolve from its definition module`);
    }
    assert(diagramSymbolForModule(userInstanceId) === null,
      'same-named user NAND module was recognized from its instance');
    passed.push('PASS KDB resolver identifies cells from verified definitions, not instance names');
    const nandDefinitionId = definitionIdByName.get('NAND')!;
    const originalNandDefinition = moduleMap.get(nandDefinitionId)!;
    moduleMap.set(nandDefinitionId, makeModule('NAND', false, 0, 2));
    await resolveDiagramSymbols([instanceIdByName.get('NAND')!]);
    assert(diagramSymbolForModule(instanceIdByName.get('NAND')!) === null,
      'rebuilt KDB reused a stale symbol match from the previous definition');
    moduleMap.set(nandDefinitionId, originalNandDefinition);
    assert(diagramSymbolForModule(instanceIdByName.get('NAND')!)?.kind === 'nand',
      'restoring the earlier definition did not restore its symbol match');
    passed.push('PASS reusing a KDB identifier with a new definition does not reuse stale symbol identity');

    let gid = 1000;
    const blocks: DiagramBlock[] = [];
    const pinByBlockAndName = new Map<string, DiagramPin>();
    const allCells = [...cellNames, 'NAND_USER'];
    const allInstanceIds = [...instanceIdByName.values(), userInstanceId];
    allCells.forEach((cell, index) => {
      const defName = cell === 'NAND_USER' ? 'NAND' : cell;
      const moduleId = allInstanceIds[index];
      const defs = portsFor(defName);
      const pins = defs.map(port => {
        const pin: DiagramPin = {
          id: `pin-${moduleId}-${port.name}`,
          members: [{ gid: gid++, name: port.name, direction: port.direction, msb: 0, lsb: 0 }],
          autoName: port.name,
          spots: { [port.direction]: { edge: 'left', pos: 0.5 } },
        };
        pinByBlockAndName.set(`${moduleId}:${port.name}`, pin);
        return pin;
      });
      blocks.push({
        moduleId,
        x: 24 + index * 190,
        y: 48 + (index % 2) * 165,
        w: 300,
        h: 280,
        labelDx: 0,
        labelDy: 0,
        pins,
        hiddenPins: [],
        parentId: null,
        groupRoot: moduleId,
      });
    });

    const wires: DiagramWire[] = [];
    let wireSeq = 0;
    const outputFor = (moduleId: number, cell: string) => {
      const outputName = cell === 'DFF' || cell === 'DFFSR' ? 'Q' : 'Y';
      return pinByBlockAndName.get(`${moduleId}:${outputName}`)!;
    };
    const inputNamesFor = (cell: string) => portsFor(cell === 'NAND_USER' ? 'NAND' : cell)
      .filter(port => port.direction === PortDirection.INPUT).map(port => port.name);
    // Connect every output on a symbol and every named input to exercise the shared anchors.
    for (let index = 0; index < cellNames.length; index++) {
      const sourceId = allInstanceIds[index];
      const sourcePin = outputFor(sourceId, cellNames[index]);
      const targetIndex = (index + 1) % cellNames.length;
      const targetId = allInstanceIds[targetIndex];
      const targetInput = inputNamesFor(cellNames[targetIndex])[0];
      const targetPin = pinByBlockAndName.get(`${targetId}:${targetInput}`)!;
      wires.push({
        id: `output-${wireSeq++}`, fromGid: sourcePin.members[0].gid, toGid: targetPin.members[0].gid,
        fromBlock: sourceId, fromPin: sourcePin.id, fromDir: PortDirection.OUTPUT,
        toBlock: targetId, toPin: targetPin.id, toDir: PortDirection.INPUT, netName: null,
      });
    }
    const bufId = instanceIdByName.get('BUF')!;
    const bufY = outputFor(bufId, 'BUF');
    for (let index = 0; index < cellNames.length; index++) {
      const targetId = allInstanceIds[index];
      for (const inputName of inputNamesFor(cellNames[index])) {
        const targetPin = pinByBlockAndName.get(`${targetId}:${inputName}`)!;
        wires.push({
          id: `input-${wireSeq++}`, fromGid: bufY.members[0].gid, toGid: targetPin.members[0].gid,
          fromBlock: bufId, fromPin: bufY.id, fromDir: PortDirection.OUTPUT,
          toBlock: targetId, toPin: targetPin.id, toDir: PortDirection.INPUT, netName: null,
        });
      }
    }

    const state: DiagramState = {
      ...EMPTY_DIAGRAM,
      blocks,
      seedModuleId: blocks[0].moduleId,
      shownConns: [],
      blockStyles: { [bufId]: { pattern: 'dashed' } },
      wireRoutes: { [wires[0].id]: [{ x: 555, y: 265 }] },
    };
    const byId = new Map(blocks.map(block => [block.moduleId, block]));
    const rects = computeRects(blocks);
    for (const block of blocks.slice(0, cellNames.length)) {
      const symbol = diagramSymbolForModule(block.moduleId)!;
      const rect = rects.get(block.moduleId)!;
      assert(rect.w === symbol.width && rect.h === symbol.height,
        `${symbol.kind} retained user-resized geometry rather than fixed symbol dimensions`);
    }
    for (const wire of wires) {
      const endpoints = wireEndpointsFor(wire, byId, rects);
      assert(!!endpoints, `wire ${wire.id} had no endpoints`);
      const fromBlock = blocks.find(block => block.moduleId === wire.fromBlock)!;
      const toBlock = blocks.find(block => block.moduleId === wire.toBlock)!;
      const fromMember = fromBlock.pins.find(pin => pin.id === wire.fromPin)!.members[0];
      const toMember = toBlock.pins.find(pin => pin.id === wire.toPin)!.members[0];
      const fromDescriptor = diagramSymbolForModule(wire.fromBlock)!;
      const toDescriptor = diagramSymbolForModule(wire.toBlock);
      const fromAnchor = fromDescriptor.ports[fromMember.name];
      const toAnchor = toDescriptor?.ports[toMember.name];
      assert(!!endpoints && samePoint(endpoints.a, { x: rects.get(wire.fromBlock)!.x + fromAnchor.x, y: rects.get(wire.fromBlock)!.y + fromAnchor.y }),
        `${wire.id} source endpoint disagrees with named anchor ${fromMember.name}`);
      if (toAnchor) {
        assert(samePoint(endpoints.b, { x: rects.get(wire.toBlock)!.x + toAnchor.x, y: rects.get(wire.toBlock)!.y + toAnchor.y }),
          `${wire.id} target endpoint disagrees with named anchor ${toMember.name}`);
      }
    }
    passed.push('PASS all six output and named input ports route to descriptor anchors; saved width/height cannot resize symbols');

    const nand = blocks.find(block => block.moduleId === instanceIdByName.get('NAND'))!;
    const generic = blocks.find(block => block.moduleId === userInstanceId)!;
    const aPin = nand.pins.find(pin => pin.autoName === 'A')!;
    const bPin = nand.pins.find(pin => pin.autoName === 'B')!;
    const mergedNand: DiagramBlock = { ...nand, pins: [{ ...aPin, members: [...aPin.members, ...bPin.members] }] };
    const genericPin: DiagramPin = {
      id: 'merged-source', autoName: 'source', spots: { [PortDirection.OUTPUT]: { edge: 'right', pos: 20 } },
      members: [
        { gid: 50001, name: 'out1', direction: PortDirection.OUTPUT, msb: 0, lsb: 0 },
        { gid: 50002, name: 'out2', direction: PortDirection.OUTPUT, msb: 0, lsb: 0 },
      ],
    };
    const mergedGeneric: DiagramBlock = { ...generic, pins: [genericPin] };
    const connection = (signalGlobalId: number, moduleId: number) => ({
      signalGlobalId, moduleId, line: 0, kind: 0, edgeTriggered: false, origin: 'own' as const,
    });
    const cache: ConnCache = new Map([
      [50001, { drivers: [], loads: [connection(aPin.members[0].gid, nand.moduleId)] }],
      [50002, { drivers: [], loads: [connection(bPin.members[0].gid, nand.moduleId)] }],
      [aPin.members[0].gid, { drivers: [connection(50001, generic.moduleId)], loads: [] }],
      [bPin.members[0].gid, { drivers: [connection(50002, generic.moduleId)], loads: [] }],
    ]);
    const mergedBlocks = [mergedGeneric, mergedNand];
    const mergedWires = computeWires(mergedBlocks, cache, null);
    assert(mergedWires.length === 2, 'merged saved pin incorrectly collapsed distinct named CMOS ports into one bus wire');
    const mergedRects = computeRects(mergedBlocks);
    const mergedById = new Map(mergedBlocks.map(block => [block.moduleId, block]));
    const nandAnchorYs = mergedWires.map(wire => {
      const endpoint = wireEndpointsFor(wire, mergedById, mergedRects)!;
      return wire.fromBlock === nand.moduleId ? endpoint.a.y : endpoint.b.y;
    }).sort((a, b) => a - b);
    const nandSymbol = diagramSymbolForModule(nand.moduleId)!;
    assert(JSON.stringify(nandAnchorYs) === JSON.stringify([
      nand.y + nandSymbol.ports.A.y, nand.y + nandSymbol.ports.B.y,
    ].sort((a, b) => a - b)), 'merged saved pin sent A and B wires to the wrong anchors');
    passed.push('PASS merged saved pins retain separate A and B wires and distinct symbol anchors');

    const restored: DiagramState = JSON.parse(JSON.stringify(state)) as DiagramState;
    await resolveDiagramSymbols(restored.blocks.map(block => block.moduleId));
    const restoredRects = computeRects(restored.blocks);
    for (const wire of wires) {
      const before = wireEndpointsFor(wire, byId, rects)!;
      const after = wireEndpointsFor(wire, new Map(restored.blocks.map(block => [block.moduleId, block])), restoredRects)!;
      assert(samePoint(before.a, after.a) && samePoint(before.b, after.b),
        `endpoint moved after saved-state reload for ${wire.id}`);
    }
    const moved: DiagramState = {
      ...restored,
      blocks: restored.blocks.map((block, index) => ({ ...block, x: block.x + 17 + index, y: block.y - 23 - index })),
    };
    const movedRects = computeRects(moved.blocks);
    const movedById = new Map(moved.blocks.map(block => [block.moduleId, block]));
    for (const wire of wires) {
      const oldEp = wireEndpointsFor(wire, new Map(restored.blocks.map(block => [block.moduleId, block])), restoredRects)!;
      const newEp = wireEndpointsFor(wire, movedById, movedRects)!;
      const fromDelta = moved.blocks.find(block => block.moduleId === wire.fromBlock)!;
      const fromOld = restored.blocks.find(block => block.moduleId === wire.fromBlock)!;
      const toDelta = moved.blocks.find(block => block.moduleId === wire.toBlock)!;
      const toOld = restored.blocks.find(block => block.moduleId === wire.toBlock)!;
      assert(samePoint(newEp.a, { x: oldEp.a.x + fromDelta.x - fromOld.x, y: oldEp.a.y + fromDelta.y - fromOld.y }),
        `source anchor did not follow moved cell for ${wire.id}`);
      assert(samePoint(newEp.b, { x: oldEp.b.x + toDelta.x - toOld.x, y: oldEp.b.y + toDelta.y - toOld.y }),
        `target anchor did not follow moved cell for ${wire.id}`);
    }
    const firstEp = wireEndpointsFor(wires[0], byId, rects)!;
    const routed = routedPoints(firstEp.a, firstEp.aEdge, firstEp.b, firstEp.bEdge, [{ x: 555, y: 265 }]);
    assert(samePoint(routed[0], firstEp.a) && samePoint(routed[routed.length - 1], firstEp.b),
      'orthogonal route did not retain its fixed symbol endpoints');
    passed.push('PASS endpoints remain stable after JSON reload and translate with moved instances; routed paths keep their anchors');

    const svg = await buildDiagramSvg(state, wires);
    assert(svg.includes('stroke-dasharray="6 4"'), 'SVG omitted dashed symbol style');
    for (const name of instanceNames) assert(svg.includes(`>${name}</text>`), `SVG omitted instance label ${name}`);
    assert(svg.includes('NAND_user'), 'SVG omitted generic colliding-module instance');
    assert((svg.match(/rx="6"/g) ?? []).length === 1, 'SVG did not preserve generic fallback for the colliding module');
    for (const block of blocks.slice(0, cellNames.length)) {
      const symbol = diagramSymbolForModule(block.moduleId)!;
      const rect = rects.get(block.moduleId)!;
      for (const port of Object.values(symbol.ports)) {
        assert(svg.includes(`cx="${rect.x + port.x}" cy="${rect.y + port.y}"`),
          `${symbol.kind} SVG omitted a named fixed-port point`);
      }
    }
    const drawio = await buildDiagramDrawio(state, wires);
    assert(decodeURIComponent(drawio).includes('stroke-dasharray="6 4"'), 'draw.io omitted dashed symbol style');
    assert((drawio.match(/shape=image;/g) ?? []).length === 6, 'draw.io export did not render all six symbols as SVG images');
    assert(drawio.includes('NAND_user'), 'draw.io export omitted generic colliding-module instance');
    for (const wire of wires) {
      const block = blocks.find(candidate => candidate.moduleId === wire.toBlock)!;
      const member = block.pins.find(pin => pin.id === wire.toPin)!.members[0];
      const symbol = diagramSymbolForModule(wire.toBlock);
      if (!symbol) continue;
      const anchor = symbol.ports[member.name];
      const expected = `entryX=${anchor.x / symbol.width};entryY=${anchor.y / symbol.height};entryPerimeter=0;`;
      assert(drawio.includes(expected), `draw.io wire lost ${member.name} entry anchor`);
    }
    passed.push('PASS SVG and draw.io export preserve symbols, names, fixed points, and per-wire named entry anchors');

    const uiWire = wires[0];
    // Isolate the component's module-level wire cache from the earlier model
    // checks, which deliberately queried the original empty KDB connection API.
    kdbManager.getCurrentKdbId = () => `${kdbId}-ui`;
    kdbManager.getSignalConnections = async gid => {
      if (gid === uiWire.fromGid) {
        return { drivers: [], loads: [connection(uiWire.toGid, uiWire.toBlock)] };
      }
      if (gid === uiWire.toGid) {
        return { drivers: [connection(uiWire.fromGid, uiWire.fromBlock)], loads: [] };
      }
      return { drivers: [], loads: [] };
    };
    const uiState: DiagramState = { ...state, shownConns: [connPairKey(uiWire.fromGid, uiWire.toGid)] };
    reactRoot = createRoot(rootElement);
    let latestState = uiState;
    const renderUi = () => reactRoot!.render(
      <BlockDiagramWindow
        storeKey="diagram-symbol-integration"
        state={uiState}
        onChange={next => { latestState = next; }}
        selectedModuleId={null}
        onReseed={() => undefined}
        onMessage={() => undefined}
        onBlockDoubleClick={() => undefined}
      />,
    );
    renderUi();
    await new Promise(resolve => setTimeout(resolve, 100));
    const wireHit = rootElement.querySelector<SVGPathElement>('.wire-hit');
    assert(!!wireHit, 'rendered canvas did not expose the expected wire');
    wireHit.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
    await new Promise(resolve => setTimeout(resolve, 0));
    assert(wireHit.previousElementSibling?.getAttribute('stroke') === '#58a6ff',
      'clicking a wire attached to symbol ports did not select it');
    const portGroup = rootElement.querySelector<SVGGElement>('g[data-symbol-port="A"]');
    assert(!!portGroup, 'rendered canvas did not expose a fixed named port');
    portGroup.querySelector('text')?.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
    await new Promise(resolve => setTimeout(resolve, 0));
    assert(portGroup.querySelector('text')?.getAttribute('fill') === '#58a6ff',
      'clicking a symbol pin did not select it');
    assert(rootElement.querySelectorAll('.resize-handle').length === 0,
      'recognized symbols exposed resize handles after selection');
    const beforePins = JSON.stringify(latestState.blocks.map(block => block.pins));
    const circle = portGroup.querySelector('circle');
    circle?.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, cancelable: true, pointerId: 1, clientX: 80, clientY: 80 }));
    rootElement.querySelector('svg')?.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, cancelable: true, pointerId: 1, clientX: 160, clientY: 120 }));
    const afterPins = JSON.stringify(latestState.blocks.map(block => block.pins));
    assert(beforePins === afterPins, 'dragging a fixed symbol port changed saved pin spots');
    passed.push('PASS browser wire and symbol-port selection works; symbol resizing and port dragging remain disabled');

    const portCount = rootElement.querySelectorAll('[data-symbol-port]').length;
    moduleMap.set(nandDefinitionId, makeModule('NAND', false, 0, 2));
    generation++;
    renderUi();
    await new Promise(resolve => setTimeout(resolve, 100));
    assert(rootElement.querySelectorAll('[data-symbol-port]').length === portCount - 3,
      'mounted diagram did not fall back to a generic block after same-ID KDB replacement');
    moduleMap.set(nandDefinitionId, makeModule('NAND', false, 0, 1));
    generation++;
    renderUi();
    await new Promise(resolve => setTimeout(resolve, 100));
    assert(rootElement.querySelectorAll('[data-symbol-port]').length === portCount,
      'mounted diagram did not restore symbols after same-ID KDB replacement');
    passed.push('PASS mounted diagram refreshes symbols after same-ID KDB replacement');
    reactRoot.unmount();
    reactRoot = null;
  } finally {
    reactRoot?.unmount();
    kdbManager.getCurrentKdbId = originals.getCurrentKdbId;
    kdbManager.getModuleGeneration = originals.getModuleGeneration;
    kdbManager.getModuleById = originals.getModuleById;
    kdbManager.getSignalDefs = originals.getSignalDefs;
    kdbManager.getFileInfo = originals.getFileInfo;
    kdbManager.getSourceFileContent = originals.getSourceFileContent;
    kdbManager.getSignalConnections = originals.getSignalConnections;
  }

  output.textContent = passed.join('\n');
  document.body.dataset.status = 'passed';
}

void run().catch(error => {
  output.textContent = `FAIL ${error instanceof Error ? error.stack || error.message : String(error)}`;
  document.body.dataset.status = 'failed';
});
