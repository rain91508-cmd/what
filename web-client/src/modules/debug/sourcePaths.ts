/** Normalize a DWARF or project path without permitting traversal. */
export function normalizeDebugSourcePath(path: string): string | null {
  const parts = path.replaceAll('\\', '/').split('/');
  while (parts.length && (parts[0] === '' || parts[0] === '.')) parts.shift();
  if (!parts.length || parts.some((part) => part === '..' || part === '')) return null;
  return parts.join('/');
}

/** Exact forms of a project path accepted by the ELF line lookup.
 * Browser compilers may record a project path relative to their virtual
 * filesystem root (e.g. /include/a.c), while the editor stores it relative
 * to the project (include/a.c). Do not broaden this to basename matching. */
export function breakpointLookupPaths(path: string): string[] {
  const normalized = normalizeDebugSourcePath(path);
  if (!normalized) return [];
  return [...new Set([path, normalized, `/${normalized}`])];
}

/** Resolve against all known project paths, preferring exact paths to unique basenames. */
export function resolveDebugSourcePath(location: string, paths: readonly string[]): string | null {
  const normalized = normalizeDebugSourcePath(location);
  if (!normalized) return null;
  const candidates = [...new Set(paths.map(normalizeDebugSourcePath).filter((p): p is string => p !== null))];
  if (candidates.includes(normalized)) return normalized;
  const basename = normalized.split('/').pop();
  const matches = candidates.filter((path) => path.split('/').pop() === basename);
  return matches.length === 1 ? matches[0] : null;
}
