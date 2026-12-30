// The commands of the text field. The same ones as in the terminal interface.

const usage = (command) => new Error(`Usage: ${command.usage}`);

function conversation(state, kinds) {
  const info = state.current?.info;
  if (!info || !kinds.includes(info.kind)) throw new Error("Not in this conversation");
  return info.id;
}

const anyone = (state) => conversation(state, ["channel", "private"]);
const channel = (state) => conversation(state, ["channel"]);

export const COMMANDS = [
  {
    names: ["connect"],
    usage: "/connect <network> | <host> [+]<port>",
    description: "Connect to a network, or to a server. With + before the port, uses TLS",
    run(state, argument) {
      const words = argument.split(/\s+/).filter(Boolean);
      if (words.length === 1) return state.act({ type: "connect", network: words[0] });
      const [address, end] = words;
      const match = /^(\+?)(\d{1,5})$/.exec(end ?? "");
      const port = Number(match?.[2]);
      if (words.length !== 2 || !(port > 0 && port < 65536)) throw usage(this);
      // The configuration may have a better name for it
      const known = state.networks.find((network) => network.address.toLowerCase() === address.toLowerCase());
      return state.connect({ name: known?.name ?? address, address, port, tls: match[1] === "+" });
    },
  },
  {
    names: ["c"],
    usage: "/c",
    description: "Connect to QuakeNet",
    run(state) {
      const known = state.networks.find((network) => network.name.toLowerCase() === "quakenet");
      return state.connect(known ?? { name: "QuakeNet", address: "irc.quakenet.org", port: 6667, tls: false });
    },
  },
  {
    names: ["disconnect"],
    usage: "/disconnect",
    description: "Leave the network",
    run: (state) => state.act({ type: "disconnect" }),
  },
  {
    names: ["networks"],
    usage: "/networks",
    description: "List the networks",
    run(state) {
      if (state.networks.length === 0) state.note("There are no networks. Add one with /connect");
      for (const { name, address, port, tls } of state.networks) state.note(`${name}: ${address} ${tls ? "+" : ""}${port}`);
    },
  },
  {
    names: ["join", "j"],
    usage: "/join <channel> [key]",
    description: "Join a channel",
    run(state, argument) {
      const [name, key, ...rest] = argument.split(/\s+/);
      if (!name || rest.length) throw usage(this);
      return state.join(name, key ?? null);
    },
  },
  {
    names: ["part", "leave"],
    usage: "/part [reason]",
    description: "Leave this channel",
    run: (state, reason) => state.act({ type: "part", conversation: channel(state), reason }),
  },
  {
    names: ["query", "msg"],
    usage: "/query <nick> [message]",
    description: "Open a private conversation",
    run(state, argument) {
      const [, nick, text] = /^(\S*)\s*([^]*)$/.exec(argument);
      if (!nick) throw usage(this);
      return state.query(nick, text);
    },
  },
  {
    names: ["close"],
    usage: "/close",
    description: "Take this conversation out of the list. Nothing is erased",
    run: (state) => state.close(conversation(state, ["server", "channel", "private"])),
  },
  {
    names: ["closebelow"],
    usage: "/closebelow",
    description: "Take this conversation and the ones below it out of the list, except the channels you are in",
    run: (state) => state.closeBelow(conversation(state, ["server", "channel", "private"])),
  },
  {
    names: ["me"],
    usage: "/me <action>",
    description: "Say what you are doing",
    run(state, argument) {
      if (!argument) throw usage(this);
      return state.say(anyone(state), argument, true);
    },
  },
  {
    names: ["nick"],
    usage: "/nick <nick>",
    description: "Change your nick",
    run(state, argument) {
      if (!argument || /\s/.test(argument)) throw usage(this);
      return state.act({ type: "nick", nick: argument });
    },
  },
  {
    names: ["topic"],
    usage: "/topic <topic>",
    description: "Change the topic of this channel",
    run(state, topic) {
      if (!topic) throw usage(this);
      return state.act({ type: "topic", conversation: channel(state), topic });
    },
  },
  {
    names: ["raw", "quote"],
    usage: "/raw <line>",
    description: "Send a line to the server as it is",
    run(state, line) {
      if (!line) throw usage(this);
      return state.act({ type: "raw", line });
    },
  },
  {
    names: ["sessions"],
    usage: "/sessions",
    description: "Show who is connected to the daemon, from where, and who was before. Can log out all the browsers",
    run: (_, __, view) => view.openSessions(),
  },
  {
    names: ["log"],
    usage: "/log",
    description: "Show every line as it was on the network, or go back to normal",
    run: (_, __, view) => view.toggleRaw(),
  },
  {
    names: ["help", "h"],
    usage: "/help",
    description: "Open the help",
    run: (_, __, view) => view.openHelp(),
  },
];

/** Runs a command, or says something in the current conversation. */
export async function run(state, view, text) {
  try {
    // With // it says something that starts with /
    if (!text.startsWith("/") || text.startsWith("//")) {
      const id = anyone(state);
      for (const line of text.replace(/^\/\//, "/").split("\n")) if (line.trim()) await state.say(id, line);
      return;
    }
    const [, name, argument] = /^\/(\S*)\s*([^]*)$/.exec(text);
    const command = COMMANDS.find(({ names }) => names.includes(name.toLowerCase()));
    if (!command) throw new Error(`There is no command /${name}. See /help`);
    await command.run(state, argument.trim(), view);
  } catch (error) {
    state.note(error.message);
  }
}
