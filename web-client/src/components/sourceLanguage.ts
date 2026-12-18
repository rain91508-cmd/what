// Monaco language for a project-relative file path (explorer
// grill, 2026-12-08). The custom 'verilog' language covers the HDL
// extensions; the rest map to Monaco's bundled languages.
export function monacoLanguageFor(path: string): string {
  const base = path.split('/').pop() ?? path;
  if (base === 'Makefile' || base === 'makefile') return 'shell';
  const ext = base.includes('.') ? base.split('.').pop()!.toLowerCase() : '';
  switch (ext) {
    case 'v': case 'sv': case 'vh': case 'svh': return 'verilog';
    case 'c': case 'h': return 'c';
    case 'cc': case 'cpp': case 'cxx': case 'hpp': case 'hh': return 'cpp';
    case 'json': return 'json';
    case 'md': return 'markdown';
    case 'sh': case 'bash': return 'shell';
    case 'py': return 'python';
    case 's': case 'asm': return 'asm';
    case 'js': case 'mjs': return 'javascript';
    case 'ts': return 'typescript';
    case 'yaml': case 'yml': return 'yaml';
    case 'xml': return 'xml';
    default: return 'plaintext';
  }
}
