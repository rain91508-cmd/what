import zipUrl from '../../../examples/projects/cv32e40p-hello.zip?url';
import { elfToHexAt } from '../modules/sim/elfToHex';
import * as store from '../modules/sim/projectStore';

const output = document.querySelector<HTMLElement>('#results')!;
const projects: string[] = [];

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

function assertSameBytes(actual: Uint8Array | null | undefined, expected: Uint8Array, label: string): void {
  assert(actual && actual.length === expected.length && actual.every((byte, i) => byte === expected[i]),
    `${label} differs from the packaged firmware`);
}

async function run(): Promise<void> {
  try {
    const response = await fetch(zipUrl);
    assert(response.ok, `cannot load CV32E40P package: HTTP ${response.status}`);
    const zip = new Uint8Array(await response.arrayBuffer());
    const members = await store.readZip(zip);
    const elf = members.find((member) => member.name === 'include/firmware/hello.elf')?.data;
    assert(elf, 'CV32E40P package has no firmware ELF');

    const imported = await store.importProjectZip(zip, 'cv32-firmware-regression', 'firmware-regression');
    projects.push(imported.name);
    const importedElf = await store.readProjectBytes(imported.name, 'include/firmware/hello.elf');
    assertSameBytes(importedElf, elf, 'imported ELF');

    const hex = elfToHexAt(importedElf!, 0, 131072).split('\n');
    const view = new DataView(elf.buffer, elf.byteOffset, elf.byteLength);
    const phoff = view.getUint32(28, true);
    const phsize = view.getUint16(42, true);
    const phnum = view.getUint16(44, true);
    let checked = false;
    for (let i = 0; i < phnum; i++) {
      const off = phoff + i * phsize;
      if (view.getUint32(off, true) !== 1) continue;
      const fileOffset = view.getUint32(off + 4, true);
      const address = view.getUint32(off + 8, true);
      const fileSize = view.getUint32(off + 16, true);
      assert(address % 4 === 0 && fileSize >= 4, 'unexpected firmware segment layout');
      const expectedWord = view.getUint32(fileOffset, true).toString(16).padStart(8, '0');
      assert(hex[1 + address / 4] === expectedWord, 'ELF-to-hex output has incorrect firmware data');
      checked = true;
    }
    assert(checked, 'firmware has no loadable segment');

    const exported = await store.exportProjectZip(imported.name);
    const roundTrip = await store.importProjectZip(exported, 'cv32-firmware-roundtrip', 'firmware-regression');
    projects.push(roundTrip.name);
    assertSameBytes(await store.readProjectBytes(roundTrip.name, 'include/firmware/hello.elf'), elf,
      'round-tripped ELF');
    output.textContent = 'PASS CV32E40P firmware import, ELF-to-hex conversion, and ZIP round-trip';
    document.body.dataset.status = 'passed';
  } catch (error) {
    output.textContent = `FAIL ${(error as Error).stack ?? error}`;
    document.body.dataset.status = 'failed';
  } finally {
    for (const project of projects) await store.deleteProject(project);
  }
}

void run();
