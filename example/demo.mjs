// Interactive demo for @totoodev/nfd — runs under Node.js and Bun:
//
//   node example/demo.mjs              # interactive menu
//   node example/demo.mjs pickFile     # open one dialog directly
//   node example/demo.mjs pickFiles
//   node example/demo.mjs pickFolder
//   node example/demo.mjs saveFile
//
// Each call returns a Promise; the result (or `null` on cancel) is printed.
import readline from "node:readline/promises";
import { pickFile, pickFiles, pickFolder, saveFile } from "../index.js";

const DEMOS = {
  pickFolder: () =>
    pickFolder({
      title: "nfd demo — pick a folder",
      defaultPath: process.env.HOME,
    }),
  pickFile: () =>
    pickFile({
      title: "nfd demo — pick a file",
      filters: [
        { name: "Images", extensions: ["png", "jpg", "jpeg", "gif", "webp"] },
        { name: "Text", extensions: ["txt", "md"] },
      ],
    }),
  pickFiles: () =>
    pickFiles({
      title: "nfd demo — pick one or more files",
      filters: [{ name: "All supported", extensions: ["png", "jpg", "txt", "md", "pdf"] }],
    }),
  saveFile: () =>
    saveFile({
      title: "nfd demo — save a file",
      defaultName: "untitled.txt",
      filters: [{ name: "Text", extensions: ["txt"] }],
    }),
  // With `id`, the reply is `{ id, path }` / `{ id, paths }` instead of the bare
  // path(s) — `path` / `paths` is `null` on cancel but the id is still echoed,
  // so every request can be matched to its reply.
  pickFileId: () =>
    pickFile({
      id: "demo-1",
      title: "nfd demo — pick a file (reply carries the id)",
    }),
};

function show(name, result) {
  if (result === null) {
    console.log(`${name}: cancelled (null)`);
  } else if (typeof result === "object" && result !== null && "id" in result) {
    // Tagged reply: `path` / `paths` is `null` when the user cancelled.
    const picked = result.path ?? result.paths;
    console.log(
      `${name}: ${picked === null ? "cancelled" : JSON.stringify(picked)} (id=${JSON.stringify(result.id)})`
    );
  } else {
    console.log(`${name}:`, result);
  }
}

const [arg] = process.argv.slice(2);

if (arg) {
  const demo = DEMOS[arg];
  if (!demo) {
    console.error(`unknown demo ${JSON.stringify(arg)} — try one of: ${Object.keys(DEMOS).join(", ")}`);
    process.exit(1);
  }
  show(arg, await demo());
} else {
  const rl = readline.createInterface({ input: process.stdin, output: process.stdout });
  console.log("@totoodev/nfd demo — pick a dialog (Ctrl-C to quit)");
  const names = Object.keys(DEMOS);
  names.forEach((name, i) => console.log(`  ${i + 1}. ${name}`));
  const answer = (await rl.question("> ")).trim();
  const name = names[Number(answer) - 1] ?? answer;
  rl.close();
  const demo = DEMOS[name];
  if (!demo) {
    console.error(`no such demo: ${JSON.stringify(name)}`);
    process.exit(1);
  }
  show(name, await demo());
}
