import { test } from "node:test";
import assert from "node:assert";
import { spawn } from "node:child_process";
import { mkdtempSync, writeFileSync, chmodSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// A Mail.app that never answers (fake osascript sleeps) must not delay the MCP handshake:
// it used to take 30s, and the client gave up on the server.
test("initialize answers fast while osascript hangs", async () => {
  const shim = mkdtempSync(join(tmpdir(), "mail-shim-"));
  writeFileSync(join(shim, "osascript"), "#!/bin/sh\nsleep 30\n");
  chmodSync(join(shim, "osascript"), 0o755);
  const index = join(dirname(fileURLToPath(import.meta.url)), "..", "index.js");
  const p = spawn("node", [index], { stdio: ["pipe", "pipe", "ignore"], env: { ...process.env, PATH: `${shim}:${process.env.PATH}` } });
  const start = Date.now();
  const answered = new Promise((res) => p.stdout.on("data", (d) => String(d).includes('"id":1') && res()));
  p.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2024-11-05", capabilities: {}, clientInfo: { name: "t", version: "1" } } }) + "\n");
  await Promise.race([answered, new Promise((_, rej) => setTimeout(() => rej(new Error("no initialize reply in 10s")), 10000))]).finally(() => p.kill());
  assert.ok(Date.now() - start < 5000, `initialize took ${Date.now() - start}ms`);
});
