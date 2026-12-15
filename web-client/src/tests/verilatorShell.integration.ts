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
