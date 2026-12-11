// Web → Node.js → native dialog demo, simulating the real production flow:
// a browser page (the foreground app) calls into Node over HTTP, and Node
// opens the native file dialog. Use it to check whether the dialog reliably
// floats to the front / takes focus on your platform without extra fixes.
//
// Run:   node example/web-demo.mjs
// Open:  http://localhost:8787  (keep the browser in the foreground!)
//
// What to verify:
//  1. Click a button while the browser is frontmost — does the dialog appear
//     ON TOP and focused, or behind the browser / only in the Dock/taskbar?
//  2. Click a second button while one dialog is still open (concurrency).
//  3. Cancel a dialog — the page should show `null`, not hang.

import http from "node:http";
import { pickFile, pickFiles, pickFolder, saveFile } from "../index.js";

const PORT = 8787;

const PAGE = `<!doctype html>
<html lang="zh">
<head>
<meta charset="utf-8">
<title>nfd web demo</title>
<style>
  body { font: 15px/1.6 -apple-system, sans-serif; max-width: 640px; margin: 40px auto; padding: 0 16px; }
  button { font-size: 15px; padding: 8px 16px; margin: 4px 8px 4px 0; }
  pre { background: #f5f5f5; padding: 12px; border-radius: 8px; min-height: 24px; white-space: pre-wrap; }
  .hint { color: #888; font-size: 13px; }
</style>
</head>
<body>
<h2>nfd: 浏览器 → Node.js → 原生对话框</h2>
<p class="hint">保持浏览器在前台，点下面的按钮，观察对话框是否浮到最前并获得焦点。</p>
<p>
  <button data-kind="pickFile">pickFile</button>
  <button data-kind="pickFiles">pickFiles</button>
  <button data-kind="pickFolder">pickFolder</button>
  <button data-kind="saveFile">saveFile</button>
</p>
<p class="hint">上一轮结果（null = 用户取消）：</p>
<pre id="out">（还没有操作）</pre>
<script>
  const out = document.getElementById("out");
  document.querySelectorAll("button").forEach((b) => b.addEventListener("click", async () => {
    out.textContent = "对话框已打开（等待 Node 返回…）";
    try {
      const res = await fetch("/api/dialog", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ kind: b.dataset.kind }),
      });
      const data = await res.json();
      out.textContent = JSON.stringify(data, null, 2);
    } catch (e) {
      out.textContent = "请求失败: " + e.message;
    }
  }));
</script>
</body>
</html>`;

const server = http.createServer(async (req, res) => {
  if (req.method === "GET" && req.url === "/") {
    res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
    res.end(PAGE);
    return;
  }
  if (req.method === "POST" && req.url === "/api/dialog") {
    let body = "";
    for await (const chunk of req) body += chunk;
    const { kind } = JSON.parse(body || "{}");
    const options = { title: `来自网页的选择（${kind}）` };
    try {
      const result =
        kind === "pickFile"
          ? await pickFile(options)
          : kind === "pickFiles"
            ? await pickFiles(options)
            : kind === "pickFolder"
              ? await pickFolder(options)
              : kind === "saveFile"
                ? await saveFile({ ...options, defaultName: "untitled.txt" })
                : { error: "unknown kind" };
      console.log(`[${new Date().toLocaleTimeString()}] ${kind} →`, result);
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ result }));
    } catch (e) {
      console.error(`${kind} failed:`, e);
      res.writeHead(500, { "content-type": "application/json" });
      res.end(JSON.stringify({ error: String(e) }));
    }
    return;
  }
  res.writeHead(404).end();
});

server.listen(PORT, () => {
  console.log(`打开 http://localhost:${PORT} ，让浏览器保持在前台，然后点页面上的按钮。`);
});
