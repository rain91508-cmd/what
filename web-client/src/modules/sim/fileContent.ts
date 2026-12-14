export const TEXT_FILE_SNIFF_BYTES = 1024

/**
 * Return whether the first 1 KiB of a file looks like text. The caller may
 * pass a longer buffer; bytes after the sniffing window never affect the
 * decision.
 */
export function isTextFilePrefix(bytes: Uint8Array): boolean {
  const prefix = bytes.subarray(0, TEXT_FILE_SNIFF_BYTES)
  if (prefix.length === 0) return true

  let encoding = 'utf-8'
  if (prefix.length >= 2 && prefix[0] === 0xff && prefix[1] === 0xfe) {
    encoding = 'utf-16le'
  } else if (prefix.length >= 2 && prefix[0] === 0xfe && prefix[1] === 0xff) {
    encoding = 'utf-16be'
  }

  let text: string
  try {
    text = new TextDecoder(encoding, { fatal: true }).decode(prefix)
  } catch {
    return false
  }

  for (const character of text) {
    const codePoint = character.codePointAt(0)!
    const allowedWhitespace = codePoint === 9 || codePoint === 10 ||
      codePoint === 12 || codePoint === 13
    if ((codePoint < 32 && !allowedWhitespace) ||
        (codePoint >= 0x7f && codePoint <= 0x9f)) {
      return false
    }
  }
  return true
}
