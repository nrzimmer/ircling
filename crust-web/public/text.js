// How the lines of IRC are read by people. Here everything is data: only the view makes elements.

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
  const { command, params } = line;
  const param = (i) => params[i] ?? "";
  const from = (i) => params.slice(i).join(" ");
  const sent = line.direction === "out";
  const reason = (text) => (text ? ` (${text})` : "");
  const info = (text) => ({ type: "info", text });

  if (command === "PRIVMSG" || command === "NOTICE") {
    const ctcp = parseCtcp(param(1));
    if (ctcp?.command === "ACTION") return { type: "action", nick, text: ctcp.args, own: sent };
    if (ctcp) return info(`CTCP ${ctcp.command} from ${nick} ${ctcp.args}`);
    return { type: command === "PRIVMSG" ? "message" : "notice", nick, text: param(1), own: sent };
  }
  // The server confirms what we ask for
  if (command === "PING" || command === "PONG" || sent) return null;
  switch (command) {
    case "JOIN":
      return { type: "join", text: `→ ${nick} joined` };
    case "PART":
      return { type: "leave", text: `← ${nick} left${reason(param(1))}` };
    case "QUIT":
      return { type: "leave", text: `← ${nick} quit${reason(param(0))}` };
    case "KICK":
      return { type: "kick", text: `← ${param(1)} was kicked by ${nick}${reason(param(2))}` };
    case "NICK":
      return { type: "join", text: `${nick} is now known as ${param(0)}` };
    case "MODE":
      return info(`${nick} sets mode ${from(1)}`);
    case "TOPIC":
      return { type: "join", text: `${nick} changed the topic to: ${param(1)}` };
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
      parts.push({ text: token, styles: [...styles], fg, bg });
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
    parts.push({ text: url, url });
    end = match.index + url.length;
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
