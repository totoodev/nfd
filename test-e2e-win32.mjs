// End-to-end test for Windows: drives REAL native dialogs (the Win32 common
// item dialog, IFileDialog / window class #32770) and verifies what comes
// back. The Windows counterpart of test-e2e.mjs, which drives X11 dialogs
// through xdotool — that harness cannot run here (no xdotool / xprop).
//
// Instead, `scripts/e2e-win32-drive.ps1` is started once as a line-RPC
// daemon: each scenario sends JSON requests on its stdin (find dialog,
// inspect state, select shell items, click the confirm/cancel buttons,
// send a real Escape key) and gets JSON replies on its stdout. Everything
// runs against the dialog windows owned by *this* process, exactly like
// the X11 suite.
//
// Scenarios mirror test-e2e.mjs:
//
//   * pickFile / pickFiles / pickFolder / saveFile — confirm paths
//   * cancel via the real Escape keystroke — resolves to `null`
//   * `id` correlation — replies echo the id (`{ id, path }` / `{ id, paths }`),
//     including on cancel where `path` / `paths` is `null`
//   * `alwaysOnTop` — the dialog carries WS_EX_TOPMOST while open (default),
//     and stays unpinned with `alwaysOnTop: false`
//   * `title` reaches the dialog window; `defaultPath` shows in the
//     breadcrumb; `filters` show in the type combo; `defaultName` pre-fills
//     the name box
//   * the dialog takes the foreground shortly after opening (the v0.1.4 fix)
//   * the JS event loop keeps ticking while a dialog is open
//   * test.mjs smoke checks
//
// backend-failure-rejects is deliberately skipped: unlike Linux (where the
// D-Bus portal can be broken via DBUS_SESSION_BUS_ADDRESS) Windows has no
// user-mode way to make IFileDialog fail without destabilising the desktop
// session, so there is no safe way to inject that failure here.
//
// WARNING: dialogs pop up on the real desktop while this runs (~1 min).
// Don't touch them — every scenario asserts the value its automation
// selected, so a stray click shows up as a failure.
//
// Usage:
//   node test-e2e-win32.mjs            # run every scenario
//   node test-e2e-win32.mjs <name>     # run one scenario, e.g. `pickFile-confirm`
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import binding from "./index.js";

const { pickFile, pickFiles, pickFolder, saveFile } = binding;

// --------------------------------------------------------------- fixtures --

const root = mkdtempSync(join(tmpdir(), "nfd-e2e-"));
// single/ — exactly `sub/`, `a.txt`, `b.md`: deterministic list contents.
const single = join(root, "single");
mkdirSync(join(single, "sub"), { recursive: true });
writeFileSync(join(single, "a.txt"), "hello A\n");
writeFileSync(join(single, "b.md"), "# hello B\n");
// multi/ — two files only, so multi-select covers exactly these two.
const multi = join(root, "multi");
mkdirSync(multi, { recursive: true });
writeFileSync(join(multi, "x1.txt"), "x1\n");
writeFileSync(join(multi, "x2.txt"), "x2\n");

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Windows paths are case-insensitive; compare after normalising. */
const norm = (p) => String(p).replace(/\//g, "\\").toLowerCase();
const samePath = (a, b) => norm(a) === norm(b);

/** Escape is a real keystroke — it must really close the dialog. */
async function assertClosed(state) {
  await sleep(600);
  const a = await rpcOk({ action: "alive", hwnd: state.hwnd });
  assert.equal(a.alive, false, "dialog should be closed");
}

/** `{ id, path }` echo check: id strict, path compared Windows-style. */
function assertTaggedPath(got, id, expected) {
  assert.ok(got && typeof got === "object", `expected tagged result, got ${JSON.stringify(got)}`);
  assert.deepEqual(got.id, id, "id must echo verbatim");
  assert.equal(got.path !== null, true, "path must be set");
  assert.equal(samePath(got.path, expected), true, `path: got ${got.path}, want ${expected}`);
}

// ------------------------------------------------------ win32 driver RPC --

const repoRoot = dirname(fileURLToPath(import.meta.url));
const drivePs1 = join(repoRoot, "scripts", "e2e-win32-drive.ps1");

const driver = spawn(
  "powershell.exe",
  [
    "-NoProfile",
    "-NonInteractive",
    "-ExecutionPolicy",
    "Bypass",
    "-File",
    drivePs1,
  ],
  { stdio: ["pipe", "pipe", "pipe"], windowsHide: true }
);

let rpcSeq = 0;
const pending = new Map();
let driverLog = "";

driver.stdout.on("data", (buf) => {
  driverLog += buf.toString();
  let nl;
  while ((nl = driverLog.indexOf("\n")) >= 0) {
    const line = driverLog.slice(0, nl).replace(/\r$/, "");
    driverLog = driverLog.slice(nl + 1);
    if (!line.startsWith("JSON:")) continue;
    let msg;
    try {
      msg = JSON.parse(line.slice(5));
    } catch {
      continue;
    }
    const waiter = pending.get(msg.id);
    if (waiter) {
      pending.delete(msg.id);
      waiter.resolve(msg);
    }
  }
});
driver.stderr.on("data", (buf) => {
  const s = buf.toString().trim();
  if (s) console.log(`  (driver stderr: ${s.split("\n")[0]})`);
});

/** Send one request to the driver; resolves with its JSON reply. */
function rpc(request, timeoutMs = 20000) {
  const id = ++rpcSeq;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      pending.delete(id);
      reject(new Error(`driver timeout on ${request.action}`));
    }, timeoutMs);
    pending.set(id, {
      resolve: (msg) => {
        clearTimeout(timer);
        resolve(msg);
      },
    });
    driver.stdin.write(JSON.stringify({ id, ...request }) + "\n");
  });
}

async function rpcOk(request, timeoutMs) {
  const msg = await rpc(request, timeoutMs);
  assert.ok(msg.ok, `${request.action}: ${msg.error ?? "driver error"}`);
  return msg;
}

// ------------------------------------------------------------ scenario run --

const results = [];
const only = process.argv[2];

async function scenario(name, fn) {
  if (only && name !== only) return;
  const t0 = Date.now();
  try {
    await fn();
    results.push({ name, ok: true, ms: Date.now() - t0 });
    console.log(`PASS ${name} (${Date.now() - t0}ms)`);
  } catch (err) {
    results.push({ name, ok: false, ms: Date.now() - t0, err });
    console.log(`FAIL ${name} (${Date.now() - t0}ms): ${err.message}`);
  }
}

/**
 * Open a dialog (do not await the promise yet), find its window through the
 * driver, hand the state to `drive`, then await the settled promise. Any
 * dialog left open after a failed step is cancelled.
 */
async function drive(promiseFactory, drive, { title } = {}) {
  const promise = promiseFactory();
  promise.catch(() => {}); // no unhandled rejection if we bail early
  const state = await rpcOk({ action: "wait", pid: process.pid, title });
  let value;
  try {
    value = await drive(state, promise);
  } finally {
    // A dialog left open would keep stealing the foreground from the next
    // scenario (the always-on-top guard defers to sibling dialogs), so make
    // sure it is really gone: cancel first, then WM_CLOSE as a fallback.
    let alive = await rpc({ action: "alive", hwnd: state.hwnd });
    if (alive.ok && alive.alive) {
      await rpc({ action: "cancel", hwnd: state.hwnd });
      for (let i = 0; i < 10; i++) {
        await sleep(200);
        alive = await rpc({ action: "alive", hwnd: state.hwnd });
        if (!alive.ok || !alive.alive) break;
      }
    }
    alive = await rpc({ action: "alive", hwnd: state.hwnd });
    if (alive.ok && alive.alive) {
      await rpc({ action: "close", hwnd: state.hwnd });
    }
  }
  return value;
}

// ---------------------------------------------------------------- scenarios --

async function main() {
  await scenario("smoke-test.mjs", async () => {
    const res = spawnSync(process.execPath, [join(repoRoot, "test.mjs")], {
      encoding: "utf8",
    });
    assert.equal(res.status, 0, res.stdout + res.stderr);
    assert.match(res.stdout, /all smoke tests passed/);
  });

  await scenario("pickFile-confirm", async () => {
    // Also exercises `title`, `defaultPath`, `filters` and — while the
    // dialog is open — that the JS event loop keeps ticking (the blocking
    // dialog must not run on the JS thread).
    let ticks = 0;
    const timer = setInterval(() => ticks++, 100);
    try {
      const title = "nfd-e2e pickFile";
      const got = await drive(
        () =>
          pickFile({
            title,
            defaultPath: single,
            filters: [{ name: "Text", extensions: ["txt", "md"] }],
          }),
        async (state, promise) => {
          // `title` reached the dialog window itself.
          assert.equal(state.title, title, "dialog window title");
          // `defaultPath` landed in the breadcrumb.
          assert.ok(
            state.address.toLowerCase().includes(norm(single)),
            `breadcrumb should contain ${single}, got: ${state.address}`
          );
          // `filters` landed in the type combo.
          assert.match(state.filter, /Text/i, `type combo: ${state.filter}`);
          assert.match(state.filter, /txt/i, `type combo: ${state.filter}`);
          // Event loop alive while the dialog is open.
          await sleep(1000);
          assert.ok(ticks >= 5, `event loop alive during dialog (ticks ${ticks})`);
          await rpcOk({ action: "select", hwnd: state.hwnd, names: ["a.txt"] });
          await sleep(300);
          await rpcOk({ action: "ok", hwnd: state.hwnd });
          return promise;
        },
        { title }
      );
      assert.equal(samePath(got, join(single, "a.txt")), true, `got ${got}`);
    } finally {
      clearInterval(timer);
    }
  });

  await scenario("pickFile-cancel", async () => {
    const title = "nfd-e2e pickFile cancel";
    const got = await drive(
      () => pickFile({ title, defaultPath: single }),
      async (state, promise) => {
        await rpcOk({ action: "escape", hwnd: state.hwnd });
        await assertClosed(state);
        return promise;
      },
      { title }
    );
    assert.equal(got, null);
  });

  // --- correlation id: the reply always carries the id, even on cancel ---

  await scenario("pickFile-id-confirm", async () => {
    const title = "nfd-e2e pickFile id";
    const got = await drive(
      () => pickFile({ id: "req-1", title, defaultPath: single }),
      async (state, promise) => {
        await rpcOk({ action: "select", hwnd: state.hwnd, names: ["a.txt"] });
        await sleep(300);
        await rpcOk({ action: "ok", hwnd: state.hwnd });
        return promise;
      },
      { title }
    );
    // Tagged shape — and the id comes back verbatim (string stays string).
    assertTaggedPath(got, "req-1", join(single, "a.txt"));
  });

  await scenario("pickFile-id-cancel", async () => {
    const title = "nfd-e2e pickFile id cancel";
    const got = await drive(
      () => pickFile({ id: 2, title, defaultPath: single }),
      async (state, promise) => {
        await rpcOk({ action: "escape", hwnd: state.hwnd });
        await assertClosed(state);
        return promise;
      },
      { title }
    );
    // Cancel with an id is still a closed loop: the object comes back with
    // `path: null` — never bare `null` — so the request can be matched.
    assert.deepEqual(got, { id: 2, path: null });
  });

  await scenario("pickFiles-id-confirm", async () => {
    const title = "nfd-e2e pickFiles id";
    const got = await drive(
      () => pickFiles({ id: "req-3", title, defaultPath: multi }),
      async (state, promise) => {
        await rpcOk({
          action: "select",
          hwnd: state.hwnd,
          names: ["x1.txt", "x2.txt"],
        });
        await sleep(300);
        await rpcOk({ action: "ok", hwnd: state.hwnd });
        return promise;
      },
      { title }
    );
    assert.deepEqual(got.id, "req-3", "id must echo verbatim");
    assert.deepEqual(
      [...got.paths].map(norm).sort(),
      [join(multi, "x1.txt"), join(multi, "x2.txt")].map(norm).sort()
    );
  });

  await scenario("pickFiles-confirm", async () => {
    const title = "nfd-e2e pickFiles";
    const got = await drive(
      () => pickFiles({ title, defaultPath: multi }),
      async (state, promise) => {
        await rpcOk({
          action: "select",
          hwnd: state.hwnd,
          names: ["x1.txt", "x2.txt"],
        });
        await sleep(300);
        await rpcOk({ action: "ok", hwnd: state.hwnd });
        return promise;
      },
      { title }
    );
    assert.deepEqual(
      [...got].map(norm).sort(),
      [join(multi, "x1.txt"), join(multi, "x2.txt")].map(norm).sort()
    );
  });

  await scenario("pickFiles-cancel", async () => {
    // Cancel must be `null`, not an empty array.
    const title = "nfd-e2e pickFiles cancel";
    const got = await drive(
      () => pickFiles({ title, defaultPath: multi }),
      async (state, promise) => {
        await rpcOk({ action: "escape", hwnd: state.hwnd });
        await assertClosed(state);
        return promise;
      },
      { title }
    );
    assert.equal(got, null);
  });

  await scenario("pickFolder-confirm", async () => {
    const title = "nfd-e2e pickFolder";
    const got = await drive(
      () => pickFolder({ title, defaultPath: single }),
      async (state, promise) => {
        // Highlight the `sub` folder in the list and confirm: the folder
        // picker resolves the highlighted folder.
        await rpcOk({ action: "select", hwnd: state.hwnd, names: ["sub"] });
        await sleep(300);
        await rpcOk({ action: "ok", hwnd: state.hwnd });
        return promise;
      },
      { title }
    );
    assert.equal(samePath(got, join(single, "sub")), true, `got ${got}`);
  });

  await scenario("pickFolder-cancel", async () => {
    const title = "nfd-e2e pickFolder cancel";
    const got = await drive(
      () => pickFolder({ title, defaultPath: single }),
      async (state, promise) => {
        await rpcOk({ action: "escape", hwnd: state.hwnd });
        await assertClosed(state);
        return promise;
      },
      { title }
    );
    assert.equal(got, null);
  });

  await scenario("saveFile-confirm", async () => {
    // `defaultName` must arrive pre-filled in the name box; confirming
    // as-is yields defaultPath/defaultName.
    const title = "nfd-e2e saveFile";
    const got = await drive(
      () =>
        saveFile({
          title,
          defaultPath: multi,
          defaultName: "report.txt",
          filters: [{ name: "Text", extensions: ["txt"] }],
        }),
      async (state, promise) => {
        // The name box fills just after the window maps — poll briefly.
        let text = "";
        for (let i = 0; i < 20 && text !== "report.txt"; i++) {
          const name = await rpcOk({ action: "getname", hwnd: state.hwnd });
          text = name.text;
          if (text !== "report.txt") await sleep(150);
        }
        assert.equal(text, "report.txt", "defaultName pre-filled");
        await rpcOk({ action: "ok", hwnd: state.hwnd });
        return promise;
      },
      { title }
    );
    assert.equal(samePath(got, join(multi, "report.txt")), true, `got ${got}`);
  });

  await scenario("saveFile-cancel", async () => {
    const title = "nfd-e2e saveFile cancel";
    const got = await drive(
      () =>
        saveFile({
          title,
          defaultPath: multi,
          defaultName: "report.txt",
        }),
      async (state, promise) => {
        await rpcOk({ action: "escape", hwnd: state.hwnd });
        await assertClosed(state);
        return promise;
      },
      { title }
    );
    assert.equal(got, null);
  });

  // --- alwaysOnTop: the guard pins the dialog above other windows (Win32) ---

  await scenario("alwaysOnTop-default-pins", async () => {
    const title = "nfd-e2e alwaysOnTop on";
    const got = await drive(
      () => pickFile({ title, defaultPath: single }),
      async (state, promise) => {
        await sleep(800); // the guard polls every 50ms — give it time to pin
        const now = await rpcOk({ action: "info", hwnd: state.hwnd });
        assert.equal(now.topmost, true, `WS_EX_TOPMOST should be set (exstyle=0x${now.exstyle.toString(16)})`);
        await rpcOk({ action: "escape", hwnd: state.hwnd });
        return promise;
      },
      { title }
    );
    assert.equal(got, null);
  });

  await scenario("alwaysOnTop-false-skips-pin", async () => {
    const title = "nfd-e2e alwaysOnTop off";
    await drive(
      () =>
        pickFile({
          title,
          defaultPath: single,
          alwaysOnTop: false,
        }),
      async (state, promise) => {
        await sleep(800); // same settle time as the pin case — any TOPMOST is real
        const now = await rpcOk({ action: "info", hwnd: state.hwnd });
        assert.equal(now.topmost, false, `WS_EX_TOPMOST must not be set (exstyle=0x${now.exstyle.toString(16)})`);
        await rpcOk({ action: "escape", hwnd: state.hwnd });
        return promise;
      },
      { title }
    );
  });

  // --- foreground: the dialog surfaces above the app that triggered it ---

  await scenario("dialog-takes-foreground", async () => {
    const title = "nfd-e2e foreground";
    const got = await drive(
      () => pickFile({ title, defaultPath: single }),
      async (state, promise) => {
        // The guard force-activates during a 2s grace after the dialog
        // first appears; poll inside that window.
        let now = await rpcOk({ action: "info", hwnd: state.hwnd });
        for (let i = 0; i < 8 && !now.foreground; i++) {
          await sleep(250);
          now = await rpcOk({ action: "info", hwnd: state.hwnd });
        }
        assert.equal(
          now.foreground,
          true,
          "dialog should own the foreground shortly after opening"
        );
        await rpcOk({ action: "escape", hwnd: state.hwnd });
        return promise;
      },
      { title }
    );
    assert.equal(got, null);
  });

  // Skipped on Windows on purpose — see the header. There is no safe way
  // to make IFileDialog fail from user mode (the Linux suite breaks the
  // D-Bus portal instead).
  if (!only || only === "backend-failure-rejects") {
    results.push({ name: "backend-failure-rejects", ok: true, ms: 0, skipped: true });
    console.log("SKIP backend-failure-rejects (no injectable backend failure on Windows)");
  }

  // -------------------------------------------------------------- summary --
  console.log("\n=== e2e summary ===");
  for (const r of results) {
    console.log(
      `  [${r.ok ? (r.skipped ? "skip" : "ok") : "FAIL"}] ${r.name} ${r.ms}ms`
    );
  }
  const failed = results.filter((r) => !r.ok);
  if (failed.length > 0) {
    console.log(`\n${failed.length} scenario(s) failed`);
    process.exitCode = 1;
  } else {
    console.log(`\nall ${results.length} e2e scenarios passed`);
  }
}

try {
  await main();
} finally {
  driver.stdin.end();
  driver.kill();
  rmSync(root, { recursive: true, force: true });
}
