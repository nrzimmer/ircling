// The page: connects the state to the elements.

import { COMMANDS, run } from "./commands.js";
import { Connection } from "./connection.js";
import { Lines, element, fillText } from "./lines.js";
import { State, SYSTEM } from "./state.js";
import { describeVisit, showName, stripFormatting } from "./text.js";

const CURRENT = "ircling-current";
const KEYS = [
  ["Enter", "Send. With Shift, starts another line"],
  ["Tab", "Complete a nick"],
  ["Up, Down", "What you sent before"],
  ["Alt+Up, Alt+Down", "Previous and next conversation"],
  ["Alt+A", "Next conversation with unread messages"],
  ["Alt+0", "Log of the page and its connection to the daemon"],
  ["Page Up, Page Down", "Move in the log"],
  ["Click on a nick", "Address it. In the list of members, open a private conversation"],
  ["F1", "Open this help"],
];

const $ = (id) => document.getElementById(id);
const app = $("app");
const input = $("input");
/** With a mouse, the text field can have the focus without a keyboard covering the page */
const hasMouse = matchMedia("(hover: hover) and (pointer: fine)");

let raw = false;
/** Why there is no connection to the daemon */
let offline = "Connecting to the daemon...";
let wasGreeted = false;
const sent = [];
let sentPosition = 0;

const connection = new Connection(new URL("ws", location.href).href.replace(/^http/, "ws"), {
  connecting: () => state.connecting(connection.url),
  greeted(hello) {
    offline = "";
    wasGreeted = true;
    state.greeted(hello);
  },
  event: (event) => state.event(event),
  lost(reason, retry) {
    offline = "No connection to the daemon. Trying again...";
    // The browser doesn't tell why, and this is the likely reason the first time
    if (!wasGreeted) offline += ` Is it running, with "${location.origin}" in its allowed_origins?`;
    state.lost(reason, retry);
  },
  refused(code, message) {
    // The session was revoked or expired. Loading again takes the log out of the memory
    if (wasGreeted) return location.reload();
    state.record(`The daemon didn't let this page in: ${message}`, true);
    askPassword(code === "unauthorized" ? "" : message);
  },
});

const state = new State({
  request: (request) => connection.request(request),
  changed: schedule,
  isWatching: () => isLooking() && lines.atEnd,
});
state.currentId = Number(localStorage.getItem(CURRENT)) || null;

const lines = new Lines($("log"), $("lines"), schedule);

const view = {
  toggleRaw() {
    raw = !raw;
    schedule();
  },
  openHelp: () => $("help").showModal(),
  openSessions() {
    clearSessions();
    $("sessions").showModal();
  },
};

/** The page is in front of the user, and not covered by a list. */
function isLooking() {
  return document.visibilityState === "visible" && document.hasFocus() && !app.matches(".show-side, .show-members");
}

// Drawing

let isScheduled = false;

/** Draws once after everything that is happening now. */
function schedule() {
  if (isScheduled) return;
  isScheduled = true;
  setTimeout(() => {
    isScheduled = false;
    draw();
  });
}

let drawnId = null;

function draw() {
  if (app.hidden) return;
  const chat = state.current;
  if (chat && chat.info.id !== drawnId) {
    // Each conversation has its own unfinished text
    const old = state.chat(drawnId);
    if (old) old.draft = input.value;
    if (old || !input.value) input.value = chat.draft;
    fitInput();
    drawnId = chat.info.id;
    // The log of the page starts empty, so it is not the one to open the next time
    if (drawnId !== SYSTEM) localStorage.setItem(CURRENT, drawnId);
  }
  drawStatus(chat);
  drawChats();
  drawMembers(chat);
  lines.update(chat, raw, state.status.nick);
  $("older").textContent = chat?.loadingOlder || (chat?.syncing && !chat.loaded) ? "Loading..." : "";
  if (isLooking() && lines.atEnd) state.seen();
  if (lines.isNearStart()) state.older();
  $("to-end").hidden = lines.atEnd;

  const unread = [...state.chats.values()].reduce((sum, { info }) => sum + info.unread, 0);
  const elsewhere = unread - (chat?.info.unread ?? 0);
  $("elsewhere").hidden = elsewhere === 0;
  $("elsewhere").textContent = elsewhere;
  document.title = `${unread ? `(${unread}) ` : ""}${showName(chat?.info.name ?? "IRCLing")}`;
}

function drawStatus(chat) {
  const { network, connection, problem, warning, retry_at, nick } = state.status;
  let text = "";
  if (offline) text = offline;
  else if (!network) text = "Not connected to a network. Use /connect";
  else if (connection === "connecting") text = `Connecting to ${network}...`;
  else if (connection !== "online") {
    const seconds = Math.ceil((retry_at - Date.now()) / 1000);
    text = `Disconnected from ${network}${problem ? `: ${stripFormatting(problem)}` : ""}`;
    if (retry_at && seconds > 0) {
      text += ` (trying again in ${seconds} s)`;
      clearTimeout(drawStatus.timer);
      drawStatus.timer = setTimeout(schedule, 1000);
    }
  } else if (chat?.info.kind === "channel" && !chat.info.joined) text = "You are not in this channel";
  if (warning && !offline) text = `⚠ ${stripFormatting(warning)}${text ? ` | ${text}` : ""}`;
  if (raw && chat !== state.system) text += `${text ? " | " : ""}Showing the lines as they were. /log goes back`;
  if ($("status").textContent !== text) $("status").textContent = text;

  $("name").textContent = showName(chat?.info.name ?? "");
  const topic = chat ? chat.info.topic || (chat.info.kind === "private" ? "Private conversation" : "") : "";
  if ($("topic").dataset.text !== topic) {
    $("topic").dataset.text = topic;
    $("topic").replaceChildren();
    fillText($("topic"), topic);
  }
  $("nick").textContent = showName(nick ?? "");
  $("leave").hidden = !chat || chat === state.system;
}

let chatsShown = "";

function drawChats() {
  const list = state.list().map(({ info }) => ({
    id: info.id,
    name: info.name,
    kind: info.kind,
    unread: info.unread,
    away: info.kind === "channel" && !info.joined,
    current: info.id === state.currentId,
  }));
  const now = JSON.stringify(list);
  // Making it again would lose the focus
  if (now === chatsShown) return;
  chatsShown = now;
  const items = list.map(({ id, name, kind, unread, away, current }) => {
    const item = element("li", kind);
    item.classList.toggle("unread", unread > 0);
    item.classList.toggle("away", away);
    const button = element("button");
    button.append(element("span", "name", showName(name)));
    if (unread) button.append(element("span", "badge", unread > 999 ? "999+" : String(unread)));
    if (current) button.setAttribute("aria-current", "true");
    button.onclick = () => goTo(id);
    item.append(button);
    return item;
  });
  $("chats").replaceChildren(...items);
}

const RANKS = "~&@%+";
let membersShown = "";

function drawMembers(chat) {
  app.classList.toggle("no-members", chat?.info.kind !== "channel");
  const rank = (symbol) => (symbol && RANKS.includes(symbol) ? RANKS.indexOf(symbol) : RANKS.length);
  const members = [...(chat?.members ?? [])].sort(
    ([a, x], [b, y]) => rank(x) - rank(y) || a.localeCompare(b, undefined, { sensitivity: "base" }),
  );
  const now = JSON.stringify([chat?.info.id, members]);
  if (now === membersShown) return;
  membersShown = now;
  $("count").textContent = `${members.length} ${members.length === 1 ? "member" : "members"}`;
  const items = members.map(([nick, symbol]) => {
    const item = element("li");
    const button = element("button");
    button.append(element("span", "symbol", symbol), element("span", "name", showName(nick)));
    button.onclick = () => {
      hideLists();
      state.query(nick);
    };
    item.append(button);
    return item;
  });
  $("nicks").replaceChildren(...items);
}

// Moving

function goTo(id) {
  hideLists();
  state.show(id);
  focusInput();
}

function step(count) {
  const list = state.list();
  const position = list.findIndex(({ info }) => info.id === state.currentId);
  if (list.length) goTo(list[(position + count + list.length) % list.length].info.id);
}

function goToUnread() {
  const list = state.list();
  const position = list.findIndex(({ info }) => info.id === state.currentId);
  const next = [...list.slice(position + 1), ...list.slice(0, position + 1)].find(({ info }) => info.unread > 0);
  if (next) goTo(next.info.id);
}

function hideLists() {
  app.classList.remove("show-side", "show-members");
  schedule();
}

function focusInput() {
  if (hasMouse.matches) input.focus();
}

$("show-side").onclick = () => app.classList.add("show-side");
$("show-members").onclick = () => app.classList.add("show-members");
$("shade").onclick = hideLists;
$("topic").onclick = () => $("topic").classList.toggle("whole");
$("to-end").onclick = () => {
  lines.toEnd();
  schedule();
};
$("lines").onclick = ({ target }) => {
  const { nick } = target.dataset;
  if (!nick) return;
  const isStart = input.selectionStart === 0;
  input.setRangeText(isStart ? `${nick}: ` : `${nick} `, input.selectionStart, input.selectionEnd, "end");
  input.focus();
  fitInput();
};
$("leave").onclick = async () => {
  const chat = state.current;
  if (!chat) return;
  if (chat.info.joined) {
    if (!(await confirm(`Leave ${showName(chat.info.name)}? The log is kept.`, "Leave"))) return;
  }
  state.leave(chat.info.id);
};

addEventListener("keydown", (event) => {
  if (app.hidden || document.querySelector("dialog[open]")) return;
  const { key, altKey, ctrlKey, metaKey } = event;
  const page = $("log").clientHeight * 0.9;
  const keys = {
    F1: view.openHelp,
    Escape: hideLists,
    PageUp: () => $("log").scrollBy(0, -page),
    PageDown: () => $("log").scrollBy(0, page),
  };
  const altKeys = { ArrowUp: () => step(-1), ArrowDown: () => step(1), a: goToUnread, 0: () => goTo(SYSTEM) };
  const action = altKey ? altKeys[key] : !ctrlKey && !metaKey && keys[key];
  if (!action) return;
  event.preventDefault();
  action();
});

// Writing

function fitInput() {
  input.style.height = "auto";
  input.style.height = `${input.scrollHeight + 2}px`;
}

function send() {
  const text = input.value;
  if (!text.trim()) return;
  // Stays there to be sent later
  if (!state.connected) return state.note("Not connected to the daemon");
  input.value = "";
  fitInput();
  sent.push(text);
  sentPosition = sent.length;
  lines.toEnd();
  run(state, view, text);
}

function recall(step) {
  const position = sentPosition + step;
  if (position < 0 || position > sent.length) return;
  sentPosition = position;
  input.value = sent[position] ?? "";
  fitInput();
}

let completion = null;

/** Completes the nick before the cursor. Again, goes to the next one. */
function complete() {
  const end = input.selectionStart;
  if (completion?.end !== end || completion.value !== input.value) {
    const start = input.value.slice(0, end).search(/\S*$/);
    const typed = input.value.slice(start, end).toLowerCase();
    if (!typed) return;
    const chat = state.current;
    const nicks = chat?.info.kind === "private" ? [chat.info.name] : [...(chat?.members.keys() ?? [])];
    // Who spoke last comes first
    const spoke = new Map(chat?.lines.map((line) => [line.nick, line.seq]));
    const found = nicks.filter((nick) => nick.toLowerCase().startsWith(typed));
    found.sort((a, b) => (spoke.get(b) ?? 0) - (spoke.get(a) ?? 0) || a.localeCompare(b));
    completion = { start, found, next: 0 };
  }
  const { start, found } = completion;
  if (found.length === 0) return;
  const nick = found[completion.next++ % found.length];
  input.setRangeText(start === 0 ? `${nick}: ` : `${nick} `, start, end, "end");
  Object.assign(completion, { end: input.selectionStart, value: input.value });
}

$("composer").onsubmit = (event) => {
  event.preventDefault();
  send();
  input.focus();
};
input.oninput = fitInput;
input.onkeydown = (event) => {
  if (event.isComposing || event.altKey || event.ctrlKey) return;
  const isRecalling = !input.value || input.value === sent[sentPosition];
  if (event.key === "Enter" && !event.shiftKey) send();
  else if (event.key === "Tab" && !event.shiftKey && input.value) complete();
  else if (event.key === "ArrowUp" && isRecalling) recall(-1);
  else if (event.key === "ArrowDown" && isRecalling) recall(1);
  else return;
  event.preventDefault();
};

// Dialogs

/** Opens a dialog and resolves with the button used. */
function ask(dialog) {
  dialog.returnValue = "cancel";
  dialog.showModal();
  return new Promise((resolve) => dialog.addEventListener("close", () => resolve(dialog.returnValue), { once: true }));
}

/** Asks something, where `action` is the button that agrees. */
async function confirm(question, action) {
  $("question").textContent = question;
  $("confirm-ok").textContent = action;
  return (await ask($("confirm"))) === "ok";
}

/** Neither the password nor what it showed stay in the page. */
function clearSessions() {
  $("sessions-password").value = "";
  $("sessions-problem").textContent = "";
  $("sessions-lists").hidden = $("log-out-others").hidden = $("log-out-all").hidden = true;
  $("connected").replaceChildren();
  $("visits").replaceChildren();
}

/** Sends a request with the password of the dialog. Returns the answer, or null after showing the problem. */
async function askWithPassword(type) {
  $("sessions-problem").textContent = "";
  try {
    return await connection.request({ type, password: $("sessions-password").value });
  } catch (error) {
    $("sessions-problem").textContent = error.message;
    return null;
  }
}

function fillVisits(list, visits, now) {
  const items = visits.map((visit) => {
    const [name, details] = describeVisit(visit, now);
    const item = element("li");
    item.append(element("div", "", name), element("div", "muted", details));
    return item;
  });
  list.replaceChildren(...(items.length ? items : [element("li", "muted", "Nobody yet")]));
}

$("sessions").querySelector("form").onsubmit = async (event) => {
  event.preventDefault();
  const answer = await askWithPassword("sessions");
  // It may have been closed meanwhile
  if (!answer || !$("sessions").open) return;
  fillVisits($("connected"), answer.connected, Date.now());
  fillVisits($("visits"), answer.history, null);
  $("sessions-lists").hidden = $("log-out-others").hidden = $("log-out-all").hidden = false;
};
$("log-out-others").onclick = async () => {
  if (!$("sessions-password").reportValidity()) return;
  if (!(await confirm("Log out all the other browsers? This one gets a new session, so a copy of its cookie stops working too.", "Log out others"))) return;
  // Not by the WebSocket, which can't change the cookie
  const problem = await post("login", { password: $("sessions-password").value, only: true });
  $("sessions-problem").textContent = problem;
  if (problem) return;
  $("sessions").close();
  state.note("The other browsers were logged out, and this one has a new session");
  // With the new cookie, since the daemon is about to end this connection
  connection.start();
};
$("log-out-all").onclick = async () => {
  if (!$("sessions-password").reportValidity()) return;
  if (!(await confirm("Log out all the browsers, this one too? The password will be needed to enter again.", "Log out all"))) return;
  if (!(await askWithPassword("log_out_pages"))) return;
  connection.stop();
  localStorage.removeItem(CURRENT);
  location.reload();
};
$("close-sessions").onclick = () => $("sessions").close();
$("sessions").addEventListener("close", clearSessions);

$("open-new").onclick = async () => {
  hideLists();
  $("target").value = "";
  // Enter would use the first button, which is the one to cancel
  $("target").onkeydown = (event) => {
    if (event.key !== "Enter" || event.isComposing) return;
    event.preventDefault();
    if ($("target").reportValidity()) $("new").close("ok");
  };
  const answer = await ask($("new"));
  const target = $("target").value.trim();
  if (answer !== "ok" || !target) return;
  if (/^[#&+!]/.test(target)) state.join(...target.split(/\s+/, 2));
  else state.query(target);
};

$("open-help").onclick = view.openHelp;
$("help").addEventListener("close", async () => {
  if ($("help").returnValue === "sessions") {
    $("help").returnValue = "";
    return view.openSessions();
  }
  if ($("help").returnValue !== "logout") return;
  $("help").returnValue = "";
  // Only the daemon can end the session and erase its cookie
  const problem = await post("logout");
  if (problem) return state.note(`Still logged in: ${problem}`);
  connection.stop();
  localStorage.removeItem(CURRENT);
  // Without anything of the log in memory
  location.reload();
});

function describeAll(list, pairs) {
  for (const [term, description] of pairs) list.append(element("dt", "", term), element("dd", "", description));
}
describeAll($("keys"), KEYS);
describeAll(
  $("commands"),
  COMMANDS.map(({ usage, description, names }) => {
    const others = names.slice(1).map((name) => `/${name}`);
    return [usage, others.length ? `${description}. Also ${others.join(", ")}` : description];
  }),
);

// Connection

/** Sends something to the daemon outside of the WebSocket. Resolves with what went wrong, or nothing. */
async function post(path, content = {}) {
  try {
    const answer = await fetch(new URL(path, location.href), { method: "POST", body: JSON.stringify(content) });
    if (answer.ok) return "";
    const isText = answer.headers.get("Content-Type")?.startsWith("text/plain");
    // The proxy answers with a page
    return (isText && (await answer.text())) || (answer.status === 429 ? "Too many attempts. Try again later" : `Error ${answer.status} from the server`);
  } catch {
    return "No connection to the server";
  }
}

function askPassword(problem = "") {
  app.hidden = true;
  $("login").hidden = false;
  $("login-problem").textContent = problem;
  $("password").value = "";
  $("password").focus();
}

function enter() {
  $("login").hidden = true;
  app.hidden = false;
  connection.start();
  schedule();
  focusInput();
}

$("login").onsubmit = async (event) => {
  event.preventDefault();
  const password = $("password").value;
  const button = $("login").querySelector("button");
  if (!password || button.disabled) return;
  button.disabled = true;
  $("login-problem").textContent = "";
  const problem = await post("login", { password });
  button.disabled = false;
  if (problem) return askPassword(problem);
  $("password").value = "";
  enter();
};

// Phones stop the page in the background, and the connection dies without telling
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "visible") connection.check();
  schedule();
});
addEventListener("pageshow", (event) => event.persisted && connection.check());
addEventListener("online", () => connection.check());
addEventListener("focus", schedule);

// Safari puts the keyboard over the page instead of making it smaller
visualViewport?.addEventListener("resize", () => {
  if (visualViewport.scale !== 1) return;
  document.documentElement.style.setProperty("--height", `${visualViewport.height}px`);
  scrollTo(0, 0);
});

// Older versions kept the token of the daemon here
localStorage.removeItem("crust-token");
// Only with HTTPS or in the same computer. Otherwise, the password would pass without encryption
if (!isSecureContext) {
  askPassword("This page needs HTTPS, to protect the password.");
  for (const field of $("login").querySelectorAll("input, button")) field.disabled = true;
} else enter();
