// WHAT shell JavaScript: compare the freshly generated input hash file with
// the shipped manifest.  Do not replace this with sha256sum -c: WHAT's shell
// intentionally provides only the explicit sha256sum command.
var expected = fs.readFile("tools/generated-hashes");
var actual = fs.readFile("build/generated-hashes");
if (expected === actual) {
  print("synth-gates inputs are fresh");
  exit(0);
}
console.error("synth-gates inputs are stale or build/generated-hashes is missing.");
console.error("Run: sh tools/regenerate-synth-gates.sh");
console.error("Then commit the regenerated synth/cv32e40p-gate-rtl.v and tools/generated-hashes.");
exit(1);
