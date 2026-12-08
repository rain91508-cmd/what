import { useEffect, useRef, useState } from 'react';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import '@xterm/xterm/css/xterm.css';
import * as shell from '../modules/shell/shellService';

// Shell tab: an xterm front-end for the line-at-a-time REPL in
// shellService. The service owns the scrollback, history and the
// running state, so unmounting this pane (switching message tabs)
// loses nothing — on mount the scrollback is replayed.
export default function ShellPane() {
  const hostRef = useRef<HTMLDivElement>(null);
  const [tools, setTools] = useState<shell.ToolState[]>(() => shell.getToolStates());

  useEffect(() => shell.subscribe(() => setTools(shell.getToolStates())), []);

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const term = new Terminal({
      convertEol: true,
      fontFamily: 'Consolas, Menlo, monospace',
      fontSize: 12,
      cursorBlink: true,
      theme: { background: '#ffffff', foreground: '#212121', cursor: '#1976d2' },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host);
    try { fit.fit(); } catch { /* host not laid out yet */ }
    const ro = new ResizeObserver(() => { try { fit.fit(); } catch { /* ignore */ } });
    ro.observe(host);

    let buf = '';
    let pos = 0;
    let histIdx = -1;
    let savedBuf = '';
    let disposed = false;

    const prompt = () => shell.getPrompt();
    const printPrompt = () => term.write(prompt());

    const redraw = () => {
      term.write('\r\x1b[K' + prompt() + buf);
      const back = buf.length - pos;
      if (back > 0) term.write(`\x1b[${back}D`);
    };

    const submit = (line: string) => {
      term.write('\r\n');
      void shell.runLine(line).then(() => {
        if (!disposed) printPrompt();
      });
    };

    term.write(shell.getScrollback());
    if (!shell.isRunning()) printPrompt();
    term.focus();

    const offOutput = shell.onOutput((text) => term.write(text));
    const offState = shell.subscribe(() => {
      // Running state toggles are handled by submit()/interrupt paths;
      // nothing else needs a repaint here.
    });

    const dataSub = term.onData((data) => {
      if (shell.isRunning()) {
        if (data === '\x03') shell.interrupt();
        return;
      }
      if (data === '\r') {
        const line = buf;
        buf = ''; pos = 0; histIdx = -1; savedBuf = '';
        submit(line);
        return;
      }
      if (data === '\x03') { // Ctrl+C: abandon the line
        term.write('^C\r\n');
        buf = ''; pos = 0; histIdx = -1;
        printPrompt();
        return;
      }
      if (data === '\x0c') { // Ctrl+L
        term.clear();
        redraw();
        return;
      }
      if (data === '\x15') { // Ctrl+U
        buf = ''; pos = 0;
        redraw();
        return;
      }
      if (data === '\x7f') { // Backspace
        if (pos > 0) {
          buf = buf.slice(0, pos - 1) + buf.slice(pos);
          pos--;
          redraw();
        }
        return;
      }
      if (data === '\x1b[A' || data === '\x1b[B') { // history
        const hist = shell.getHistory();
        if (data === '\x1b[A') {
          if (histIdx === -1) { savedBuf = buf; histIdx = hist.length; }
          if (histIdx > 0) { histIdx--; buf = hist[histIdx] ?? ''; }
        } else {
          if (histIdx !== -1) {
            histIdx++;
            buf = histIdx >= hist.length ? savedBuf : (hist[histIdx] ?? '');
            if (histIdx >= hist.length) histIdx = -1;
          }
        }
        pos = buf.length;
        redraw();
        return;
      }
      if (data === '\x1b[C') { if (pos < buf.length) { pos++; term.write('\x1b[C'); } return; }
      if (data === '\x1b[D') { if (pos > 0) { pos--; term.write('\x1b[D'); } return; }
      if (data === '\x01') { pos = 0; redraw(); return; } // Ctrl+A
      if (data === '\x05') { pos = buf.length; redraw(); return; } // Ctrl+E
      if (data === '\t') { // completion
        const before = buf.slice(0, pos);
        const tokenMatch = before.match(/(\S*)$/);
        const token = tokenMatch ? tokenMatch[1] : '';
        const isCommand = !/\s/.test(before.slice(0, before.length - token.length));
        const cands = shell.completions(token, isCommand);
        if (cands.length === 1) {
          const done = cands[0];
          buf = before.slice(0, before.length - token.length) + done + buf.slice(pos);
          pos += done.length - token.length;
          redraw();
        } else if (cands.length > 1) {
          let common = cands[0];
          for (const c of cands.slice(1)) {
            let i = 0;
            while (i < common.length && common[i] === c[i]) i++;
            common = common.slice(0, i);
          }
          if (common.length > token.length) {
            buf = before.slice(0, before.length - token.length) + common + buf.slice(pos);
            pos += common.length - token.length;
            redraw();
          } else {
            term.write('\r\n' + cands.join('  ') + '\r\n');
            redraw();
          }
        }
        return;
      }
      if (data >= ' ' && !data.startsWith('\x1b')) {
        buf = buf.slice(0, pos) + data + buf.slice(pos);
        pos += data.length;
        redraw();
      }
    });

    return () => {
      disposed = true;
      dataSub.dispose();
      offOutput();
      offState();
      ro.disconnect();
      term.dispose();
    };
  }, []);

  const busy = tools.filter((t) => t.status === 'downloading' || t.status === 'error');
  return (
    <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
      {busy.length > 0 && (
        <div
          className="shell-tools-status"
          style={{
            padding: '2px 8px', fontSize: 11, color: '#555',
            background: '#f5f5f5', borderBottom: '1px solid #e0e0e0',
            fontFamily: 'Consolas, Menlo, monospace',
          }}
        >
          {busy.map((t) => {
            if (t.status === 'error') return `${t.label}: download failed`;
            const pct = t.total > 0 ? Math.floor((100 * t.loaded) / t.total) : 0;
            return `${t.label}: downloading ${pct}%`;
          }).join('  ·  ')}
        </div>
      )}
      <div
        className="shell-pane"
        ref={hostRef}
        style={{ flex: 1, minHeight: 0, background: '#fff', padding: '2px 0 2px 6px' }}
        onClick={() => {
          const ta = hostRef.current?.querySelector('textarea');
          if (ta) (ta as HTMLTextAreaElement).focus();
        }}
      />
    </div>
  );
}
