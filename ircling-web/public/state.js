// What the page knows about the daemon. It neither draws nor touches the network by itself.

/** Lines to load each time. */
const PAGE = 200;
/** Before all the lines there may be. */
const END = Number.MAX_SAFE_INTEGER;

class Chat {
  constructor(info) {
    this.info = info;
    this.members = new Map();
    this.draft = "";
    /** Messages of the page itself, each after a line */
    this.notes = [];
    /** The last line read when others came, to show where the new ones start */
    this.marker = null;
    this.forget();
  }

  forget() {
    /** The end of the log, without gaps */
    this.lines = [];
    this.loaded = false;
    /** There is nothing older than `lines` */
    this.complete = false;
    /** Waiting for the end of the log. Until then the events are not used, since the answer has the same lines. */
    this.syncing = false;
    this.loadingOlder = false;
  }

  get last() {
    return this.lines.at(-1)?.seq ?? 0;
  }
}

const isMessage = (line) => line.direction === "in" && line.command === "PRIVMSG";
const same = (a, b) => (a ?? "").toLowerCase() === (b ?? "").toLowerCase();

export class State {
  /**
   * `request` sends a request and returns a promise. `changed` is called after each change.
   * `isWatching` tells whether the user is seeing the end of the current conversation.
   */
  constructor({ request, changed, isWatching }) {
    this.request = request;
    this.changed = changed;
    this.isWatching = isWatching;
    this.connected = false;
    this.database = null;
    this.status = { connection: "disconnected" };
    this.networks = [];
    this.chats = new Map();
    this.currentId = null;
    /** A channel to show as soon as we are in it */
    this.awaited = null;
    /** Channels to take out of the list as soon as we leave them */
    this.closing = new Set();
  }

  get current() {
    return this.chats.get(this.currentId);
  }

  /** Conversations in the order of the list. */
  list() {
    const order = { server: 0, channel: 1, private: 2 };
    const compare = (a, b) =>
      a.info.network.localeCompare(b.info.network, undefined, { sensitivity: "base" }) ||
      order[a.info.kind] - order[b.info.kind] ||
      a.info.name.localeCompare(b.info.name, undefined, { sensitivity: "base" });
    return [...this.chats.values()].filter((chat) => chat.info.open || chat.info.id === this.currentId).sort(compare);
  }

  /** Shows a message in the current conversation. */
  note(text) {
    const chat = this.current;
    if (chat) chat.notes.push({ after: chat.last, text });
    this.changed();
  }

  lost() {
    this.connected = false;
    this.closing.clear();
    this.changed();
  }

  greeted(hello) {
    this.connected = true;
    if (hello.database !== this.database) this.chats.clear();
    this.database = hello.database;
    this.status = hello.status;
    this.networks = hello.networks;
    const old = this.chats;
    this.chats = new Map();
    for (const info of hello.conversations) {
      const chat = old.get(info.id) ?? new Chat(info);
      chat.info = info;
      chat.members.clear();
      // The current one gets only what is missing, and the others when they are shown
      if (info.id === this.currentId) chat.syncing = chat.loadingOlder = false;
      else chat.forget();
      if (info.unread === 0) chat.marker = null;
      else chat.marker ??= info.read;
      this.chats.set(info.id, chat);
    }
    hello.members.forEach((members) => this.#updateMembers(members));
    if (!this.current) {
      const list = this.list();
      this.currentId = (list.find((chat) => chat.info.kind !== "server") ?? list[0])?.info.id ?? null;
    }
    if (this.current) this.#sync(this.current);
    this.changed();
  }

  show(id) {
    if (!this.chats.has(id)) return;
    if (id !== this.currentId) {
      const old = this.current;
      if (old) {
        old.marker = null;
        // What was loaded by going back is not needed anymore
        if (old.lines.length > PAGE) {
          old.lines = old.lines.slice(-PAGE);
          old.complete = false;
        }
      }
      this.currentId = id;
    }
    if (!this.current.loaded) this.#sync(this.current);
    this.changed();
  }

  /** Gets the end of the log, or what is missing in it. */
  async #sync(chat) {
    if (chat.syncing || !this.connected) return;
    chat.syncing = true;
    const conversation = chat.info.id;
    const { last } = chat;
    try {
      const range = last ? { after: last } : { before: END };
      const log = await this.request({ type: "log", conversation, range, limit: last ? null : PAGE });
      if (last && (log.lines.length === 0 || log.lines[0].seq === last + 1)) {
        chat.lines.push(...log.lines);
      } else {
        // The first time, or there is so much missing that it is better to start again
        chat.lines = log.lines;
        chat.complete = log.end || log.lines.length === 0;
      }
      chat.loaded = true;
    } catch (error) {
      if (error.code !== "lost") this.note(error.message);
    }
    chat.syncing = false;
    this.changed();
  }

  /** Gets a page of older lines of the current conversation. */
  async older() {
    const chat = this.current;
    if (!chat?.loaded || chat.complete || chat.syncing || chat.loadingOlder || !this.connected) return;
    chat.loadingOlder = true;
    this.changed();
    const before = chat.lines[0].seq;
    try {
      const log = await this.request({ type: "log", conversation: chat.info.id, range: { before }, limit: PAGE });
      // It may have been forgotten or cut meanwhile
      if (chat.lines[0]?.seq === before) {
        chat.lines = [...log.lines, ...chat.lines];
        chat.complete = log.end || log.lines.length === 0;
      }
    } catch (error) {
      if (error.code !== "lost") this.note(error.message);
    }
    chat.loadingOlder = false;
    this.changed();
  }

  /** The user is seeing the end of the current conversation. */
  seen() {
    const chat = this.current;
    if (!chat?.loaded || !this.connected || chat.info.read >= chat.last) return;
    chat.info.read = chat.last;
    chat.info.unread = 0;
    this.request({ type: "mark_read", conversation: chat.info.id, seq: chat.last }).catch(() => {});
    this.changed();
  }

  event(event) {
    switch (event.type) {
      case "status":
        if (event.status.problem && event.status.problem !== this.status.problem) this.note(event.status.problem);
        if (event.status.warning && event.status.warning !== this.status.warning) this.note(event.status.warning);
        this.status = event.status;
        break;
      case "networks":
        this.networks = event.networks;
        break;
      case "conversation":
        this.#updateConversation(event.conversation);
        break;
      case "members":
        this.#updateMembers(event);
        break;
      case "lines":
        this.#addLines(event.conversation, event.lines);
        break;
      case "read":
        this.#updateRead(event.conversation, event.seq);
        break;
    }
    this.changed();
  }

  #updateConversation(info) {
    let chat = this.chats.get(info.id);
    if (!chat) {
      chat = new Chat(info);
      this.chats.set(info.id, chat);
    }
    chat.info = info;
    if (!info.joined) {
      chat.members.clear();
      if (this.closing.delete(info.id)) this.close(info.id);
    }
    const isAwaited = info.joined && this.awaited !== null && same(this.awaited, info.name);
    if (isAwaited) this.awaited = null;
    if (isAwaited || !this.current) this.show(info.id);
  }

  #updateMembers({ conversation, set, removed }) {
    const members = this.chats.get(conversation)?.members;
    if (!members) return;
    removed.forEach((nick) => members.delete(nick));
    set.forEach(({ nick, symbol }) => members.set(nick, symbol ?? ""));
  }

  #addLines(id, lines) {
    const chat = this.chats.get(id);
    if (!chat || lines.length === 0) return;
    const { info } = chat;
    if (info.kind !== "server") {
      const before = info.unread;
      info.unread += lines.filter((line) => line.seq > info.last && isMessage(line)).length;
      const isSeen = id === this.currentId && this.isWatching();
      if (before === 0 && info.unread > 0 && !isSeen) chat.marker = info.read;
    }
    info.last = Math.max(info.last, lines.at(-1).seq);
    if (!chat.loaded || chat.syncing) return;
    const fresh = lines.filter((line) => line.seq > chat.last);
    if (fresh.length === 0) return;
    // The numbers tell if something was lost
    if (fresh[0].seq === chat.last + 1) chat.lines.push(...fresh);
    else this.#sync(chat);
  }

  /** Something was read, here or in another client. */
  #updateRead(id, seq) {
    const chat = this.chats.get(id);
    if (!chat) return;
    const { info } = chat;
    info.read = Math.max(info.read, seq);
    if (info.read >= info.last) info.unread = 0;
    else if (chat.loaded && chat.lines[0]?.seq <= info.read + 1) {
      info.unread = chat.lines.filter((line) => line.seq > info.read && isMessage(line)).length;
    }
    if (info.unread === 0 && id !== this.currentId) chat.marker = null;
  }

  // What the user asks for

  /** Sends a request whose errors are shown in the conversation. Returns the response, or null if it failed. */
  async act(request) {
    try {
      return await this.request(request);
    } catch (error) {
      this.note(error.message);
      return null;
    }
  }

  async say(conversation, text, action = false) {
    const chat = this.chats.get(conversation);
    try {
      await this.request({ type: "send", conversation, text, action });
      chat.marker = null;
    } catch (error) {
      if (error.code === "lost") this.note(`${error.message}. This may not have been sent: ${text}`);
      else this.note(error.message);
    }
  }

  /** Enters a channel and shows it. */
  join(channel, key = null) {
    const first = channel.split(",")[0];
    const name = /^[#&+!]/.test(first) ? first : `#${first}`;
    const known = [...this.chats.values()].find(
      ({ info }) => info.joined && same(info.network, this.status.network) && same(info.name, name),
    );
    if (known) return this.show(known.info.id);
    this.awaited = name;
    return this.act({ type: "join", channel, key });
  }

  /** Opens a private conversation and shows it, saying something if there is a text. */
  async query(nick, text = "") {
    const response = await this.act({ type: "query", nick });
    if (!response) return;
    this.show(response.conversation);
    if (text) await this.say(response.conversation, text);
  }

  /** Takes a conversation out of the list, going to another one. */
  close(id) {
    const chat = this.chats.get(id);
    if (chat?.info.joined) return this.note("Leave the channel first, with /part");
    const next = this.list().find((other) => other.info.id !== id);
    if (id === this.currentId && next && this.connected) this.show(next.info.id);
    return this.act({ type: "close", conversation: id });
  }

  /** Leaves a channel if we are in it, and takes it out of the list. */
  async leave(id) {
    if (!this.chats.get(id)?.info.joined) return this.close(id);
    this.closing.add(id);
    if (!(await this.act({ type: "part", conversation: id, reason: "" }))) this.closing.delete(id);
  }

  /** Connects to a network, adding it to the configuration of the daemon if it is new or different. */
  async connect(network) {
    const isKnown = this.networks.some((known) =>
      ["name", "address", "port", "tls"].every((field) => known[field] === network[field]),
    );
    if (!isKnown && !(await this.act({ type: "set_network", network }))) return;
    await this.act({ type: "connect", network: network.name });
  }
}
