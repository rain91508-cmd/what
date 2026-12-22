const expected = fs.readFile(argv[1]);
const current = fs.readFile(argv[2]);
if (expected !== current) {
  console.error('Ibex source/generated hashes changed; refusing stale generated RTL. Run: make regenerate');
  exit(1);
}
