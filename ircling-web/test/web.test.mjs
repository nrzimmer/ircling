// node --test ircling-web/test/web.test.mjs
import assert from "node:assert/strict";
import { test } from "node:test";

import { run } from "../public/commands.js";
import { State, SYSTEM } from "../public/state.js";
import { describe, describeVisit, findLinks, lasted, mentions, parseFormatting, showCodes, showName, stripFormatting } from "../public/text.js";

const line = (seq, params = ["#c", `m${seq}`], more = {}) => ({
  seq, at: seq, direction: "in", complete: true, text: "text", nick: "a", command: "PRIVMSG", params, ...more,
}); // prettier-ignore
const lines = (from, to) => Array.from({ length: to - from + 1 }, (_, i) => line(from + i));
const info = (id, more = {}) => ({
  id, network: "Net", kind: "channel", name: `#c${id}`, open: true, joined: true, topic: "", modes: "", last: 0, read: 0, unread: 0, ...more,
}); // prettier-ignore
const hello = (conversations, more = {}) => ({
  database: "d", status: { network: "Net", connection: "online", nick: "me" }, networks: [], conversations, members: [], ...more,
}); // prettier-ignore

/** A state whose requests are answered by the test. */
function setup(watching = false) {
  const requests = [];
  const state = new State({
    request: (request) => new Promise((resolve, reject) => requests.push({ request, resolve, reject })),
    changed: () => {},
    isWatching: () => watching,
  });
  const next = async (type, answer) => {
    const { request, resolve, reject } = requests.shift();
    assert.equal(request.type, type);
    if (answer instanceof Error) reject(answer);
    else resolve(answer);
    await new Promise((resolve) => setImmediate(resolve));
    return request;
  };
  const add = (conversation, lines) => state.event({ type: "lines", conversation, lines });
  return { state, requests, next, add };
}
const seqs = (chat) => chat.lines.map((line) => line.seq);

test("describes lines", () => {
  const show = (command, params, more) => describe(line(1, params, { command, ...more }), "channel");
  assert.deepEqual(show("PRIVMSG", ["#c", "\x01ACTION waves\x01"]), { type: "action", nick: "a", text: "waves", own: false });
  assert.equal(show("PRIVMSG", ["#c", "hi"], { direction: "out" }).own, true);
  assert.equal(show("KICK", ["#c", "b", "out"]).text, "← b was kicked by a (out)");
  assert.equal(show("PART", ["#c"]).text, "← a left");
  assert.equal(show("372", ["me", "- motd"]).text, "- motd");
  assert.equal(show("366", ["me", "#c", "End"]), null);
  assert.equal(show("MODE", ["#c"], { direction: "out" }), null);
  assert.equal(show(null, [], { text: ":broken" }).text, ":broken");
});

test("formatting", () => {
  assert.deepEqual(parseFormatting("a\x02b\x034,1c\x03d\x0fe"), [
    { text: "a", styles: [], fg: null, bg: null },
    { text: "b", styles: ["bold"], fg: null, bg: null },
    { text: "c", styles: ["bold"], fg: 4, bg: 1 },
    { text: "d", styles: ["bold"], fg: null, bg: null },
    { text: "e", styles: [], fg: null, bg: null },
  ]);
  assert.equal(stripFormatting("\x0312,x\x1b[2J\x9b\x7f olá 🦀"), ",x[2J olá 🦀");
});

test("shows what deceives", () => {
  assert.equal(stripFormatting("a_\u202egpj.exe\u2069 שלום 👩\u200d💻"), "a_gpj.exe שלום 👩\u200d💻");
  assert.equal(showName("an\u200ba\u202eé"), "an·a·é");
  assert.equal(showCodes("a\u202eb\u200b\u{e0041}"), "a<U+202E>b<U+200B><U+E0041>");
  assert.deepEqual(findLinks("http://a/\u200bb"), [{ text: "http://a/%E2%80%8Bb", url: "http://a/%E2%80%8Bb" }]);
  const join = describe(line(1, ["#c"], { command: "JOIN", nick: "a\u200b" }), "channel");
  assert.equal(join.text, "→ a· joined");
});

test("links and mentions", () => {
  assert.deepEqual(findLinks("see (https://a.b/c_(d)), ok"), [
    { text: "see (" },
    { text: "https://a.b/c_(d)", url: "https://a.b/c_(d)" },
    { text: "), ok" },
  ]);
  assert.deepEqual(findLinks("javascript:alert(1) http://"), [{ text: "javascript:alert(1) http://" }]);
  assert.ok(mentions("hey \x02Fulgore_\x02: hi", "fulgore_"));
  assert.ok(!mentions("_Fulgore_ and Fulgore__", "Fulgore_"));
  assert.ok(mentions("a|b[]?", "a|b[]"));
});

test("loads the end, then the older ones", async () => {
  const { state, requests, next, add } = setup();
  state.greeted(hello([info(1, { last: 300, read: 300 })]));
  // Comes before the answer, which has it too
  add(1, [line(301)]);
  const first = await next("log", { lines: lines(102, 301), end: false });
  assert.deepEqual([first.range, first.limit], [{ before: Number.MAX_SAFE_INTEGER }, 200]);
  add(1, [line(302)]);
  state.older();
  state.older();
  assert.equal(requests.length, 1);
  add(1, [line(303)]);
  const older = await next("log", { lines: lines(1, 101), end: true });
  assert.deepEqual(older.range, { before: 102 });
  assert.deepEqual(seqs(state.current), seqs({ lines: lines(1, 303) }));
  state.older();
  assert.equal(requests.length, 0);
  assert.equal(state.current.info.unread, 3);
  assert.equal(state.current.marker, 300);
});

test("comes back with only what is missing", async () => {
  const { state, next, add } = setup();
  const lost = Object.assign(new Error("lost"), { code: "lost" });
  state.greeted(hello([info(1, { last: 5 }), info(2, { last: 9 })]));
  await next("log", { lines: lines(1, 5), end: true });
  state.current.draft = "typing";
  state.older();
  state.lost();
  state.greeted(hello([info(1, { last: 7 }), info(2, { last: 9 })]));
  assert.deepEqual((await next("log", { lines: lines(6, 7), end: false })).range, { after: 5 });
  assert.deepEqual([seqs(state.current), state.current.complete, state.current.draft], [[1, 2, 3, 4, 5, 6, 7], true, "typing"]);
  // A gap in the events
  add(1, [line(9)]);
  assert.deepEqual((await next("log", { lines: lines(8, 9), end: false })).range, { after: 7 });
  assert.deepEqual(seqs(state.current), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
  // Too much was missing
  state.lost();
  state.greeted(hello([info(1, { last: 5000 })]));
  await next("log", { lines: lines(4001, 5000), end: false });
  assert.deepEqual([state.current.lines.length, state.current.complete], [1000, false]);
  // The connection fell while waiting
  state.lost();
  state.greeted(hello([info(1, { last: 5000 })]));
  await next("log", lost);
  assert.equal(state.current.syncing, false);
  // Another log
  state.lost();
  state.greeted(hello([info(1, { last: 2 })], { database: "other" }));
  assert.deepEqual(state.current.lines, []);
});

test("unread and read", async () => {
  const { state, requests, next, add } = setup(true);
  state.greeted(hello([info(1), info(2, { last: 1, read: 1 })]));
  await next("log", { lines: [], end: true });
  add(1, [line(1)]);
  assert.equal(state.current.marker, null);
  state.seen();
  assert.equal((await next("mark_read", { type: "ok" })).seq, 1);
  state.seen();
  assert.equal(requests.length, 0);
  add(2, [line(2), line(3, ["#c", "x"], { command: "JOIN" }), line(4)]);
  const other = state.chats.get(2);
  assert.deepEqual([other.info.unread, other.marker], [2, 1]);
  state.event({ type: "read", conversation: 2, seq: 4 });
  assert.deepEqual([other.info.unread, other.marker], [0, null]);
});

test("commands", async () => {
  const { state, requests, next } = setup();
  const say = async (text) => run(state, {}, text);
  state.greeted(hello([info(1), info(3, { kind: "server", name: "Net", joined: false })]));
  await next("log", { lines: [], end: true });
  say("//slash\n\nsecond");
  assert.equal((await next("send", { type: "ok" })).text, "/slash");
  assert.equal((await next("send", { type: "ok" })).text, "second");
  say("/me waves");
  assert.equal((await next("send", { type: "ok" })).action, true);
  say("/join other key");
  assert.deepEqual(await next("join", { type: "ok" }), { type: "join", channel: "other", key: "key" });
  state.event({ type: "conversation", conversation: info(2, { name: "#Other" }) });
  assert.equal(state.currentId, 2);
  await next("log", { lines: [], end: true });
  say("/connect irc.x.org +6697");
  const network = { name: "irc.x.org", address: "irc.x.org", port: 6697, tls: true };
  assert.deepEqual((await next("set_network", { type: "ok" })).network, network);
  assert.equal((await next("connect", { type: "ok" })).network, "irc.x.org");
  for (const wrong of ["/connect a b", "/connect a 99999", "/nope", "/me", "/nick a b", "/join"]) await say(wrong);
  assert.equal(requests.length, 0);
  assert.equal(state.current.notes.length, 6);
  // Leaving takes it out of the list when the server confirms
  state.leave(2);
  await next("part", { type: "ok" });
  assert.equal(requests.length, 0);
  state.event({ type: "conversation", conversation: info(2, { joined: false }) });
  assert.equal(state.currentId, 3);
  await next("log", { lines: [], end: true });
  assert.equal((await next("close", { type: "ok" })).conversation, 2);
  await say("to nobody");
  assert.equal(state.current.notes.at(-1).text, "Not in this conversation");
});

test("closes from a conversation down", async () => {
  const { state, requests, next } = setup();
  const person = (id, name) => info(id, { kind: "private", name, joined: false });
  state.currentId = 5;
  state.greeted(hello([info(1, { kind: "server", name: "Net", joined: false }), info(2), info(3, { joined: false }), person(4, "a"), person(5, "b"), person(6, "c")]));
  await next("log", { lines: [], end: true });
  run(state, {}, "/closebelow");
  assert.equal(state.currentId, 4);
  await next("log", { lines: [], end: true });
  for (const id of [5, 6]) {
    assert.equal((await next("close", { type: "ok" })).conversation, id);
    state.event({ type: "conversation", conversation: { ...state.chats.get(id).info, open: false } });
  }
  assert.equal(requests.length, 0);
  // The channels we are in stay, even the one where this is asked
  state.show(2);
  await next("log", { lines: [], end: true });
  run(state, {}, "/closebelow");
  assert.equal(state.currentId, 2);
  for (const id of [3, 4]) {
    assert.equal((await next("close", { type: "ok" })).conversation, id);
    state.event({ type: "conversation", conversation: { ...state.chats.get(id).info, open: false } });
  }
  await run(state, {}, "/closebelow");
  assert.deepEqual([requests.length, state.current.notes.length], [0, 1]);
  state.show(SYSTEM);
  await run(state, {}, "/closebelow");
  assert.equal(requests.length, 0);
});

test("describes who is connected", () => {
  const visit = { name: "web-1", what: "Firefox in Linux", address: "192.0.2.7", since: 0, until: null, own: true };
  const [name, details] = describeVisit(visit, 3_600_000);
  assert.equal(name, "web-1 (this one)");
  assert.match(details, /^192\.0\.2\.7 \| Firefox in Linux \| .+ \| 1 h$/);
  assert.match(describeVisit(visit)[1], /until the daemon stopped$/);
  assert.match(describeVisit({ ...visit, until: 60_000 })[1], /1 min$/);
});

test("the log of the page", async () => {
  const { state, requests, next, add } = setup(true);
  const last = () => state.system.lines.at(-1);
  state.connecting("ws://x/ws");
  assert.deepEqual([state.current, state.list()], [undefined, [state.system]]);
  state.lost("no answer in 20 s", 2000);
  assert.deepEqual([last().text, last().isProblem], ["Failed to connect to the daemon: no answer in 20 s. Trying again in 2 s", true]);
  // It is never the one chosen by itself
  state.greeted(hello([info(3, { kind: "server", name: "Net" })]));
  assert.equal(state.currentId, 3);
  assert.equal(last().text, "Connected to the daemon. 1 conversation in the log");
  await next("log", { lines: lines(1, 2), end: true });
  assert.match(last().text, /^Received 2 lines of Net, .+ to .+, in \d+ ms$/);
  add(3, [line(5)]);
  assert.match(last().text, /^The lines 3 to 4 of Net didn't arrive/);
  await next("log", { lines: lines(3, 5), end: false });
  // Nothing about it is asked to the daemon, and it stays when the connection comes back
  state.show(SYSTEM);
  state.seen();
  state.older();
  state.lost("closed", 1000);
  assert.match(last().text, /^Lost the connection to the daemon after 0 s: closed/);
  state.greeted(hello([info(3)]));
  assert.deepEqual([state.currentId, requests.length], [SYSTEM, 0]);
  await run(state, {}, "hi");
  assert.equal(last().text, "Not in this conversation");
  for (let i = 0; i < 1100; i++) state.record("x");
  assert.equal(state.system.lines.length, 1000);
  assert.deepEqual([0, 59, 300, 3661, 90061, 86400].map((s) => lasted(s * 1000)), ["0 s", "59 s", "5 min", "1 h 1 min", "1 d 1 h", "1 d"]);
});
