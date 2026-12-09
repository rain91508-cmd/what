import { useEffect, useMemo, useState } from 'react';
import * as projectStore from '../modules/sim/projectStore';

// ============================================
// Hex viewer for binary project files (explorer grill, 2026-12-08):
// a read-only, paged offset/hex/ASCII dump. The whole file is read
// once (project files are small); only the current page renders.
// ============================================

const PAGE_BYTES = 16 * 1024;
const ROW = 16;

function hexByte(b: number): string {
  return b.toString(16).padStart(2, '0');
}

export function HexWindow(props: { project: string; path: string }) {
  const [bytes, setBytes] = useState<Uint8Array | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [page, setPage] = useState(0);

  useEffect(() => {
    let live = true;
    setBytes(null);
    setError(null);
    setPage(0);
    projectStore.readProjectBytes(props.project, props.path)
      .then((b) => {
        if (!live) return;
        if (b) setBytes(b);
        else setError('Cannot read this file.');
      })
      .catch(() => { if (live) setError('Cannot read this file.'); });
    return () => { live = false; };
  }, [props.project, props.path]);

  const pageCount = bytes ? Math.max(1, Math.ceil(bytes.length / PAGE_BYTES)) : 1;
  const clampedPage = Math.min(page, pageCount - 1);

  const text = useMemo(() => {
    if (!bytes) return '';
    const start = clampedPage * PAGE_BYTES;
    const end = Math.min(bytes.length, start + PAGE_BYTES);
    const lines: string[] = [];
    for (let off = start; off < end; off += ROW) {
      const slice = bytes.subarray(off, Math.min(end, off + ROW));
      const hex = Array.from(slice, hexByte).join(' ')
        .padEnd(ROW * 3 - 1, ' ');
      const ascii = Array.from(slice, (b) =>
        b >= 0x20 && b < 0x7f ? String.fromCharCode(b) : '·').join('');
      lines.push(
        `${off.toString(16).padStart(8, '0')}  ${hex}  |${ascii}|`);
    }
    return lines.join('\n');
  }, [bytes, clampedPage]);

  const btn: React.CSSProperties = {
    padding: '2px 10px', fontSize: '12px', border: '1px solid #c0c0c0',
    borderRadius: '4px', background: '#fff', cursor: 'pointer',
  };

  return (
    <div
      className="hex-window"
      data-file={props.path}
      style={{ display: 'flex', flexDirection: 'column', height: '100%', background: '#fff' }}
    >
      <div style={{
        display: 'flex', alignItems: 'center', gap: '10px',
        padding: '4px 10px', borderBottom: '1px solid #e0e0e0',
        fontSize: '12px', color: '#555',
      }}>
        <span style={{ fontWeight: 600 }}>{props.path}</span>
        {bytes && <span>{bytes.length.toLocaleString()} bytes · read-only</span>}
        {pageCount > 1 && (
          <span style={{ marginLeft: 'auto', display: 'flex', gap: '6px', alignItems: 'center' }}>
            <button style={btn} disabled={clampedPage === 0}
              onClick={() => setPage(clampedPage - 1)}>← Prev</button>
            <span>page {clampedPage + 1} / {pageCount}</span>
            <button style={btn} disabled={clampedPage >= pageCount - 1}
              onClick={() => setPage(clampedPage + 1)}>Next →</button>
          </span>
        )}
      </div>
      <div style={{ flex: 1, overflow: 'auto', padding: '8px 12px' }}>
        {error ? (
          <div style={{ color: '#c62828', fontSize: '13px' }}>{error}</div>
        ) : bytes === null ? (
          <div style={{ color: '#999', fontSize: '13px' }}>Loading…</div>
        ) : bytes.length === 0 ? (
          <div style={{ color: '#999', fontSize: '13px' }}>(empty file)</div>
        ) : (
          <pre style={{
            margin: 0, fontFamily: 'Consolas, Menlo, monospace',
            fontSize: '12px', lineHeight: 1.5, color: '#333',
          }}>{text}</pre>
        )}
      </div>
    </div>
  );
}
