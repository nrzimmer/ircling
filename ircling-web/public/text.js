// How the lines of IRC are read by people. Here everything is data: only the view makes elements.

// Characters that make the text around them be shown in another order. Languages written from right to left don't
// depend on them.
const REORDERING = /[\u202a-\u202e\u2066-\u2069]/g;
// The ones above and the ones that are not seen. Some languages and emojis need them, but they can make two names
// look the same.
const HIDDEN =
  /[\u202a-\u202e\u2066-\u2069\xad\u034f\u061c\u115f\u1160\u17b4\u17b5\u180b-\u180f\u200b-\u200f\u2060-\u2065\u206a-\u206f\u3164\ufe00-\ufe0f\ufeff\uffa0\u{e0000}-\u{e0fff}]/gu;

/** A name with a dot in place of what can't be seen, so that it doesn't look like another one. */
export const showName = (name) => name.replace(HIDDEN, "·");

/** A text with the codes of what can't be seen, except the formatting. */
export const showCodes = (text) =>
  text.replace(HIDDEN, (ch) => `<U+${ch.codePointAt(0).toString(16).toUpperCase().padStart(4, "0")}>`);

/** Splits a CTCP message in command and arguments, or returns null. */
function parseCtcp(text) {
  const match = /^\x01([^ \x01]+) ?([^]*?)\x01?$/.exec(text);
  return match && { command: match[1].toUpperCase(), args: match[2] };
}

/**
 * What to show of a line: `type`, `nick` if someone says it, and `text`. Null if it is not interesting.
 * Follows the same rules as the terminal interface.
 */
export function describe(line, kind) {
  const nick = line.nick ?? "";
  const who = showName(nick);
  const { command, params } = line;
  const param = (i) => params[i] ?? "";
  const from = (i) => params.slice(i).join(" ");
  const sent = line.direction === "out";
  const reason = (text) => (text ? ` (${text})` : "");
  const info = (text) => ({ type: "info", text });

  if (command === "PRIVMSG" || command === "NOTICE") {
    const ctcp = parseCtcp(param(1));
    if (ctcp?.command === "ACTION") return { type: "action", nick, text: ctcp.args, own: sent };
    if (ctcp) return info(`CTCP ${ctcp.command} from ${who} ${ctcp.args}`);
    return { type: command === "PRIVMSG" ? "message" : "notice", nick, text: param(1), own: sent };
  }
  // The server confirms what we ask for
  if (command === "PING" || command === "PONG" || sent) return null;
  switch (command) {
    case "JOIN":
      return { type: "join", text: `→ ${who} joined` };
    case "PART":
      return { type: "leave", text: `← ${who} left${reason(param(1))}` };
    case "QUIT":
      return { type: "leave", text: `← ${who} quit${reason(param(0))}` };
    case "KICK":
      return { type: "kick", text: `← ${showName(param(1))} was kicked by ${who}${reason(param(2))}` };
    case "NICK":
      return { type: "join", text: `${who} is now known as ${showName(param(0))}` };
    case "MODE":
      return info(`${who} sets mode ${showName(from(1))}`);
    case "TOPIC":
      return { type: "join", text: `${who} changed the topic to: ${param(1)}` };
  }
  if (kind === "channel") {
    if (command === "332") return info(`Topic: ${param(2)}`);
    // Topic author, creation time, modes and names, which are shown elsewhere
    if (["333", "329", "324", "353", "366"].includes(command)) return null;
  }
  if (/^\d{3}$/.test(command ?? "")) return info(from(1));
  return line.text ? info(line.text) : null;
}

const TOGGLES = { "\x02": "bold", "\x1d": "italic", "\x1f": "underline", "\x1e": "strike", "\x11": "mono", "\x16": "reverse" };

/** Splits a text in parts with the same mIRC formatting: `text`, `styles` (names) and the colors `fg` and `bg`. */
export function parseFormatting(text) {
  const parts = [];
  let styles = new Set();
  let fg = null;
  let bg = null;
  const pattern = /\x03(?:(\d{1,2})(?:,(\d{1,2}))?)?|\x04(?:[0-9a-f]{6}(?:,[0-9a-f]{6})?)?|[\x00-\x1f\x7f-\x9f]|[^\x00-\x1f\x7f-\x9f]+/gi;
  for (const [token, newFg, newBg] of text.matchAll(pattern)) {
    if (token[0] === "\x03") {
      fg = newFg === undefined ? null : Number(newFg);
      if (newFg === undefined) bg = null;
      else if (newBg !== undefined) bg = Number(newBg);
    } else if (token === "\x0f") {
      styles = new Set();
      fg = bg = null;
    } else if (TOGGLES[token]) {
      if (!styles.delete(TOGGLES[token])) styles.add(TOGGLES[token]);
    } else if (token >= " " && !/^[\x7f-\x9f]/.test(token)) {
      const shown = token.replace(REORDERING, "");
      if (shown) parts.push({ text: shown, styles: [...styles], fg, bg });
    }
  }
  return parts;
}

export const stripFormatting = (text) =>
  parseFormatting(text)
    .map((part) => part.text)
    .join("");

/** Splits a text in parts, where the ones that are addresses have `url`. */
export function findLinks(text) {
  const parts = [];
  let end = 0;
  for (const match of text.matchAll(/\bhttps?:\/\/[^\s<>"]+/gi)) {
    let url = match[0];
    // What closes a sentence or a parenthesis is not part of it
    for (;;) {
      const last = url.at(-1);
      const opening = { ")": "(", "]": "[" }[last];
      const isUnmatched = opening && url.split(last).length > url.split(opening).length;
      if (!isUnmatched && !".,;:!?'".includes(last)) break;
      url = url.slice(0, -1);
    }
    if (!URL.canParse(url)) continue;
    if (match.index > end) parts.push({ text: text.slice(end, match.index) });
    end = match.index + url.length;
    // Leads to the same place, but nothing of it is hidden
    url = url.replace(HIDDEN, encodeURIComponent);
    parts.push({ text: url, url });
  }
  if (end < text.length) parts.push({ text: text.slice(end) });
  return parts;
}

/** Whether a text has our nick as a word. */
export function mentions(text, nick) {
  if (!nick) return false;
  const escaped = nick.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const other = "[\\p{L}\\p{N}_\\-\\[\\]\\\\`^{}|]";
  return new RegExp(`(?<!${other})${escaped}(?!${other})`, "iu").test(stripFormatting(text));
}

/** A number from 0 to `count` - 1 that is always the same for a nick. */
export function colorOf(nick, count) {
  let hash = 0;
  for (const ch of nick.toLowerCase()) hash = (hash * 31 + ch.codePointAt(0)) >>> 0;
  return hash % count;
}

/** How long something took, with the two largest units. */
export function lasted(milliseconds) {
  const seconds = Math.floor(milliseconds / 1000);
  const units = [
    [Math.floor(seconds / 86400), "d"],
    [Math.floor(seconds / 3600) % 24, "h"],
    [Math.floor(seconds / 60) % 60, "min"],
    [seconds % 60, "s"],
  ];
  const first = units.findIndex(([count]) => count > 0);
  if (first < 0) return "0 s";
  const parts = units.slice(first, first + 2).filter(([count]) => count > 0);
  return parts.map(([count, unit]) => `${count} ${unit}`).join(" ");
}

/** What to show of a connection to the daemon: its name and the rest. `now` is for the ones that didn't end. */
export function describeVisit({ name, what, address, since, until, own }, now = null) {
  const end = until ?? now;
  const length = end === null ? "until the daemon stopped" : lasted(Math.max(0, end - since));
  return [`${name}${own ? " (this one)" : ""}`, `${address} | ${what} | ${showDate(since)} | ${length}`];
}

/** The local date and time, as in 2026-12-30 20:54. */
export function showDate(at) {
  const date = new Date(at);
  const two = (number) => String(number).padStart(2, "0");
  return `${date.getFullYear()}-${two(date.getMonth() + 1)}-${two(date.getDate())} ${two(date.getHours())}:${two(date.getMinutes())}`;
}
