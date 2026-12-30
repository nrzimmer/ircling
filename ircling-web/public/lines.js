// The log of the current conversation: makes the elements of its lines and keeps the position when it changes.

import { colorOf, describe, findLinks, mentions, parseFormatting, showCodes, showName, stripFormatting } from "./text.js";

const NICK_COLORS = 10;
/** Closer to the end than this, follows the new lines */
const NEAR = 40;

export function element(tag, className = "", text = "") {
  const made = document.createElement(tag);
  if (className) made.className = className;
  if (text) made.textContent = text;
  return made;
}

/** Fills an element with a text of IRC. Never as HTML, since it comes from other people. */
export function fillText(target, text) {
  for (const { text: part, styles, fg, bg } of parseFormatting(text)) {
    const classes = [...styles];
    if (fg !== null && fg < 16) classes.push(`f${fg}`);
    if (bg !== null && bg < 16) classes.push(`b-${bg}`);
    const place = classes.length ? target.appendChild(element("span", classes.join(" "))) : target;
    for (const { text, url } of findLinks(part)) {
      if (!url) {
        place.append(text);
        continue;
      }
      const link = element("a", "", text);
      link.href = url;
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      place.append(link);
    }
  }
}

const clock = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
const calendar = new Intl.DateTimeFormat("en", { weekday: "long", year: "numeric", month: "long", day: "numeric" });

const divider = (className, text) => element("li", `divider ${className}`, text);

export class Lines {
  /** `log` is what scrolls and has `list`. `moved` is called when the position changes. */
  constructor(log, list, moved) {
    this.log = log;
    this.list = list;
    this.atEnd = true;
    this.shown = {};
    this.day = null;
    log.addEventListener("scroll", () => {
      this.atEnd = this.#fromEnd() < NEAR;
      moved();
    });
    // The keyboard of the phone, a longer topic or the text field change the room
    new ResizeObserver(() => this.atEnd && this.toEnd()).observe(log);
  }

  toEnd() {
    this.atEnd = true;
    this.log.scrollTop = this.log.scrollHeight;
  }

  /** Whether it is time to load older lines. */
  isNearStart() {
    return this.log.scrollTop < this.log.clientHeight;
  }

  #fromEnd() {
    return this.log.scrollHeight - this.log.scrollTop - this.log.clientHeight;
  }

  /** Shows the lines of a conversation, only adding the new ones if that is all that changed. */
  update(chat, raw, nick) {
    const now = {
      id: chat?.info.id,
      raw,
      first: chat?.lines[0]?.seq,
      last: chat?.last ?? 0,
      notes: chat?.notes.length,
      marker: chat?.marker ?? null,
    };
    const before = this.shown;
    const isSame = (...fields) => fields.every((field) => before[field] === now[field]);
    if (isSame("id", "raw", "first", "last", "notes", "marker")) return;
    this.shown = now;
    if (before.id !== now.id) this.atEnd = true;

    const fromEnd = this.#fromEnd();
    const isAppend = before.first !== undefined && isSame("id", "raw", "first", "notes", "marker");
    if (isAppend) {
      this.list.append(this.#make(chat, before.last, raw, nick));
    } else {
      this.day = null;
      this.list.replaceChildren(chat ? this.#make(chat, 0, raw, nick) : "");
    }
    if (this.atEnd) this.toEnd();
    // What was being read stays in its place. What was added at the end doesn't move it.
    else if (!isAppend && before.last === now.last) this.log.scrollTop = this.log.scrollHeight - this.log.clientHeight - fromEnd;
  }

  /** The elements of the lines after a number, with the days, the notes and the mark of the new ones. */
  #make(chat, after, raw, nick) {
    const made = document.createDocumentFragment();
    const first = chat.lines[0]?.seq ?? 0;
    // Notes about lines that are not loaded come back with them
    const notes = chat.notes.filter((note) => after === 0 && (note.after >= first || chat.complete));
    const addNotes = (until) => {
      while (notes.length && notes[0].after <= until) {
        const item = element("li", "note");
        item.append(element("span", "text", stripFormatting(notes.shift().text)));
        made.append(item);
      }
    };
    let isMarked = after > 0 || chat.marker === null;
    addNotes(first - 1);
    for (const line of chat.lines) {
      if (line.seq <= after) continue;
      const item = this.#makeLine(line, chat.info.kind, raw, nick);
      if (item) {
        const date = new Date(line.at);
        const day = date.toDateString();
        if (day !== this.day) made.append(divider("day", calendar.format(date)));
        this.day = day;
        if (!isMarked && line.seq > chat.marker) {
          isMarked = true;
          // Not above everything, where it would tell nothing
          if (line.seq > first) made.append(divider("new", "New messages"));
        }
        made.append(item);
      }
      addNotes(line.seq);
    }
    addNotes(Infinity);
    return made;
  }

  #makeLine(line, kind, raw, nick) {
    const shown = kind === "system" ? { type: line.isProblem ? "system problem" : "system", text: line.text } : raw ? { type: "raw", text: `${line.direction === "in" ? "<<<" : ">>>"} ${showCodes(line.text)}` } : describe(line, kind);
    if (!shown) return null;
    const item = element("li", shown.type);
    const date = new Date(line.at);
    const time = element("time", "", clock.format(date));
    time.dateTime = date.toISOString();
    time.title = date.toLocaleString();
    item.append(time);
    if (shown.nick !== undefined) {
      const who = element("span", `who n${colorOf(shown.nick, NICK_COLORS)}`, shown.type === "action" ? `* ${showName(shown.nick)}` : showName(shown.nick));
      who.dataset.nick = shown.nick;
      who.title = showName(shown.nick);
      item.append(who);
      if (!shown.own && shown.type !== "notice" && mentions(shown.text, nick)) item.classList.add("mention");
    }
    const text = element("span", "text");
    fillText(text, shown.text);
    item.append(text);
    return item;
  }
}
