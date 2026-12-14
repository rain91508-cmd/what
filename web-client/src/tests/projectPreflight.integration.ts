import * as store from '../modules/sim/projectStore';
import * as projectService from '../modules/sim/projectService';
import * as shellService from '../modules/shell/shellService';
import { breakpointLookupPaths, resolveDebugSourcePath } from '../modules/debug/sourcePaths';

const output = document.querySelector<HTMLElement>('#results')!;
function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}
async function run(): Promise<void> {
  const name = `Preflight test ${Date.now()}`;
  try {
    const paths = ['src/hello.c', 'include/firmware/hello.c', 'include/firmware/unique.c'];
    assert(resolveDebugSourcePath('/include/firmware/hello.c', paths) === 'include/firmware/hello.c', 'exact source path must beat duplicate basenames');
    assert(resolveDebugSourcePath('hello.c', paths) === null, 'ambiguous basename must not select a source');
    assert(resolveDebugSourcePath('/other/hello.c', paths) === null, 'ambiguous external path must not select a source');
    assert(resolveDebugSourcePath('./include/firmware/unique.c', paths) === 'include/firmware/unique.c', 'relative source path not normalized');
    assert(resolveDebugSourcePath('C:\\build\\unique.c', paths) === 'include/firmware/unique.c', 'unique basename fallback failed');
    assert(resolveDebugSourcePath('../unique.c', paths) === null, 'parent traversal must be rejected');
    assert(JSON.stringify(breakpointLookupPaths('include/firmware/hello.c')) === JSON.stringify(['include/firmware/hello.c', '/include/firmware/hello.c']), 'breakpoint paths must try the project path before the virtual root');
    assert(JSON.stringify(breakpointLookupPaths('/include/firmware/hello.c')) === JSON.stringify(['/include/firmware/hello.c', 'include/firmware/hello.c']), 'rooted paths should be deduplicated');
    assert(JSON.stringify(breakpointLookupPaths('./include/firmware/hello.c')) === JSON.stringify(['./include/firmware/hello.c', 'include/firmware/hello.c', '/include/firmware/hello.c']), 'relative paths should be normalized without basename fallback');
    assert(breakpointLookupPaths('../hello.c').length === 0, 'breakpoint lookup must reject traversal');
    await store.createProject(name, 'browser integration test');
    await projectService.enterProject(name);
    assert(!await shellService.hasMakeSimulationTarget(), 'a missing Makefile must use the built-in preflight');
    await store.writeProjectFile(name, 'Makefile', 'compile:\n\techo compile\n');
    assert(!await shellService.hasMakeSimulationTarget(), 'a Makefile without a simulation target must use the built-in preflight');
    await store.writeProjectFile(name, 'Makefile', 'sim:\n\techo simulation\n');
    assert(await shellService.hasMakeSimulationTarget(), 'sim target not detected');
    await store.writeProjectFile(name, 'Makefile', 'simulate:\n\techo simulation\n');
    assert(await shellService.hasMakeSimulationTarget(), 'simulate target not detected');
    await projectService.openExplorerFile('Makefile');
    projectService.updateExplorerContent('Makefile', 'compile:\n\techo only compile\n');
    assert(!await shellService.hasMakeSimulationTarget(), 'unsaved Makefile changes must determine the preflight');
    assert((await projectService.openExplorerFile('Makefile')).content.includes('only compile'), 'opening an existing file lost unsaved edits');
    projectService.updateExplorerContent('Makefile', 'sim:\n\techo unsaved simulation\n');
    assert(await shellService.hasMakeSimulationTarget(), 'unsaved simulation target not detected');
    output.textContent = 'PASS Debug source and breakpoint path forms; ambiguous names and traversal rejected\nPASS missing Makefile and compile-only Makefile retain preflight\nPASS sim/simulate targets bypass it\nPASS unsaved Makefile contents are honored and edits preserved\n';
    document.body.dataset.status = 'passed';
  } catch (error) {
    output.textContent = `FAIL ${(error as Error).stack ?? error}`;
    document.body.dataset.status = 'failed';
  } finally {
    await projectService.exitProject();
    await store.deleteProject(name).catch(() => undefined);
  }
}
void run();
