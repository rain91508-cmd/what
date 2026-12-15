import { PortDirection, SignalType, type Module, type SignalDef } from '../types/kdb';
import { kdbManager, type SignalConnection } from '../modules/knowledge/kdbManager';
import cmosSource from '../../../examples/synth-gates/cmos_cells.v?raw';
import { clearCompatibleConnectionCache, getCompatibleSignalConnections, maskVerilog, parseSimpleNamedBindings } from '../modules/diagram/diagramConnectionCompatibility';
import { defsOf, getConnections, type ConnCache } from '../modules/diagram/diagramModel';

const output = document.querySelector<HTMLElement>('#results')!;
function assert(value: unknown, message: string): asserts value { if (!value) throw new Error(message); }
function defs(names: string[], outputName?: string): SignalDef[] {
  return names.map(name => ({ name, type: SignalType.WIRE,
    direction: name === outputName ? PortDirection.OUTPUT : PortDirection.INPUT, msb: 0, lsb: 0 }));
}
function edge(signalGlobalId: number, moduleId: number, origin: 'own' | 'def' = 'own', line = 1) {
  return { signalGlobalId, moduleId, line, kind: 4, edgeTriggered: false, origin } as const;
}

async function run(): Promise<void> {
  assert(parseSimpleNamedBindings('.Q(sec[0]), .C(clk), .S(1\'b0)')?.length === 2, 'safe constant binding was not ignored');
  assert(parseSimpleNamedBindings('.Q(sec[0]), sec[1]') === null, 'positional binding was accepted');
  assert(parseSimpleNamedBindings('.Q(sec[a+b])') === null, 'complex signal expression was accepted');
  assert(parseSimpleNamedBindings('.Q(a), .Q(b)') === null, 'duplicate named binding was accepted');
  assert(parseSimpleNamedBindings('.Q(a), .C(a+b)') === null, 'unsafe expression was accepted');
  assert(parseSimpleNamedBindings('.Q(a[8:0])')?.[0].msb === 8, 'part-select was not parsed');
  const quoted = '"first\\\nsecond"\nmodule root;';
  const masked = maskVerilog(quoted);
  assert(masked.length === quoted.length && [...masked.matchAll(/\n/g)].map(m => m.index).join(',')
    === [...quoted.matchAll(/\n/g)].map(m => m.index).join(','), 'masking escaped newline shifted source locations');

  const originals = {
    getCurrentKdbId: kdbManager.getCurrentKdbId, getModuleGeneration: kdbManager.getModuleGeneration,
    getModuleById: kdbManager.getModuleById, getSignalDefs: kdbManager.getSignalDefs,
    getFileInfo: kdbManager.getFileInfo, getSourceFileContent: kdbManager.getSourceFileContent,
    getSignalConnections: kdbManager.getSignalConnections, getSignalParentModuleId: kdbManager.getSignalParentModuleId,
    getSignalInstByGlobalId: kdbManager.getSignalInstByGlobalId,
  };
  const rootSource = `module root;\n  // DFFSR fake (.Q(wrong), .C(clk), .D(d));\n  DFFSR ff (.Q(sec[0]), .C(clk), .D(d), .S(1'b0), .R(1'b0));\nendmodule`;
  const wrongSource = `module root;\n  DFFSR ff (.Q(sec), .C(clk), .D(d), .S(1'b0), .R(1'b0));\nendmodule`;
  const moduleMap = new Map<number, Module>([
    [1, { name: 'root', parentModuleId: 0, definition: { fileId: 2, startLine: 1, endLine: 4 }, signalDefs: [], isInstance: false, childModuleIds: [2], defModuleId: 0, signalInstsStartId: 10 }],
    [2, { name: 'root_i', parentModuleId: 1, definition: { fileId: 3, startLine: 1, endLine: 1 }, signalDefs: [], isInstance: true, childModuleIds: [3], defModuleId: 1, signalInstsStartId: 10 }],
    [3, { name: 'ff', parentModuleId: 2, definition: { fileId: 2, startLine: 3, endLine: 3 }, signalDefs: [], isInstance: true, childModuleIds: [], defModuleId: 4, signalInstsStartId: 20 }],
    [4, { name: 'DFFSR', parentModuleId: 0, definition: { fileId: 1, startLine: 32, endLine: 42 }, signalDefs: [], isInstance: false, childModuleIds: [], defModuleId: 0, signalInstsStartId: 30 }],
  ]);
  const rootDefs = defs(['clk', 'd', 'sec'], 'never');
  const childDefs: SignalDef[] = [
    ...defs(['C', 'D', 'S', 'R']),
    { name: 'Q', type: SignalType.WIRE, direction: PortDirection.OUTPUT, msb: 0, lsb: 0 },
  ];
  let generation = 1;
  let source = rootSource;
  let kdbId = 'compat-kdb';
  let includeSerialized = false;
  let wrongOwner = false;
  let cacheProbeDefs: SignalDef[] = [];
  let cacheProbeConnections: { drivers: SignalConnection[]; loads: SignalConnection[] } = { drivers: [], loads: [] };
  let cacheProbeReads = 0;
  kdbManager.getCurrentKdbId = () => kdbId;
  kdbManager.getModuleGeneration = () => generation;
  kdbManager.getModuleById = id => moduleMap.get(id) ?? null;
  kdbManager.getSignalDefs = async id => id === 9000 ? cacheProbeDefs : id === 4 ? childDefs : rootDefs;
  kdbManager.getFileInfo = async id => id === 1 ? { id, path: 'examples/synth-gates/cmos_cells.v', name: 'cmos_cells.v', fullName: 'cmos_cells.v' } : null;
  kdbManager.getSourceFileContent = async id => id === 1 ? cmosSource : id === 2 ? source : null;
  kdbManager.getSignalConnections = async gid => {
    if (gid === 9000) { cacheProbeReads++; return cacheProbeConnections; }
    return gid === 12 && includeSerialized
      ? { drivers: [edge(24, 3, 'own', 999)], loads: [] } : { drivers: [], loads: [] };
  };
  kdbManager.getSignalParentModuleId = gid => gid >= 20 && gid < 25 ? 3 : 2;
  kdbManager.getSignalInstByGlobalId = gid => ({ msb: gid === 12 ? 5 : 0, lsb: 0, parentModuleId: wrongOwner && gid === 24 ? 9 : gid >= 20 ? 3 : 2, driverLocations: [] });
  try {
    cacheProbeDefs = defs(['before_reload']);
    assert((await defsOf(9000))[0]?.name === 'before_reload', 'signal-definition cache probe did not prime');
    cacheProbeDefs = defs(['after_reload']);
    generation++;
    assert((await defsOf(9000))[0]?.name === 'after_reload', 'signal definitions remained cached across KDB generations');
    const diagramCache: ConnCache = new Map();
    cacheProbeConnections = { drivers: [edge(9001, 2)], loads: [] };
    assert((await getConnections(9000, diagramCache)).drivers[0]?.signalGlobalId === 9001,
      'connection cache probe did not prime');
    const readsBeforeReload = cacheProbeReads;
    cacheProbeConnections = { drivers: [], loads: [edge(9002, 3)] };
    generation++;
    const reloadedConnections = await getConnections(9000, diagramCache);
    assert(cacheProbeReads === readsBeforeReload + 1 && reloadedConnections.loads[0]?.signalGlobalId === 9002,
      'diagram connections remained cached across KDB generations');

    clearCompatibleConnectionCache();
    const parent = await getCompatibleSignalConnections(12);
    assert(parent.drivers.length === 1 && parent.drivers[0].signalGlobalId === 24, 'parent output did not recover a driver');
    assert(parent.loads.length === 0, 'parent output was incorrectly placed in loads');
    const child = await getCompatibleSignalConnections(24);
    assert(child.loads.some(c => c.signalGlobalId === 12 && c.moduleId === 2), 'child output did not recover its parent load');
    assert(child.drivers.length === 0, 'child output was incorrectly placed in drivers');
    assert((await getCompatibleSignalConnections(10)).loads.some(c => c.signalGlobalId === 20), 'parent clock did not recover its input load');
    assert((await getCompatibleSignalConnections(20)).drivers.some(c => c.signalGlobalId === 10), 'child input did not recover its parent driver');
    assert((await getCompatibleSignalConnections(13)).drivers.length === 0, 'unrelated parent signal falsely matched');
    includeSerialized = true;
    assert((await getCompatibleSignalConnections(12)).drivers.length === 1, 'serialized and recovered edges were duplicated');
    includeSerialized = false;

    source = wrongSource;
    generation++;
    clearCompatibleConnectionCache();
    assert((await getCompatibleSignalConnections(12)).drivers.length === 0, 'wrong source line falsely matched');
    source = rootSource.replace('sec[0]', 'sec[6]');
    generation++;
    assert((await getCompatibleSignalConnections(12)).drivers.length === 0, 'out-of-bounds bit falsely matched');
    source = rootSource.replace('sec[0]', 'sec');
    generation++;
    assert((await getCompatibleSignalConnections(12)).drivers.length === 0, 'width-mismatched binding falsely matched');
    source = rootSource.replace('sec[0]', 'sec[1:0]');
    generation++;
    assert((await getCompatibleSignalConnections(12)).drivers.length === 0, 'width-mismatched part-select falsely matched');
    source = rootSource.replace('DFFSR ff (', 'DFFSR other (');
    generation++;
    assert((await getCompatibleSignalConnections(12)).drivers.length === 0, 'different instance name falsely matched');
    source = rootSource.replace('  DFFSR ff (', '  DFFSR ff (.Q(sec[0])); DFFSR ff (');
    generation++;
    assert((await getCompatibleSignalConnections(12)).drivers.length === 0, 'ambiguous instance site falsely matched');
    source = rootSource;
    wrongOwner = true;
    generation++;
    assert((await getCompatibleSignalConnections(12)).drivers.length === 0, 'signal with another owner falsely matched');
    wrongOwner = false;
    childDefs[4].direction = PortDirection.INPUT;
    generation++;
    assert((await getCompatibleSignalConnections(12)).drivers.length === 0, 'incompatible CMOS port contract falsely matched');
    childDefs[4].direction = PortDirection.OUTPUT;
    source = rootSource;
    generation++;
    assert((await getCompatibleSignalConnections(12)).drivers.length === 1, 'same-ID generation reload reused stale rejection/cache');
    kdbId = 'replacement-kdb';
    generation++;
    const stale = getCompatibleSignalConnections(12);
    generation++;
    assert((await stale).drivers.length === 0, 'generation change returned stale recovered edges');
    output.textContent = 'PASS nested instance recovery, direction placement, masked parsing, source/range negatives, pair dedup, and generation-safe reload';
    document.body.dataset.status = 'passed';
  } finally {
    kdbManager.getCurrentKdbId = originals.getCurrentKdbId;
    kdbManager.getModuleGeneration = originals.getModuleGeneration;
    kdbManager.getModuleById = originals.getModuleById;
    kdbManager.getSignalDefs = originals.getSignalDefs;
    kdbManager.getFileInfo = originals.getFileInfo;
    kdbManager.getSourceFileContent = originals.getSourceFileContent;
    kdbManager.getSignalConnections = originals.getSignalConnections;
    kdbManager.getSignalParentModuleId = originals.getSignalParentModuleId;
    kdbManager.getSignalInstByGlobalId = originals.getSignalInstByGlobalId;
  }
}
void run().catch(error => { output.textContent = `FAIL ${error instanceof Error ? error.stack || error.message : String(error)}`; document.body.dataset.status = 'failed'; });
