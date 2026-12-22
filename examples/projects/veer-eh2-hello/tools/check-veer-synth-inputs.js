// Compare WHAT's explicitly computed hashes with the checked-in manifest.
var expected = fs.readFile("tools/source-hashes");
var actual = fs.readFile("build/veer-source-hashes");
if (expected === actual) { print("VeeR synthesis inputs are fresh"); exit(0); }
console.error("VeeR synthesis inputs are stale; regenerate the snapshot and source hashes.");
exit(1);
