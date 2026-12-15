// Browser integration tests for verilator/clang/wasirun shell commands.
// Run via tests/verilatorShell.integration.html against the dev server.
// Query params: ?tc=<base> toolchain package base override (local mirror).
import * as projectService from '../modules/sim/projectService';
import * as store from '../modules/sim/projectStore';
import * as shellService from '../modules/shell/shellService';

const output = document.querySelector<HTMLElement>('#results')!;
const cases: string[] = [];
const params = new URLSearchParams(location.search);
const toolchainBase = params.get('tc') ?? undefined;
if (toolchainBase) localStorage.setItem('what:toolchainBase', toolchainBase);

function line(text: string): void {
  output.textContent += `${text}\n`;
}
function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

async function shell(command: string): Promise<{ code: number; output: string }> {
  let text = '';
  const code = await shellService.runLine(command, (chunk) => { text += chunk; });
  return { code, output: text };
}

async function projectFileSize(projectName: string, path: string): Promise<number> {
  const root = await store.getProjectDirHandle(projectName);
  const parts = path.split('/');
  let dir = root;
  for (const part of parts.slice(0, -1)) dir = await dir.getDirectoryHandle(part);
  const file = await (await dir.getFileHandle(parts[parts.length - 1])).getFile();
  return file.size;
}

async function run(): Promise<void> {
  const projectName = `Verilator shell integration ${Date.now()}`;
  try {
    const manifest = await store.createProject(projectName, 'browser integration test');
    manifest.top = 'top';
    manifest.files = ['top.sv'];
    await store.saveManifest(projectName, manifest);
    await store.writeProjectFile(projectName, 'src/top.sv', [
      'module top(input logic clk, output logic q);',
      '  always_ff @(posedge clk) q <= ~q;',
      'endmodule',
      '',
    ].join('\n'));
    await store.writeProjectFile(projectName, 'src/bad.sv', 'module bad(output logic q);\n  assign q = ;\nendmodule\n');
    await store.writeProjectFile(projectName, 'hello.c', [
      '#include <stdio.h>',
      'int main(void) { printf("Hello shell\\n"); return 7; }',
      '',
    ].join('\n'));
    await store.writeProjectFile(projectName, 'bad.c', 'int main(void) { return ; }\n');
    await projectService.enterProject(projectName);

    const help = await shell('verilator --help');
    assert(help.code === 0 && help.output.includes('--build'), `verilator --help: ${help.code} ${help.output}`);
    const build = await shell('verilator --build --cc src/top.sv');
    assert(build.code === 1 && build.output.includes('not supported'), `verilator --build: ${build.code} ${build.output}`);
    cases.push('PASS verilator --help states limits; --build refused by name');

    const lint = await shell('verilator --lint-only --top-module top src/top.sv');
    assert(lint.code === 0, `verilator --lint-only exited ${lint.code}: ${lint.output}`);
    const badLint = await shell('verilator --lint-only src/bad.sv');
    assert(badLint.code !== 0 && /%Error/.test(badLint.output), `bad lint: ${badLint.code} ${badLint.output}`);
    cases.push('PASS verilator --lint-only succeeds; syntax error exits nonzero with diagnostic');

    const cc = await shell('verilator --cc --top-module top -Mdir build/obj src/top.sv');
    assert(cc.code === 0, `verilator --cc exited ${cc.code}: ${cc.output}`);
    assert(await projectFileSize(projectName, 'build/obj/Vtop.cpp') > 0, 'Vtop.cpp not written to project');
    assert(cc.output.includes('build/obj/Vtop.cpp'), `written files not reported: ${cc.output}`);
    cases.push('PASS verilator --cc writes generated C++ into the project');

    const clang = await shell('clang hello.c -o build/hello.wasm');
    assert(clang.code === 0, `clang exited ${clang.code}: ${clang.output}`);
    assert(await projectFileSize(projectName, 'build/hello.wasm') > 0, 'hello.wasm not written to project');
    const badClang = await shell('clang bad.c -o build/bad.wasm');
    assert(badClang.code !== 0 && /error/.test(badClang.output), `bad clang: ${badClang.code} ${badClang.output}`);
    cases.push('PASS clang compiles to project .wasm; compile error exits nonzero with diagnostic');

    const runWasm = await shell('wasirun build/hello.wasm');
    assert(runWasm.code === 7, `wasirun exit ${runWasm.code}: ${runWasm.output}`);
    assert(runWasm.output.includes('Hello shell'), `wasirun output missing: ${runWasm.output}`);
    const missing = await shell('wasirun build/missing.wasm');
    assert(missing.code === 1 && missing.output.includes('no such file'), `wasirun missing: ${missing.code} ${missing.output}`);
    cases.push('PASS wasirun executes WASI program, propagates exit code, missing file errors');

    await store.writeProjectFile(projectName, 'Makefile', [
      '.PHONY: lint',
      'lint:',
      '\tverilator --lint-only --top-module top src/top.sv',
      '',
    ].join('\n'));
    const make = await shell('make lint');
    assert(make.code === 0, `make lint exited ${make.code}: ${make.output}`);
    cases.push('PASS verilator works in a Makefile recipe');

    // Seeded runtime: compile generated C++ with shell clang++ using
    // what-verilator/ paths, glob expansion and the vendored harness.
    await store.writeProjectFile(projectName, 'src/soc.sv', [
      'module soc(input logic clk, input logic rst,',
      '           output logic uart_valid, output logic [7:0] uart_data,',
      '           output logic done);',
      '  assign uart_valid = !rst;',
      "  assign uart_data = 8'h58;",
      '  assign done = !rst;',
      'endmodule',
      '',
    ].join('\n'));
    const socCc = await shell('verilator --cc --top-module soc -O3 -Wno-fatal -Mdir build/obj src/soc.sv');
    assert(socCc.code === 0, `verilator --cc soc exited ${socCc.code}: ${socCc.output}`);
    const topH = await shell(
      `printf '#pragma once\\n#define WHAT_TOP_HEADER "Vsoc.h"\\n#define WHAT_TOP_CLASS Vsoc\\n#include WHAT_TOP_HEADER\\n' > build/what_top.h`,
    );
    assert(topH.code === 0, `printf what_top.h exited ${topH.code}: ${topH.output}`);
    const simBuild = await shell(
      'clang++ -O2 -std=c++17 -fno-exceptions -fno-threadsafe-statics ' +
      '-DVL_IGNORE_UNKNOWN_ARCH -DVM_TRACE=0 -include cstdint ' +
      '-Ibuild/obj -Ibuild -Iwhat-verilator/runtime -Iwhat-verilator/runtime/vltstd ' +
      'build/obj/*.cpp what-verilator/runtime/verilated.cpp ' +
      'what-verilator/runtime/verilated_threads.cpp ' +
      'what-verilator/harness/harness.cpp -o build/sim.wasm',
    );
    assert(simBuild.code === 0, `clang++ seeded build exited ${simBuild.code}: ${simBuild.output}`);
    assert(await projectFileSize(projectName, 'build/sim.wasm') > 0, 'sim.wasm not written');
    const simRun = await shell('wasirun build/sim.wasm');
    assert(simRun.code === 0 && simRun.output.includes('WHAT_DONE'), `wasirun sim: ${simRun.code} ${simRun.output}`);
    cases.push('PASS clang++ compiles generated C++ with seeded what-verilator runtime; wasirun WHAT_DONE');

    const jsonOnly = await shell('verilator --json-only --top-module soc -Wno-fatal -Mdir build/obj src/soc.sv');
    assert(jsonOnly.code === 0, `verilator --json-only exited ${jsonOnly.code}: ${jsonOnly.output}`);
    const kdb = await shell(
      'what-kdb --top soc build/obj/Vsoc.tree.json build/obj/Vsoc.tree.meta.json -o build/design.kdb',
    );
    assert(kdb.code === 0, `what-kdb exited ${kdb.code}: ${kdb.output}`);
    assert(await projectFileSize(projectName, 'build/design.kdb') > 0, 'design.kdb not written');
    cases.push('PASS what-kdb converts --json-only AST to build/design.kdb');

    // elf2hex --base/--64 (cva6-hello Makefile firmware image route;
    // the ELF there is prebuilt: tcc64 cannot build the startup).
    await store.writeProjectFile(projectName, 'include/firmware/hello.c',
      'int main(void) { return 0; }\nvoid _start(void) { main(); for (;;) {} }\n');
    const fw = await shell(
      'tcc64 -nostdlib -Wl,-Ttext=0x80000000 include/firmware/hello.c -o build/hello.elf',
    );
    assert(fw.code === 0, `tcc64 firmware exited ${fw.code}: ${fw.output}`);
    const hex = await shell('elf2hex --base 0x80000000 --size 1048576 --64 build/hello.elf build/firmware64.hex');
    assert(hex.code === 0, `elf2hex exited ${hex.code}: ${hex.output}`);
    assert(await projectFileSize(projectName, 'build/firmware64.hex') > 0, 'firmware64.hex not written');
    cases.push('PASS tcc64 ELF + elf2hex --base/--64 firmware image');

    const states = shellService.getToolStates();
    assert(states.find((t) => t.id === 'verilator')?.status === 'ready', 'verilator tool state not ready');
    assert(states.find((t) => t.id === 'clang')?.status === 'ready', 'clang tool state not ready');
    // yosys loads from CDN (unreachable in local E2E); iverilog assets
    // are local, so it is the unchanged-shell smoke check here.
    const iverilog = await shell('iverilog -V');
    assert(iverilog.code === 0 && /Icarus/.test(iverilog.output), `iverilog -V: ${iverilog.code} ${iverilog.output}`);
    const echo = await shell('echo shell-ok');
    assert(echo.code === 0 && echo.output.includes('shell-ok'), `echo: ${echo.code} ${echo.output}`);
    cases.push('PASS tool states ready after first use; iverilog/busybox shell unchanged');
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
