// Demo projects are tracked in git as unzipped trees under
// examples/projects/<name>/. The integration tests assemble the
// importable project zip in memory from the tree files (vite glob,
// raw text) instead of importing a committed .zip artifact:
//
//   const treeFiles = import.meta.glob(
//     '../../../examples/projects/picorv32-hello/**/*',
//     { query: '?raw', import: 'default', eager: true },
//   ) as Record<string, string>;
//   const zip = demoProjectZip(treeFiles,
//     '../../../examples/projects/picorv32-hello/');
//
// The demo trees are text-only (Verilog/C/JSON/Makefiles), so the
// raw-text round trip through TextEncoder is lossless.
import * as store from '../modules/sim/projectStore';

export function demoProjectZip(
  files: Record<string, string>,
  treePrefix: string,
): Uint8Array {
  const entries = Object.entries(files)
    .map(([path, text]) => ({
      name: path.slice(treePrefix.length),
      data: new TextEncoder().encode(text),
    }))
    .sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  return store.makeZip(entries);
}
