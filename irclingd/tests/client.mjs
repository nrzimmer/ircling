// A client with only what a browser has: node client.mjs <url> <token>
import assert from "node:assert/strict";

const [url, token] = process.argv.slice(2);
const socket = new WebSocket(url);
await new Promise((resolve, reject) => {
  socket.onopen = resolve;
  socket.onerror = reject;
});

const waiting = new Map();
socket.onmessage = ({ data }) => {
  const message = JSON.parse(data);
  if (message.type === "event") return;
  const { resolve, reject } = waiting.get(message.id);
  waiting.delete(message.id);
  if (message.type === "error") reject(new Error(message.message));
  else resolve(message.response);
};

let nextId = 1;
const request = (request) =>
  new Promise((resolve, reject) => {
    const id = nextId++;
    waiting.set(id, { resolve, reject });
    socket.send(JSON.stringify({ id, request }));
  });

const encoder = new TextEncoder();
const bytesOf = (line) => (line.raw ? Uint8Array.from(atob(line.raw), (c) => c.charCodeAt(0)) : encoder.encode(line.text));

async function checksum(lines) {
  const parts = lines.flatMap((line) => {
    const bytes = bytesOf(line);
    const sender = line.direction === "out" ? line.nick : "-";
    const header = `${line.seq} ${line.at} ${line.direction} ${line.complete ? 1 : 0} ${sender} ${bytes.length}\n`;
    return [encoder.encode(header), bytes, encoder.encode("\n")];
  });
  const digest = await crypto.subtle.digest("SHA-256", await new Blob(parts).arrayBuffer());
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("");
}

const hello = await request({ type: "hello", version: 1, token });
const channel = hello.conversations.find((c) => c.name === "#chan");
const log = await request({ type: "log", conversation: channel.id, range: { since: 0 }, limit: null });
assert.equal(log.end, true);
assert.equal(log.lines.at(-1).params[1], "olá 🦀");
assert.equal(log.lines.at(-2).params[1], "olá");
assert.ok(log.lines.at(-2).raw);
assert.ok(log.lines.some((line) => line.direction === "out"));

for (const conversation of hello.conversations) {
  const { lines } = await request({ type: "log", conversation: conversation.id, range: { before: conversation.last + 1 }, limit: 500 });
  const { checksums } = await request({ type: "checksum", conversation: conversation.id, ranges: [[1, conversation.last]] });
  assert.deepEqual(checksums, [await checksum(lines)]);
}
await assert.rejects(request({ type: "log", conversation: 999, range: { since: 0 }, limit: null }));
socket.close();
