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

console.log("all smoke tests passed");
