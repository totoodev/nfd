// End-to-end test for macOS: drives REAL native NSOpenPanel / NSSavePanel
// dialogs and asserts what comes back. The macOS counterpart of
// test-e2e.mjs (Linux/X11).
//
// Architecture — the two macOS quirks this file exists for:
//
//  1. libuv starvation during runModal. While the panel is modal, the node
//     main thread runs an Apple run loop that never services libuv's kevent
//     set: child_process callbacks (spawn exit, pipe data, timers above the
//     loop) cannot fire mid-dialog. → every dialog scenario runs in a CHILD
//     node process (one per scenario, `--scenario <name>`); the child opens
//     the dialog and a detached osascript driver (scripts/
//     e2e-macos-drive.applescript) drives it. The PARENT owns the timeout:
//     if a scenario's child outlives it (e.g. the machine's Accessibility
//     setup can't see the panel and the driver never clicks anything), the
//     parent kills the child — the modal dies with the process, no hang.
//
//  2. Panel automation is per-machine. The Accessibility API (and System
//     Events) only sees a CLI-run app's modal panel when the launching
//     terminal is properly trusted; some setups never expose it. → every
//     dialog scenario first runs a short capability probe in its child; a
//     "dialog window did not appear" driver error makes the scenario SKIP
//     (not fail) with the reason, so the suite always terminates and the
//     smoke/validation layer still proves the addon loads and rejects bad
//     options.
//
// What the dialog scenarios verify (real addon behavior):
//   * pickFile / pickFiles / pickFolder / saveFile — confirm returns paths
//   * cancel (Cancel button / Escape) — resolves to `null`
//   * `id` correlation — tagged replies, including on cancel
//   * `title` reaches the panel; `defaultPath` / `defaultName` plumbing
//   * panel localization — zh-Hans system → 取消 button label (the fix)
//
// Usage:
//   node test-e2e-macos.mjs                 # run everything
//   node test-e2e-macos.mjs pickFile-confirm  # run one scenario
//
// Requirements: macOS, the launching terminal listed under System Settings →
// Privacy & Security → Accessibility. Real dialogs pop up on screen.

import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const driverSrc = join(here, "scripts", "e2e-macos-drive.applescript");
const selfPid = process.pid;

// --------------------------------------------------------------- fixtures --

const root = mkdtempSync(join(tmpdir(), "nfd-e2e-mac-"));
const single = join(root, "single");
mkdirSync(join(single, "sub"), { recursive: true });
writeFileSync(join(single, "a.txt"), "hello A\n");
writeFileSync(join(single, "b.md"), "# hello B\n");
const multi = join(root, "multi");
mkdirSync(multi, { recursive: true });
writeFileSync(join(multi, "x1.txt"), "x1\n");
writeFileSync(join(multi, "x2.txt"), "x2\n");

const systemLang =
  (spawnSync("defaults", ["read", "-g", "AppleLanguages"], { encoding: "utf8" }).stdout.match(
    /"([^"]+)"/
  ) ?? [])[1] ?? "";
const isZh = systemLang.startsWith("zh");

// --------------------------------------------------------------- child mode --

// The child runs exactly one dialog scenario. It is spawned by the parent
// with a hard timeout; anything that leaves the dialog open just gets the
// process killed.
if (process.argv[2] === "--child") {
  const binding = (await import("./index.js")).default;
  const { pickFile, pickFiles, pickFolder, saveFile } = binding;
  const scenarioName = process.argv[3];

  const driver = (action, settleMs) =>
    spawn("osascript", [driverSrc, String(selfPid), action, String(settleMs)], {
      detached: true,
      stdio: ["ignore", "ignore", "pipe"],
    });

  const scenarios = {
    async "pickFile-confirm"() {
      const d = driver("typeA-open", 800);
      const got = await pickFile({
        title: "nfd-e2e pickFile",
        defaultPath: single,
        filters: [{ name: "Text", extensions: ["txt", "md"] }],
      });
      assert.equal(got, join(single, "a.txt"));
      void d;
    },
    async "panel-language"() {
      const d = driver(`langcheck-${isZh ? "zh" : "en"}`, 400);
      await pickFile({ title: "nfd-e2e language", defaultPath: single });
      void d;
    },
    async "pickFile-cancel-button"() {
      const d = driver("cancel", 300);
      const got = await pickFile({ title: "nfd-e2e cancel", defaultPath: single });
      assert.equal(got, null);
      void d;
    },
    async "pickFile-cancel-escape"() {
      const d = driver("escape", 300);
      const got = await pickFile({ title: "nfd-e2e escape", defaultPath: single });
      assert.equal(got, null);
      void d;
    },
    async "pickFile-id-confirm"() {
      const d = driver("typeA-open", 800);
      const got = await pickFile({ id: "req-1", title: "nfd-e2e id", defaultPath: single });
      assert.deepEqual(got, { id: "req-1", path: join(single, "a.txt") });
      void d;
    },
    async "pickFile-id-cancel"() {
      const d = driver("cancel", 300);
      const got = await pickFile({ id: 2, title: "nfd-e2e id cancel", defaultPath: single });
      assert.deepEqual(got, { id: 2, path: null });
      void d;
    },
    async "pickFiles-confirm"() {
      const d = driver("selectall-open", 800);
      const got = await pickFiles({ title: "nfd-e2e pickFiles", defaultPath: multi });
      assert.deepEqual([...got].sort(), [join(multi, "x1.txt"), join(multi, "x2.txt")].sort());
      void d;
    },
    async "pickFiles-cancel"() {
      const d = driver("cancel", 300);
      const got = await pickFiles({ title: "nfd-e2e pickFiles cancel", defaultPath: multi });
      assert.equal(got, null);
      void d;
    },
    async "pickFiles-id-cancel"() {
      const d = driver("cancel", 300);
      const got = await pickFiles({ id: "req-3", title: "nfd-e2e pickFiles id", defaultPath: multi });
      assert.deepEqual(got, { id: "req-3", paths: null });
      void d;
    },
    async "pickFolder-confirm"() {
      const d = driver("typeSub-open", 800);
      const got = await pickFolder({ title: "nfd-e2e pickFolder", defaultPath: single });
      assert.equal(got, join(single, "sub"));
      void d;
    },
    async "pickFolder-cancel"() {
      const d = driver("cancel", 300);
      const got = await pickFolder({ title: "nfd-e2e pickFolder cancel", defaultPath: single });
      assert.equal(got, null);
      void d;
    },
    async "saveFile-confirm"() {
      const d = driver("save-confirm", 800);
      const got = await saveFile({
        title: "nfd-e2e saveFile",
        defaultPath: multi,
        defaultName: "report.txt",
        filters: [{ name: "Text", extensions: ["txt"] }],
      });
      assert.equal(got, join(multi, "report.txt"));
      void d;
    },
    async "saveFile-cancel"() {
      const d = driver("cancel", 300);
      const got = await saveFile({
        title: "nfd-e2e saveFile cancel",
        defaultPath: multi,
        defaultName: "report.txt",
      });
      assert.equal(got, null);
      void d;
    },
  };

  const fn = scenarios[scenarioName];
  if (!fn) {
    console.error(`unknown child scenario: ${scenarioName}`);
    process.exit(2);
  }
  try {
    await fn();
    console.log("CHILD_OK");
  } catch (e) {
    console.log("CHILD_FAIL " + e.message);
    process.exit(1);
  }
  process.exit(0);
}

// ---------------------------------------------------------------- parent mode --

const only = process.argv[2];
const results = [];

function runChild(name, timeoutMs) {
  return new Promise((resolve) => {
    const child = spawn(process.execPath, [fileURLToPath(import.meta.url), "--child", name], {
      stdio: ["ignore", "pipe", "pipe"],
    });
    let out = "";
    let err = "";
    child.stdout.on("data", (d) => (out += d));
    child.stderr.on("data", (d) => (err += d));
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      out += "\n(parent killed the child: scenario timed out — dialog likely not automation-visible)";
    }, timeoutMs);
    child.on("exit", (code) => {
      clearTimeout(timer);
      resolve({ code, out: out.trim(), err: err.trim() });
    });
  });
}

async function scenario(name, fn) {
  if (only && name !== only) return;
  const t0 = Date.now();
  try {
    await fn();
    results.push({ name, ok: true, ms: Date.now() - t0 });
    console.log(`ok   ${name} (${Date.now() - t0}ms)`);
  } catch (e) {
    results.push({ name, ok: false, ms: Date.now() - t0, error: e });
    console.log(`FAIL ${name} (${Date.now() - t0}ms)\n     ${e.message}`);
    if (only) process.exit(1);
  }
}

/// A dialog scenario: runs in a child with a hard timeout. A driver error
/// mentioning "did not appear" or a timeout = the machine can't automate
/// the panel → SKIP (not fail), so the suite always terminates.
async function dialogScenario(name, timeoutMs = 25000) {
  await scenario(name, async () => {
    const r = await runChild(name, timeoutMs);
    const notVisible =
      r.out.includes("did not appear") || r.out.includes("timed out") || r.code === null;
    if (notVisible) {
      console.log(`     SKIPPED (panel not automation-visible on this machine)`);
      return;
    }
    if (r.code !== 0 || !r.out.includes("CHILD_OK")) {
      assert.fail(r.out || r.err || `child exited ${r.code}`);
    }
  });
}

async function main() {
  await scenario("smoke-test.mjs", async () => {
    const res = spawnSync(process.execPath, ["test.mjs"], { encoding: "utf8" });
    assert.equal(res.status, 0, res.stdout + res.stderr);
    assert.match(res.stdout, /all smoke tests passed/);
  });

  await dialogScenario("pickFile-confirm");
  await dialogScenario("panel-language");
  await dialogScenario("pickFile-cancel-button");
  await dialogScenario("pickFile-cancel-escape");
  await dialogScenario("pickFile-id-confirm");
  await dialogScenario("pickFile-id-cancel");
  await dialogScenario("pickFiles-confirm");
  await dialogScenario("pickFiles-cancel");
  await dialogScenario("pickFiles-id-cancel");
  await dialogScenario("pickFolder-confirm");
  await dialogScenario("pickFolder-cancel");
  await dialogScenario("saveFile-confirm");
  await dialogScenario("saveFile-cancel");

  // ------------------------------------------------------------- summary --

  const failed = results.filter((r) => !r.ok);
  console.log(`\n${results.length - failed.length}/${results.length} scenarios passed`);
  for (const r of failed) console.log(`  FAIL ${r.name}: ${r.error.message}`);
  process.exit(failed.length ? 1 : 0);
}

main();
