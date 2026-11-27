// Local multi-target build helper.
//
// Builds the native binding for every target this host *can* produce and
// places the artifacts next to index.js using the same file names the CI
// workflow produces (so the generated loader picks them up):
//
//   darwin-arm64        native on an Apple Silicon Mac
//   darwin-x64          cross from Apple Silicon (rustup target is enough)
//   linux-x64-gnu       cross: needs zig + cargo-zigbuild (glibc 2.17 baseline)
//   linux-arm64-gnu     cross: needs zig + cargo-zigbuild (glibc 2.17 baseline)
//   win32-*             needs an MSVC host — use CI
//
// Usage:
//   node scripts/build-local.mjs            # everything possible
//   node scripts/build-local.mjs aarch64-apple-darwin   # selected targets
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const pkgDir = dirname(dirname(fileURLToPath(import.meta.url)));

// Explicit glibc baseline for Linux targets. The `.2.17` suffix passed to
// cargo-zigbuild is REQUIRED: without it the artifacts pick up GLIBC_2.29+
// symbol versions and fail to load on glibc 2.28 systems (Kylin V10 / UOS).
const LINUX_GLIBC = "2.17";

const TARGETS = [
  {
    triple: "aarch64-apple-darwin",
    out: "nfd.darwin-arm64.node",
    artifact: "libnfd.dylib",
    kind: "native",
  },
  {
    triple: "x86_64-apple-darwin",
    out: "nfd.darwin-x64.node",
    artifact: "libnfd.dylib",
    kind: "cross",
  },
  {
    triple: "x86_64-pc-windows-msvc",
    out: "nfd.win32-x64-msvc.node",
    artifact: "nfd.dll",
    kind: "msvc",
  },
  {
    triple: "aarch64-pc-windows-msvc",
    out: "nfd.win32-arm64-msvc.node",
    artifact: "nfd.dll",
    kind: "msvc",
  },
  {
    triple: "x86_64-unknown-linux-gnu",
    out: "nfd.linux-x64-gnu.node",
    artifact: "libnfd.so",
    kind: "zig",
  },
  {
    triple: "aarch64-unknown-linux-gnu",
    out: "nfd.linux-arm64-gnu.node",
    artifact: "libnfd.so",
    kind: "zig",
  },
];

function run(cmd, args) {
  return spawnSync(cmd, args, { cwd: pkgDir, stdio: "inherit" }).status === 0;
}

function capture(cmd, args) {
  const res = spawnSync(cmd, args, { cwd: pkgDir, encoding: "utf8" });
  return (res.stdout || "") + (res.stderr || "");
}

function installedTargets() {
  return capture("rustup", ["target", "list", "--installed"])
    .split(/\r?\n/)
    .map((s) => s.trim())
    .filter(Boolean);
}

function hasTool(cmd, args) {
  return spawnSync(cmd, args).status === 0;
}

const requested = process.argv.slice(2);
const results = [];

for (const t of TARGETS) {
  if (requested.length > 0 && !requested.includes(t.triple)) {
    continue;
  }

  if (t.kind === "msvc") {
    results.push({ target: t.triple, status: "skip", note: "needs an MSVC host — use the CI workflow" });
    continue;
  }
  if (t.triple.includes("apple") && process.platform !== "darwin") {
    results.push({ target: t.triple, status: "skip", note: "requires macOS — use the CI workflow" });
    continue;
  }
  if (t.kind === "zig" && !hasTool("cargo", ["zigbuild", "--version"])) {
    results.push({
      target: t.triple,
      status: "skip",
      note: "needs `pip install ziglang` + `cargo install cargo-zigbuild`",
    });
    continue;
  }

  if (!installedTargets().includes(t.triple)) {
    const added = run("rustup", ["target", "add", t.triple]);
    if (!added) {
      results.push({ target: t.triple, status: "skip", note: "rustup target add failed" });
      continue;
    }
  }

  const buildOk =
    t.kind === "zig"
      ? run("cargo", ["zigbuild", "--target", `${t.triple}.${LINUX_GLIBC}`, "--release"])
      : run("cargo", ["build", "--target", t.triple, "--release"]);
  if (!buildOk) {
    results.push({ target: t.triple, status: "fail", note: "build failed" });
    continue;
  }

  const built = join(pkgDir, "target", t.triple, "release", t.artifact);
  if (!existsSync(built)) {
    results.push({ target: t.triple, status: "fail", note: `artifact missing: ${built}` });
    continue;
  }
  copyFileSync(built, join(pkgDir, t.out));
  results.push({ target: t.triple, status: "ok", note: t.out });
}

console.log("\n=== build-local summary ===");
for (const r of results) {
  console.log(`  [${r.status}] ${r.target}  ${r.note}`);
}
if (results.some((r) => r.status === "ok")) {
  console.log("\nRun `node test.mjs` (or `bun test.mjs`) to smoke-test the host-architecture binding.");
}
