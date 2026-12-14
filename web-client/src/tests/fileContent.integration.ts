import * as store from '../modules/sim/projectStore'
import { isTextFilePrefix, TEXT_FILE_SNIFF_BYTES } from '../modules/sim/fileContent'

const output = document.querySelector<HTMLElement>('#results')!

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}

async function run(): Promise<void> {
  const name = `File content test ${Date.now()}`
  try {
    const encoder = new TextEncoder()
    assert(isTextFilePrefix(encoder.encode('Yosys script\nread_verilog top.v\n')),
      'UTF-8 text should be classified as text')
    assert(isTextFilePrefix(new Uint8Array()), 'an empty file should be classified as text')
    assert(isTextFilePrefix(new Uint8Array([0xff, 0xfe, 0x6f, 0, 0x6b, 0, 10, 0])),
      'UTF-16LE text should be classified as text')
    assert(!isTextFilePrefix(new Uint8Array([0x50, 0x4b, 0x03, 0x04])),
      'a ZIP-like binary header should be classified as binary')
    assert(!isTextFilePrefix(new Uint8Array([0xff, 0x00])),
      'invalid UTF-8 with a binary control byte should be classified as binary')

    const binaryAfterWindow = new Uint8Array(TEXT_FILE_SNIFF_BYTES + 1).fill(0x61)
    binaryAfterWindow[TEXT_FILE_SNIFF_BYTES] = 0
    assert(isTextFilePrefix(binaryAfterWindow),
      'bytes after the first 1 KiB must not change the classification')

    const binaryWithinWindow = new Uint8Array(TEXT_FILE_SNIFF_BYTES + 1).fill(0x61)
    binaryWithinWindow[TEXT_FILE_SNIFF_BYTES - 1] = 0
    assert(!isTextFilePrefix(binaryWithinWindow),
      'binary content within the first 1 KiB should change the classification')

    await store.createProject(name, 'browser file-content integration test')
    const stored = new Uint8Array(TEXT_FILE_SNIFF_BYTES + 200).fill(0x61)
    stored[TEXT_FILE_SNIFF_BYTES] = 0
    await store.writeProjectBytes(name, 'assets/sample.unknown', stored)
    const prefix = await store.readProjectFilePrefix(name, 'assets/sample.unknown', TEXT_FILE_SNIFF_BYTES)
    assert(prefix !== null, 'the stored file prefix should be readable')
    assert(prefix.length === TEXT_FILE_SNIFF_BYTES, 'the storage API should return only the requested prefix')
    assert(isTextFilePrefix(prefix), 'classification of the stored prefix should ignore later binary bytes')

    output.textContent = 'PASS UTF-8, UTF-16LE, empty, and binary content classification\nPASS only the first 1 KiB affects text detection\nPASS project storage reads only the requested file prefix\n'
    document.body.dataset.status = 'passed'
  } catch (error) {
    output.textContent = `FAIL ${(error as Error).stack ?? error}`
    document.body.dataset.status = 'failed'
  } finally {
    await store.deleteProject(name).catch(() => undefined)
  }
}

void run()
