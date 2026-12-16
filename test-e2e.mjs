// End-to-end test: drives REAL native dialogs and verifies what comes back.
//
// Unlike test.mjs (dialog-free smoke test), this suite opens actual file
// dialogs on the current X11 desktop and interacts with them through
// xdotool, then asserts the resolved values. It covers:
//
//   * pickFile / pickFiles / pickFolder / saveFile — confirm paths
//   * cancel via Escape — resolves to `null` (not an empty array)
//   * `id` correlation — replies echo the id (`{ id, path }` / `{ id, paths }`),
//     including on cancel where `path` / `paths` is `null`
//   * `alwaysOnTop` — the dialog window carries `_NET_WM_STATE_ABOVE` while
//     open (default), and stays unpinned with `alwaysOnTop: false`
//   * `title` reaches the dialog layer
//   * the JS event loop keeps ticking while a dialog is open (Linux)
//   * backend failure (no D-Bus) rejects with a reason instead of `null`
//   * test.mjs smoke checks under Node
//
// Requirements: Linux + X11 (`DISPLAY` set), `xdotool`, ImageMagick
// (`magick`, only used for failure screenshots), and a working dialog
// backend (xdg-desktop-portal — on DDE the dialog window is owned by the
// `dde-file-dialog` service process).
//
// WARNING: dialogs pop up on the real desktop while this runs (~20s).
// Don't touch them — every scenario asserts the value its automation
// selected, so a stray click shows up as a failure.
//
// Usage:
//   node test-e2e.mjs            # run every scenario
//   node test-e2e.mjs <name>     # run one scenario, e.g. `pickFile-confirm`
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import binding from "./index.js";

const { pickFile, pickFiles, pickFolder, saveFile } = binding;

// --------------------------------------------------------------- fixtures --

const root = mkdtempSync(join(tmpdir(), "nfd-e2e-"));
// single/ — exactly `sub/`, `a.txt`, `b.md`: deterministic icon order and
// type-to-select ("a" unambiguously matches a.txt).
const single = join(root, "single");
mkdirSync(join(single, "sub"), { recursive: true });
writeFileSync(join(single, "a.txt"), "hello A\n");
writeFileSync(join(single, "b.md"), "# hello B\n");
// multi/ — two files only, so Ctrl+A selects exactly these two.
const multi = join(root, "multi");
mkdirSync(multi, { recursive: true });
writeFileSync(join(multi, "x1.txt"), "x1\n");
writeFileSync(join(multi, "x2.txt"), "x2\n");

// ------------------------------------------------------------- xdotool glue --

const x = (args) => execFileSync("xdotool", args, { encoding: "utf8" });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Managed client windows from EWMH `_NET_CLIENT_LIST` (reparenting-proof:
 *  KWin puts clients inside frame windows, so `xwininfo -root -children`
 *  lists the frames and unmanaged shadow/helper windows, not the dialogs —
 *  driving those yields windows with no WM_CLASS and no EWMH properties). */
function clientListIds() {
  const res = spawnSync("xprop", ["-root", "_NET_CLIENT_LIST"], { encoding: "utf8" });
  if (res.status !== 0) return new Set();
  return new Set([...res.stdout.matchAll(/0x[0-9a-f]+/g)].map((m) => m[0]));
}

/** `xwininfo -id` output, or null when the window is already gone. */
function winInfo(id) {
  const res = spawnSync("xwininfo", ["-id", id], { encoding: "utf8" });
  return res.status === 0 ? res.stdout : null;
}

function winClass(id) {
  const res = spawnSync("xprop", ["-id", id, "WM_CLASS"], { encoding: "utf8" });
  return res.status === 0 ? res.stdout : "";
}

/**
 * The dialog window itself. On DDE the visible window is created by the
 * `dde-file-dialog` service (WM_CLASS contains "file-dialog") while
 * xdg-desktop-portal-dde only keeps an unmapped handle window carrying the
 * title — so we diff `_NET_CLIENT_LIST` against the pre-call snapshot and
 * take the new viewable window that is not a KWin frame.
 */
async function waitDialog(before, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    for (const id of clientListIds()) {
      if (before.has(id)) continue;
      const info = winInfo(id);
      if (!info || !/Map State: IsViewable/.test(info)) continue;
      const size = /Width: (\d+)\n\s*Height: (\d+)/.exec(info);
      if (!size || +size[1] < 500 || +size[2] < 300) continue;
      if (/kwin/i.test(winClass(id))) continue; // frame/overlay, not the dialog
      return id;
    }
    await sleep(200);
  }
  throw new Error("dialog window did not appear");
}

async function waitGone(id, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const info = winInfo(id);
    if (!info || !/Map State: IsViewable/.test(info)) return;
    await sleep(200);
  }
  throw new Error("dialog window did not close");
}

function focus(id) {
  x(["windowactivate", id]);
}

/** Type text into the focused dialog (type-to-select in the file list). */
function typeText(text) {
  x(["type", "--clearmodifiers", "--delay", "60", "--", text]);
}

function pressKeys(...keys) {
  x(["key", "--clearmodifiers", ...keys]);
}

/**
 * Click the dialog's confirm button (打开/保存). DDE's dialog puts it near
 * the bottom-right corner; offsets are fractions of the dialog geometry so
 * they follow position/size changes.
 */
function clickConfirm(id) {
  const g = /^WINDOW=\d+\nX=(-?\d+)\nY=(-?\d+)\nWIDTH=(\d+)\nHEIGHT=(\d+)/m.exec(
    x(["getwindowgeometry", "--shell", id])
  );
  assert.ok(g, "window geometry");
  const cx = +g[1] + Math.round(+g[3] * 0.92);
  const cy = +g[2] + Math.round(+g[4] * 0.95);
  x(["mousemove", String(cx), String(cy)]);
  x(["click", "1"]);
}

/** Best-effort desktop screenshot for debugging a failed scenario. */
function screenshot(name) {
  try {
    execFileSync("magick", ["import", "-window", "root", `/tmp/nfd-e2e-fail-${name}.png`]);
    console.log(`  (desktop saved to /tmp/nfd-e2e-fail-${name}.png)`);
  } catch {}
}

// ------------------------------------------------------------- scenario run --

const results = [];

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
    screenshot(name);
  }
}

/** Open a dialog and hand the window id to `drive`; awaits the settled promise. */
async function drive(promiseFactory, drive) {
  const before = clientListIds();
  const promise = promiseFactory();
  const id = await waitDialog(before);
  let value;
  try {
    value = await drive(id, promise);
  } finally {
    // If the scenario failed before awaiting the result, don't leave an
    // unhandled rejection behind.
    promise.catch(() => {});
    // If the scenario failed mid-way, make sure no dialog is left open.
    if (winInfo(id) && /Map State: IsViewable/.test(winInfo(id))) {
      try {
        focus(id);
        pressKeys("Escape");
        await waitGone(id, 5000);
      } catch {
        try { x(["windowclose", id]); } catch {}
      }
    }
  }
  return value;
}

// ---------------------------------------------------------------- scenarios --

const only = process.argv[2];

async function main() {
  await scenario("smoke-test.mjs", async () => {
    const res = spawnSync(process.execPath, ["test.mjs"], { encoding: "utf8" });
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
        () => pickFile({
          title,
          defaultPath: single,
          filters: [{ name: "Text", extensions: ["txt", "md"] }],
        }),
        async (id, promise) => {
          // `title` reaches the dialog layer: the portal handle window is
          // named after it (DDE quirk — warn-only elsewhere).
          const named = spawnSync("xdotool", ["search", "--name", title], { encoding: "utf8" });
          if (named.status !== 0) console.log(`  (warn: no window named ${JSON.stringify(title)})`);
          focus(id);
          await sleep(300);
          const beforeTicks = ticks;
          await sleep(1000);
          assert.ok(ticks - beforeTicks >= 5, `event loop alive during dialog (ticks ${ticks - beforeTicks})`);
          typeText("a"); // type-to-select: highlights a.txt
          await sleep(400);
          pressKeys("Return");
          return promise;
        }
      );
      assert.equal(got, join(single, "a.txt"));
    } finally {
      clearInterval(timer);
    }
  });

  await scenario("pickFile-cancel", async () => {
    const got = await drive(
      () => pickFile({ title: "nfd-e2e pickFile cancel", defaultPath: single }),
      async (id, promise) => {
        focus(id);
        await sleep(300);
        pressKeys("Escape");
        return promise;
      }
    );
    assert.equal(got, null);
  });

  // --- correlation id: the reply always carries the id, even on cancel ---

  await scenario("pickFile-id-confirm", async () => {
    const got = await drive(
      () => pickFile({ id: "req-1", title: "nfd-e2e pickFile id", defaultPath: single }),
      async (id, promise) => {
        focus(id);
        await sleep(300);
        typeText("a"); // type-to-select: highlights a.txt
        await sleep(400);
        pressKeys("Return");
        return promise;
      }
    );
    // Tagged shape — and the id comes back verbatim (string stays string).
    assert.deepEqual(got, { id: "req-1", path: join(single, "a.txt") });
  });

  await scenario("pickFile-id-cancel", async () => {
    const got = await drive(
      () => pickFile({ id: 2, title: "nfd-e2e pickFile id cancel", defaultPath: single }),
      async (id, promise) => {
        focus(id);
        await sleep(300);
        pressKeys("Escape");
        return promise;
      }
    );
    // Cancel with an id is still a closed loop: the object comes back with
    // `path: null` — never bare `null` — so the request can be matched.
    assert.deepEqual(got, { id: 2, path: null });
  });

  await scenario("pickFiles-id-confirm", async () => {
    const got = await drive(
      () => pickFiles({ id: "req-3", title: "nfd-e2e pickFiles id", defaultPath: multi }),
      async (id, promise) => {
        focus(id);
        await sleep(300);
        pressKeys("ctrl+a"); // select exactly x1.txt + x2.txt
        await sleep(400);
        clickConfirm(id);
        return promise;
      }
    );
    assert.deepEqual(
      { ...got, paths: [...got.paths].sort() },
      { id: "req-3", paths: [join(multi, "x1.txt"), join(multi, "x2.txt")].sort() }
    );
  });

  await scenario("pickFiles-confirm", async () => {
    const got = await drive(
      () => pickFiles({ title: "nfd-e2e pickFiles", defaultPath: multi }),
      async (id, promise) => {
        focus(id);
        await sleep(300);
        pressKeys("ctrl+a"); // select exactly x1.txt + x2.txt
        await sleep(400);
        clickConfirm(id);
        return promise;
      }
    );
    assert.deepEqual([...got].sort(), [join(multi, "x1.txt"), join(multi, "x2.txt")].sort());
  });

  await scenario("pickFiles-cancel", async () => {
    // Cancel must be `null`, not an empty array.
    const got = await drive(
      () => pickFiles({ title: "nfd-e2e pickFiles cancel", defaultPath: multi }),
      async (id, promise) => {
        focus(id);
        await sleep(300);
        pressKeys("Escape");
        return promise;
      }
    );
    assert.equal(got, null);
  });

  await scenario("pickFolder-confirm", async () => {
    const got = await drive(
      () => pickFolder({ title: "nfd-e2e pickFolder", defaultPath: single }),
      async (id, promise) => {
        focus(id);
        await sleep(300);
        typeText("sub"); // select the sub folder
        await sleep(400);
        clickConfirm(id);
        return promise;
      }
    );
    assert.equal(got, join(single, "sub"));
  });

  await scenario("pickFolder-cancel", async () => {
    const got = await drive(
      () => pickFolder({ title: "nfd-e2e pickFolder cancel", defaultPath: single }),
      async (id, promise) => {
        focus(id);
        await sleep(300);
        pressKeys("Escape");
        return promise;
      }
    );
    assert.equal(got, null);
  });

  await scenario("saveFile-confirm", async () => {
    // `defaultName` must arrive pre-filled in the name entry (its stem
    // pre-selected); confirming as-is yields defaultPath/defaultName.
    const got = await drive(
      () => saveFile({
        title: "nfd-e2e saveFile",
        defaultPath: multi,
        defaultName: "report.txt",
        filters: [{ name: "Text", extensions: ["txt"] }],
      }),
      async (id, promise) => {
        focus(id);
        await sleep(300);
        pressKeys("Return");
        return promise;
      }
    );
    assert.equal(got, join(multi, "report.txt"));
  });

  await scenario("saveFile-cancel", async () => {
    const got = await drive(
      () => saveFile({ title: "nfd-e2e saveFile cancel", defaultPath: multi, defaultName: "report.txt" }),
      async (id, promise) => {
        focus(id);
        await sleep(300);
        pressKeys("Escape");
        return promise;
      }
    );
    assert.equal(got, null);
  });

  // --- alwaysOnTop: the guard pins the dialog above other windows (X11) ---

  await scenario("alwaysOnTop-default-pins", async () => {
    const got = await drive(
      () => pickFile({ title: "nfd-e2e alwaysOnTop on", defaultPath: single }),
      async (id, promise) => {
        focus(id);
        await sleep(1500); // the guard polls every 50ms — give it time to pin
        const state = spawnSync("xprop", ["-id", id, "_NET_WM_STATE"], { encoding: "utf8" }).stdout;
        assert.match(state, /_NET_WM_STATE_ABOVE/, `dialog should be pinned ABOVE: ${state}`);
        pressKeys("Escape");
        return promise;
      }
    );
    assert.equal(got, null);
  });

  await scenario("alwaysOnTop-false-skips-pin", async () => {
    await drive(
      () => pickFile({ title: "nfd-e2e alwaysOnTop off", defaultPath: single, alwaysOnTop: false }),
      async (id, promise) => {
        focus(id);
        await sleep(1500); // same settle time as the pin case — any ABOVE is real
        const state = spawnSync("xprop", ["-id", id, "_NET_WM_STATE"], { encoding: "utf8" }).stdout;
        assert.doesNotMatch(state, /_NET_WM_STATE_ABOVE/, `dialog must not be pinned: ${state}`);
        pressKeys("Escape");
        return promise;
      }
    );
  });

  await scenario("backend-failure-rejects", async () => {
    // No session bus and no zenity: the dialog cannot be shown. This must
    // reject with the captured rfd error — a silent `null` would look like
    // a user cancel.
    const script = `
      import binding from ${JSON.stringify(join(process.cwd(), "index.js"))};
      try {
        const r = await binding.pickFile({ title: "nfd-e2e fail" });
        console.log("UNEXPECTED-RESOLVE " + JSON.stringify(r));
      } catch (e) {
        console.log("REJECTED " + String(e.message || e));
      }
    `;
    const res = spawnSync(process.execPath, ["--input-type=module", "-e", script], {
      encoding: "utf8",
      env: { ...process.env, DBUS_SESSION_BUS_ADDRESS: "unix:path=/nonexistent-nfd-e2e-bus" },
      timeout: 30000,
    });
    assert.equal(res.status, 0, res.stdout + res.stderr);
    assert.match(res.stdout, /REJECTED nfd: the native dialog failed/);
    assert.doesNotMatch(res.stdout, /UNEXPECTED-RESOLVE/);
  });

  // -------------------------------------------------------------- summary --
  console.log("\n=== e2e summary ===");
  for (const r of results) {
    console.log(`  [${r.ok ? "ok" : "FAIL"}] ${r.name} ${r.ms}ms`);
  }
  const failed = results.filter((r) => !r.ok);
  if (failed.length > 0) {
    console.log(`\n${failed.length} scenario(s) failed`);
    process.exitCode = 1;
  } else {
    console.log(`\nall ${results.length} e2e scenarios passed`);
  }
  rmSync(root, { recursive: true, force: true });
}

await main();
