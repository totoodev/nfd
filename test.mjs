// Smoke test for the native binding. Runs under both Node.js and Bun:
//   node test.mjs
//   bun test.mjs
//
// Dialog-free by design (CI runners are headless): it verifies that the addon
// loads, that the four entry points are functions, and that invalid options
// are rejected synchronously *before* any dialog could open.
import assert from "node:assert/strict";
import binding from "./index.js";

const { pickFile, pickFiles, pickFolder, saveFile } = binding;

// --- export shape ---
for (const [name, fn] of Object.entries({ pickFile, pickFiles, pickFolder, saveFile })) {
  assert.equal(typeof fn, "function", `${name} must be a function`);
}
console.log("exports: pickFolder, pickFile, pickFiles, saveFile OK");

// --- option validation (throws synchronously, never opens a dialog) ---
assert.throws(() => pickFile({ filters: [{ name: "", extensions: ["png"] }] }), /filters\[\]\.name/);
assert.throws(() => pickFile({ filters: [{ name: "Images", extensions: [] }] }), /at least one extension/);
assert.throws(() => pickFile({ filters: [{ name: "Images", extensions: ["png", ""] }] }), /empty extensions/);
assert.throws(() => pickFiles({ defaultPath: "   " }), /defaultPath/);
assert.throws(() => pickFolder({ title: "" }), /title/);
assert.throws(() => saveFile({ defaultName: "" }), /defaultName/);
console.log("invalid options are rejected synchronously OK");

// --- leading dots in filter extensions are tolerated (normalized, no throw) ---
// A valid call would open a real dialog, so only the *construction* of the
// task is exercised via a rejected call downstream... instead we simply
// assert the normalization path exists via a filter that fails later checks:
// extensions pass, but the empty title still throws.
assert.throws(() => pickFile({ title: "", filters: [{ name: "Images", extensions: [".png", ".jpg"] }] }), /title/);
console.log("dotted extensions pass filter validation OK");

// --- correlation id: validated up front like every other option ---
// A *valid* id would open a real dialog (the echo happens in the resolve
// step, covered by the e2e suite), so here we only pin the rejections:
// blank strings and non-finite numbers are caller bugs, and a wrong JS type
// is rejected by the binding layer itself.
assert.throws(() => pickFile({ id: "" }), /id/);
assert.throws(() => pickFile({ id: "   " }), /id/);
assert.throws(() => pickFiles({ id: NaN }), /finite/);
assert.throws(() => pickFolder({ id: Infinity }), /finite/);
assert.throws(() => saveFile({ id: -Infinity, defaultName: "a.txt" }), /finite/);
assert.throws(() => pickFile({ id: true }), /String|f64|none of these types|Expect value/i);
assert.throws(() => pickFile({ id: {} }), /String|f64|none of these types|Expect value/i);
console.log("invalid correlation ids are rejected synchronously OK");

// --- alwaysOnTop: a boolean toggle (default true); wrong JS types are
// rejected by the binding layer itself, before any dialog opens ---
assert.throws(() => pickFile({ alwaysOnTop: "yes" }), /bool/i);
assert.throws(() => pickFiles({ alwaysOnTop: 1 }), /bool/i);
assert.throws(() => saveFile({ alwaysOnTop: {}, defaultName: "a.txt" }), /bool/i);
console.log("alwaysOnTop type validation OK");

console.log("all smoke tests passed");
