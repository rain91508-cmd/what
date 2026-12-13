import * as projectService from '../modules/sim/projectService';
import * as store from '../modules/sim/projectStore';
import * as shellService from '../modules/shell/shellService';
import { buildYosysGateScript } from '../modules/sim/yosysGates';
import libertyText from '../../../examples/synth-gates/cmos_cells.lib?raw';
import cellModelsText from '../../../examples/synth-gates/cmos_cells.v?raw';
import combText from '../../../examples/synth-gates/comb.v?raw';
import seqText from '../../../examples/synth-gates/seq.v?raw';
import metaText from '../../../examples/synth-gates/meta.v?raw';
import logicModeText from '../../../examples/synth-gates/include/logic_mode.vh?raw';
import synthMakefileText from '../../../examples/synth-gates/Makefile?raw';
import synthScriptText from '../../../examples/synth-gates/synth-gates.ys?raw';

const output = document.querySelector<HTMLElement>('#results')!;
const cases: string[] = [];

function line(text: string): void {
  output.textContent += `${text}\n`;
}

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

async function runMake(projectName: string, liberty = 'cmos_cells.lib'): Promise<{ code: number; output: string }> {
  const makefile = [
    '.PHONY: synth-gates',
    'synth-gates:',
    '\techo before > build/synth-order.txt',
    `\t__what_yosys_synth_gates ${liberty} cmos_cells.v`,
    '\techo after >> build/synth-order.txt',
    '',
  ].join('\n');
  await store.writeProjectFile(projectName, 'Makefile', makefile);
  const start = shellService.getScrollback().length;
  const code = await shellService.runLine('make synth-gates');
  return { code, output: shellService.getScrollback().slice(start) };
}

async function run(): Promise<void> {
  const projectName = `Yosys integration ${Date.now()}`;
  try {
    const script = buildYosysGateScript({
      top: 'meta_top',
      generation: '2012',
      defines: ['SYNTH_TEST=1'],
      includeDirs: ['include/common'],
      sources: ['src/first.sv', 'src/second.sv'],
      liberty: 'demo.lib',
      cellModels: 'cells.v',
      output: 'build/netlist.v',
    });
    assert(script.includes('read_verilog -sv -DSYNTH_TEST=1 -Iinclude/common "src/first.sv" "src/second.sv"'), 'flow omitted language, defines, include path or ordered source files');
    assert(script.includes('hierarchy -check -top meta_top') && script.includes('read_verilog -lib "cells.v"'), 'flow omitted the top or Verilog cell models');
    assert(script.indexOf('dfflibmap -liberty "demo.lib"') < script.indexOf('abc -liberty "demo.lib"'), 'flow does not apply sequential mapping before ABC mapping');
    cases.push('PASS flow builder preserves source order, top, language, defines, include paths and Liberty mapping stages');

    const manifest = await store.createProject(projectName, 'browser integration test');
    manifest.top = 'comb_top';
    manifest.generation = '2005';
    manifest.files = ['comb.v'];
    await store.saveManifest(projectName, manifest);
    await store.writeProjectFile(projectName, 'src/comb.v', combText);
    await store.writeProjectFile(projectName, 'cmos_cells.lib', libertyText);
    await store.writeProjectFile(projectName, 'cmos_cells.v', cellModelsText);
    await projectService.enterProject(projectName);

    const directShellStart = shellService.getScrollback().length;
    let directShellCapture = '';
    const directShellCode = await shellService.runLine("printf 'direct-shell-output\\n'", text => { directShellCapture += text; });
    assert(directShellCode === 0, `direct Shell command exited ${directShellCode}`);
    assert(directShellCapture.includes('direct-shell-output') && shellService.getScrollback().slice(directShellStart).includes('direct-shell-output'), 'direct user Shell output was not retained in Shell');
    const flowShellStart = shellService.getScrollback().length;
    const flowHistoryStart = shellService.getHistory().length;
    let hiddenFlowCapture = '';
    const hiddenFlowCode = await shellService.runLine("printf 'toolbar-only-output\\n'", text => { hiddenFlowCapture += text; }, undefined, { showInShell: false });
    assert(hiddenFlowCode === 0 && hiddenFlowCapture.includes('toolbar-only-output'), 'programmatic flow output was not captured');
    assert(shellService.getScrollback().length === flowShellStart, 'programmatic flow output leaked into Shell scrollback');
    assert(shellService.getHistory().length === flowHistoryStart, 'programmatic flow command leaked into interactive Shell history');
    cases.push('PASS direct Shell output stays interactive; programmatic flow output is captured without changing Shell scrollback/history');
    const toolbarRunId = projectService.beginToolbarConsole(projectName, 'Toolbar flow test');
    assert(toolbarRunId !== null, 'toolbar flow Console run could not be created');
    projectService.appendToolbarConsole(projectName, toolbarRunId, { stream: 'stdout', text: 'toolbar output fixture' });
    assert(projectService.getCurrent()?.consoleLog.some(line => line.kind === 'toolbar' && line.runId === toolbarRunId && line.text === 'toolbar output fixture'), 'toolbar output was not stored as a Console log line');
    cases.push('PASS toolbar flow output is recorded as a toolbar-tagged Console run');

    const scriptOutputPath = 'build/cli-script-netlist.v';
    await store.writeProjectFile(projectName, 'cli-flow.ys', synthScriptText.replace('build/synth-gates.v', scriptOutputPath));
    let scriptOutput = '';
    const scriptCode = await shellService.runLine('yosys -s cli-flow.ys', text => { scriptOutput += text; });
    assert(scriptCode === 0, `yosys -s exited ${scriptCode}: ${scriptOutput}`);
    const scriptNetlist = await store.readProjectFile(projectName, scriptOutputPath);
    assert(!!scriptNetlist && /\b(NAND|NOR|NOT|BUF)\b/.test(scriptNetlist), 'yosys -s did not persist the script-selected output path');
    cases.push('PASS standard yosys -s executes a project .ys script and persists its custom output path');

    let missingScriptOutput = '';
    const missingScriptCode = await shellService.runLine('yosys -s missing-flow.ys', text => { missingScriptOutput += text; });
    assert(missingScriptCode !== 0, 'yosys -s unexpectedly succeeded when its script was missing');
    assert(/not found|no such|open|script/i.test(missingScriptOutput), 'missing-script failure did not reach the shell output');
    cases.push('PASS standard Yosys script errors return nonzero and surface their diagnostic');

    const inlineOutputPath = 'build/cli-inline-netlist.v';
    const inlineCommands = [
      'read_verilog -lib cmos_cells.v',
      'read_verilog src/comb.v',
      'hierarchy -check -top comb_top',
      'synth -top comb_top',
      'abc -liberty cmos_cells.lib',
      `write_verilog -noattr ${inlineOutputPath}`,
    ].join('; ');
    let inlineOutput = '';
    const inlineCode = await shellService.runLine(`yosys -p '${inlineCommands}'`, text => { inlineOutput += text; });
    assert(inlineCode === 0, `yosys -p exited ${inlineCode}: ${inlineOutput}`);
    const inlineNetlist = await store.readProjectFile(projectName, inlineOutputPath);
    assert(!!inlineNetlist && /\b(NAND|NOR|NOT|BUF)\b/.test(inlineNetlist), 'yosys -p did not persist its custom output path');
    cases.push('PASS standard yosys -p runs inline commands and persists generated files');

    await store.writeProjectFile(projectName, 'synth-gates.ys', synthScriptText);
    await store.writeProjectFile(projectName, 'Makefile', synthMakefileText);
    let makeYosysOutput = '';
    const makeYosysCode = await shellService.runLine('make synth-gates', text => { makeYosysOutput += text; });
    assert(makeYosysCode === 0, `standard Make Yosys recipe exited ${makeYosysCode}: ${makeYosysOutput}`);
    assert(makeYosysOutput.includes('yosys -s synth-gates.ys'), 'Make recipe did not invoke standard yosys -s syntax');
    assert(!!(await store.readArtifactText(projectName, 'synth-gates.v')), 'standard Make recipe did not persist build/synth-gates.v');
    assert(!(await store.listProjectTree(projectName)).some(entry => entry.path.startsWith('tmp/yosys-liberty-scl-cache/')), 'Yosys internal SCL cache was persisted into the project');
    cases.push('PASS standard yosys -s runs from a Make recipe and persists the example netlist');

    // The artifact watcher mirrors any shell-produced KDB to the canonical
    // build/design.kdb path. That mirror must not be interpreted as another
    // newly-built KDB on the following scan (the gate Compile race).
    await shellService.refreshProjectArtifacts();
    const adoptedKdbEvents: Uint8Array[] = [];
    const unsubscribeKdb = projectService.onEvent((event) => {
      if (event.type === 'kdbReady') adoptedKdbEvents.push(event.kdb.slice());
    });
    const gateKdbFixture = new Uint8Array([0x47, 0x41, 0x54, 0x45]);
    try {
      await store.writeArtifact(projectName, 'gates.kdb', gateKdbFixture);
      await shellService.refreshProjectArtifacts();
      await shellService.refreshProjectArtifacts();
    } finally {
      unsubscribeKdb();
    }
    assert(adoptedKdbEvents.length === 1, `one gate KDB artifact produced ${adoptedKdbEvents.length} KDB-ready events`);
    assert(adoptedKdbEvents[0].length === gateKdbFixture.length && adoptedKdbEvents[0].every((byte, index) => byte === gateKdbFixture[index]), 'the watcher did not report the generated gate KDB bytes');
    const canonicalKdb = await store.readArtifact(projectName, 'design.kdb');
    assert(!!canonicalKdb && canonicalKdb.length === gateKdbFixture.length && canonicalKdb.every((byte, index) => byte === gateKdbFixture[index]), 'the canonical KDB copy did not match the gate artifact');
    cases.push('PASS gate KDB adoption emits one registration event; its canonical copy is not re-imported');

    const laterEvents: Uint8Array[] = [];
    const unsubscribeLater = projectService.onEvent((event) => {
      if (event.type === 'kdbReady') laterEvents.push(event.kdb.slice());
    });
    try {
      const code = await shellService.runLine('printf GATE2 > build/gates.kdb', undefined, undefined, { adoptKdbArtifacts: false });
      assert(code === 0, `gate KDB fixture write failed with exit code ${code}`);
      await shellService.refreshProjectArtifacts();
      assert(laterEvents.length === 0, 'gate Compile emitted an automatic KDB registration');
      const preservedRtl = await store.readArtifact(projectName, 'design.kdb');
      assert(!!preservedRtl && preservedRtl.length === gateKdbFixture.length && preservedRtl.every((byte, index) => byte === gateKdbFixture[index]), 'gate Compile overwrote the canonical RTL KDB');
      await store.writeArtifact(projectName, 'design.kdb', new Uint8Array([0x52, 0x54, 0x4c]));
      await shellService.refreshProjectArtifacts();
      assert(Number(laterEvents.length) === 1 && new TextDecoder().decode(laterEvents[0]) === 'RTL', 'ordinary RTL KDB adoption did not emit exactly one event');
    } finally {
      unsubscribeLater();
    }
    cases.push('PASS gate Compile avoids automatic registration and preserves design.kdb; ordinary RTL adoption still works');

    const combinational = await runMake(projectName);
    assert(combinational.code === 0, `combinational Make synthesis exited ${combinational.code}: ${combinational.output}`);
    const combNetlist = await store.readArtifactText(projectName, 'synth-gates.v');
    assert(!!combNetlist, 'combinational netlist was not persisted in OPFS');
    assert(/\b(NAND|NOR|NOT|BUF)\b/.test(combNetlist), 'combinational netlist did not instantiate a CMOS library cell');
    const combOrder = await store.readProjectFile(projectName, 'build/synth-order.txt');
    assert(combOrder === 'before\nafter\n', `Make recipes ran out of order: ${JSON.stringify(combOrder)}`);
    cases.push('PASS combinational design maps to CMOS cells and build/synth-gates.v persists in OPFS');
    cases.push('PASS Make recipes preserve order across the asynchronous Yosys worker');

    const active = projectService.getCurrent()!;
    active.manifest.top = 'seq_top';
    active.manifest.files = ['seq.v'];
    await store.saveManifest(projectName, active.manifest);
    await store.writeProjectFile(projectName, 'src/seq.v', seqText);
    const sequential = await runMake(projectName);
    assert(sequential.code === 0, `sequential Make synthesis exited ${sequential.code}: ${sequential.output}`);
    const seqNetlist = await store.readArtifactText(projectName, 'synth-gates.v');
    assert(!!seqNetlist && /\bDFF\b/.test(seqNetlist), 'sequential netlist did not persist a mapped DFF');
    cases.push('PASS sequential design maps to DFF and persists in OPFS');

    active.manifest.top = 'meta_top';
    active.manifest.generation = '2012';
    active.manifest.defines = ['FROM_MANIFEST=1'];
    active.manifest.includeDirs = ['common'];
    active.manifest.includeFiles = [{ dir: 'common', name: 'logic_mode.vh' }];
    active.manifest.files = ['meta.v'];
    await store.saveManifest(projectName, active.manifest);
    await store.writeProjectFile(projectName, 'src/meta.v', metaText);
    await store.writeProjectFile(projectName, 'include/common/logic_mode.vh', logicModeText);
    const metadata = await runMake(projectName);
    assert(metadata.code === 0, `manifest language/define/include synthesis exited ${metadata.code}: ${metadata.output}`);
    const metadataNetlist = await store.readArtifactText(projectName, 'synth-gates.v');
    assert(!!metadataNetlist && /\bNAND\b/.test(metadataNetlist), 'manifest define/include was not applied to the design');
    assert(metadata.output.includes('-sv -DFROM_MANIFEST=1 -Iinclude/common'), 'manifest language, define or include path was omitted from the Yosys invocation');
    cases.push('PASS manifest SystemVerilog mode, define and nested include path reach synthesis');

    active.manifest.top = 'seq_top';
    active.manifest.generation = '2005';
    active.manifest.defines = [];
    active.manifest.includeDirs = [];
    active.manifest.includeFiles = [];
    active.manifest.files = ['seq.v'];
    await store.saveManifest(projectName, active.manifest);

    for (const target of ['compile', 'sim'] as const) {
      await store.deleteProjectFile(projectName, 'build/synth-gates.v');
      await store.writeProjectFile(projectName, 'Makefile', [
        `.PHONY: ${target}`,
        `${target}:`,
        '\techo before > build/synth-order.txt',
        '\t__what_yosys_synth_gates cmos_cells.lib cmos_cells.v',
        '\techo after >> build/synth-order.txt',
        '',
      ].join('\n'));
      if (target === 'sim') {
        assert(!shellService.isRunning(), 'Shell remained busy after the Compile cancellation test');
        assert(await shellService.hasMakeSimulationTarget(), `Simulate did not discover the generated Makefile target: ${JSON.stringify(await store.readProjectFile(projectName, 'Makefile'))}; open=${JSON.stringify(active.explorerFiles.find(file => file.path === 'Makefile')?.content)}`);
      }
      let interruptRequested = false;
      const consoleStart = active.consoleLog.length;
      const shellStart = shellService.getScrollback().length;
      const unsubscribe = projectService.subscribe(() => {
        const fresh = projectService.getCurrent()?.consoleLog.slice(consoleStart) ?? [];
        if (!interruptRequested && fresh.some(line => line.text.includes('[synth-gates] Yosys 0.66.1164'))) {
          interruptRequested = true;
          setTimeout(() => projectService.stopCurrent(), 20);
        }
      });
      const result = target === 'compile'
        ? await projectService.compile()
        : await projectService.simulate();
      unsubscribe();
      assert(interruptRequested, `${target} cancellation did not reach the async synthesis worker`);
      assert(result.error === 'stopped', `${target} cancellation returned ${JSON.stringify(result)}`);
      assert(await store.readProjectFile(projectName, 'build/synth-order.txt') === 'before\n', `${target} Make recipe continued after cancellation`);
      assert(await store.readArtifactText(projectName, 'synth-gates.v') === null, `${target} cancellation persisted a partial netlist`);
      assert(shellService.getScrollback().length === shellStart, `${target} button flow output leaked into Shell`);
      const consoleKind = target === 'sim' ? 'simulate' : 'compile';
      const currentAfterRun = projectService.getCurrent();
      const captured = currentAfterRun?.consoleLog.slice(consoleStart) ?? [];
      assert(captured.some(line => line.kind === consoleKind && line.text.includes('Yosys 0.66.1164')), `${target} button flow output was not captured in Console`);
    }
    cases.push('PASS Compile and Simulate button Make paths capture output in Console, stay out of Shell, and propagate cancellation');

    await store.deleteProjectFile(projectName, 'build/synth-gates.v');
    await store.writeProjectFile(projectName, 'Makefile', [
      '.PHONY: synth-gates',
      'synth-gates:',
      '\techo before > build/synth-order.txt',
      '\t__what_yosys_synth_gates cmos_cells.lib cmos_cells.v',
      '\techo after >> build/synth-order.txt',
      '',
    ].join('\n'));
    let interruptRequested = false;
    const unsubscribe = shellService.onOutput((text) => {
      if (!interruptRequested && text.includes('[synth-gates] Yosys 0.66.1164')) {
        interruptRequested = true;
        setTimeout(() => shellService.interrupt(), 20);
      }
    });
    const cancelledCode = await shellService.runLine('make synth-gates');
    unsubscribe();
    assert(interruptRequested, 'cancellation test did not reach the async synthesis worker');
    assert(cancelledCode === 130, `cancelled Make run returned ${cancelledCode}, expected 130`);
    const cancelledOrder = await store.readProjectFile(projectName, 'build/synth-order.txt');
    assert(cancelledOrder === 'before\n', `Make continued past cancellation: ${JSON.stringify(cancelledOrder)}`);
    assert(await store.readArtifactText(projectName, 'synth-gates.v') === null, 'cancelled synthesis persisted a partial netlist');
    cases.push('PASS interrupt cancels synthesis, stops later Make recipes and avoids a partial netlist');

    await store.writeProjectFile(projectName, 'cli-cancel.ys', synthScriptText.replace('build/synth-gates.v', 'build/cli-cancelled.v'));
    await store.writeProjectFile(projectName, 'Makefile', [
      '.PHONY: cli-cancel',
      'cli-cancel:',
      '\techo before > build/cli-cancel-order.txt',
      '\tyosys -s cli-cancel.ys',
      '\techo after >> build/cli-cancel-order.txt',
      '',
    ].join('\n'));
    let standardInterruptRequested = false;
    const unsubscribeStandard = shellService.onOutput((text) => {
      if (!standardInterruptRequested && text.includes('[yosys] Yosys 0.66.1164 — -s cli-cancel.ys')) {
        standardInterruptRequested = true;
        setTimeout(() => shellService.interrupt(), 20);
      }
    });
    const standardCancelledCode = await shellService.runLine('make cli-cancel');
    unsubscribeStandard();
    assert(standardInterruptRequested, 'standard CLI cancellation test did not reach the Yosys worker');
    assert(standardCancelledCode === 130, `cancelled standard Yosys Make run returned ${standardCancelledCode}, expected 130`);
    assert(await store.readProjectFile(projectName, 'build/cli-cancel-order.txt') === 'before\n', 'standard Yosys Make recipe continued after cancellation');
    assert(await store.readProjectFile(projectName, 'build/cli-cancelled.v') === null, 'cancelled standard Yosys run persisted a partial output');
    cases.push('PASS interrupt cancels standard yosys -s in Make and stops later recipes without persisting partial output');

    const missingLibrary = await runMake(projectName, 'missing.lib');
    assert(missingLibrary.code !== 0, 'missing Liberty file unexpectedly succeeded');
    assert(/missing Liberty library file/.test(missingLibrary.output), 'missing-library diagnostic was not reported');
    cases.push('PASS missing Liberty library returns a nonzero Make result with a clear diagnostic');

    active.manifest.top = 'unsupported_top';
    active.manifest.files = ['unsupported.v'];
    await store.saveManifest(projectName, active.manifest);
    await store.writeProjectFile(projectName, 'src/unsupported.v', [
      'module unsupported_top(input wire a, output wire y);',
      '  MISSING_CELL u0 (.A(a), .Y(y));',
      'endmodule',
      '',
    ].join('\n'));
    const unsupported = await runMake(projectName);
    assert(unsupported.code !== 0, 'design with an unsupported cell unexpectedly succeeded');
    assert(/ERROR:|not found|unknown module/i.test(unsupported.output), 'unsupported-cell failure was not reported by Yosys');
    cases.push('PASS unsupported cell is rejected and the Yosys diagnostic reaches Make output');
  } finally {
    await projectService.exitProject();
    await store.deleteProject(projectName).catch(() => undefined);
  }
  line(cases.join('\n'));
  document.body.dataset.status = 'passed';
}

void run().catch((error) => {
  line(`FAIL ${error instanceof Error ? error.stack || error.message : String(error)}`);
  document.body.dataset.status = 'failed';
});
