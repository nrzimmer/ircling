# IRCLing

An IRC client that never leaves. A small daemon stays connected to the network day and night and keeps everything that
was said. You open it from a terminal, a browser or a phone, see what happened while you were away, and close it without
leaving the channels.

It does the work of a bouncer such as ZNC and of a client, in one program made for one person: you.

```text
                                  ┌── ircling-tui, in a terminal
IRC network ── irclingd ── /ws ───┤
                  │               └── ircling-web, in a browser or phone
               log.db
```

In the terminal:

![The terminal interface, with the conversations, a channel and its members](docs/screenshots/tui.png)

In the browser:

![The web interface in a computer](docs/screenshots/web.png)

In a phone:

<p>
  <img src="docs/screenshots/mobile.png" width="24%" alt="A channel in a phone">
  <img src="docs/screenshots/mobile-chats.png" width="24%" alt="The list of conversations in a phone">
  <img src="docs/screenshots/mobile-members.png" width="24%" alt="The members of a channel in a phone">
  <img src="docs/screenshots/mobile-private.png" width="24%" alt="A private conversation in a phone, with the light theme">
</p>

The network, the people and the messages of the images are made up.

- **Always there.** The daemon connects again when the connection drops, logs in and returns to the channels.
- **The whole history.** Every line goes to an SQLite database and is never deleted. The interfaces load it as you
  scroll, and don't lose messages in between.
- **The same everywhere.** Use many interfaces at once: they share the conversations and what was already read.
- **Made to be reached from the internet.** Each terminal has a token, each browser a session with a password, and any
  of them can be revoked alone.
- **Light.** The daemon is one program without other services, and the web interface is static files, without a build.

What it doesn't do:

- It is connected to one network at a time. `/connect` changes to another one.
- It is for one person. Whoever enters sees everything and speaks as you.
- Other IRC clients can't connect to it, since the interfaces use [a protocol of their own](PROTOCOL.md).
- It has no notifications: the unread messages are counted in the list of conversations.
- It doesn't transfer files (DCC).

## The parts

- `irclingd`: the daemon
- `ircling-tui`: the terminal interface
- `ircling-web`: the web interface, for computers and phones
- `ircling-irc`: the IRC client, as a library
- `ircling-proto`: what the daemon and the interfaces say to each other, described in [PROTOCOL.md](PROTOCOL.md)

## Starting

To use everything in the same computer, with [Rust](https://rustup.rs) installed:

```sh
cargo install --path irclingd
cargo install --path ircling-tui
irclingd    # the first time asks for your nicks, and creates ~/.config/ircling
ircling-tui # in another terminal
```

There, `/connect irc.libera.chat +6697` connects to a network, and `/join #channel` enters a channel. F1 has the rest.

To leave the daemon always running, stop it and use the systemd service:

```sh
mkdir -p ~/.config/systemd/user
cp irclingd/irclingd.service ~/.config/systemd/user/
systemctl --user enable --now irclingd
loginctl enable-linger # on a server, to keep it running when you log out
```

To have it on a server and use it from anywhere, see [in a container](#in-a-container), [who may
enter](#who-may-enter) and [the web interface](#web-interface).

The daemon tells in its output when it connects, loses the connection and tries again, enters and leaves channels, and
when clients connect, leave or are lost. Messages, tokens and passwords are never in it. With systemd, see it with
`journalctl --user -u irclingd -f`.

## Terminal interface

- `/connect <host> [+]<port>` adds a network and connects to it, with TLS if there is a `+`. The next times,
  `/connect <network>` is enough. When the connection drops, the daemon connects again and returns to the channels.
- F1 opens the help, with all the keys and commands.
- `/join <channel>`, `/query <nick>`, and `/quit` to close only the interface.
- `/close` takes the conversation out of the list, and `/closebelow` also the ones below it, except the channels you are
  in. Nothing is erased.
- To change the conversation, click on it, or use Alt+1 to Alt+9 (the numbers in the list), Alt+Up and Alt+Down, or
  Ctrl+P and Ctrl+N. Alt+A goes to the next one with unread messages.
- Alt+0 shows the log of the interface since it was opened: its connection to the daemon, and the parts of the log that
  it did not have and asked for.
- Page Up, Page Down and the wheel move in the log. Ctrl+Home and Ctrl+End go to its start and end, and Ctrl+Page Up
  and Ctrl+Page Down to the start and end of the day on the screen, or of the previous and next days.
- Each conversation stays where you left it: at the end, or in the same line of the log.
- Up and Down bring back what you typed before in the conversation, even after closing the interface. It is in
  `~/.local/state/ircling-tui/history.db`, without what may have a password.
- Tab completes nicks, yours included, and channels that start with `#`. If there are several, it shows them, and the
  next Tabs go through them, like zsh. Shift+Tab goes back, Enter accepts and Esc undoes it.
- `/log` shows every line as it was on the network, with the codes of the characters that can't be seen. Outside of it,
  the ones that change the order of the text are removed, and the invisible ones in names appear as `·`.
- What can be clicked is underlined when the mouse is over it.
- A double click on a nick, in the log or in the list, opens a private conversation.
- Shift+click opens a link in the browser. Most terminals do it by themselves, with the whole address even if it is
  broken in lines. The others need X and `xdg-open`.
- Drag the mouse in the log to select text, which is copied when the button is released. A message broken in lines is
  copied as one. The terminal does the copy (OSC 52), so it also works through SSH, but some don't allow it. With Shift,
  most terminals do their own selection, of anything on the screen.

<details>
<summary>More images of the terminal interface</summary>

Tab completes nicks and channels:

![Completion of a nick, with the choices above the text](docs/screenshots/tui-complete.png)

F1 has the keys and commands:

![The help of the terminal interface](docs/screenshots/tui-help.png)

`/log` shows the lines as they were on the network:

![The lines as they were on the network](docs/screenshots/tui-raw.png)

Alt+0 shows the connection to the daemon:

![The log of the connection to the daemon](docs/screenshots/tui-connection.png)

</details>

## Configuration

The daemon, in `~/.config/ircling`:

```json
{
  "user": { "nicknames": ["me", "me_"], "username": "me", "realname": "Me" },
  "servers": [
    {
      "name": "Libera",
      "address": "irc.libera.chat",
      "port": 6697,
      "tls": true,
      "channels": ["#channel", "#secret key"]
    }
  ]
}
```

It connects to the first server as soon as it starts, without waiting for an interface. After a `/connect` to another
one, it goes back to that one, and after `/disconnect` it stays disconnected. The `channels` are joined in every
connection, besides the ones you were in, so to leave one of them for good take it out of the file.

There are also:

- `listen`: address for the interfaces, `127.0.0.1:7667` by default. It has to be one of the same computer, since there
  is no encryption. Only the variable `IRCLINGD_LISTEN`, made for containers, accepts others.
- `disk_warning`: warns in the interfaces when the disk of the log has less than this, in MiB, 1024 by default, and
  again each time that half of what was left is gone
- `max_lines`: the most lines of the log in each answer, 1000 by default
- `allowed_origins`: sites whose pages may connect, such as `["https://irc.example.org"]`

The terminal interface, in `~/.config/ircling-tui`. Everything is optional:

```json
{
  "url": "ws://127.0.0.1:7667/ws",
  "token": "...",
  "days": 7,
  "page": 200
}
```

- `token`: made by `irclingd access add`, as told [below](#who-may-enter). Not needed in the computer of the daemon.
- `days`: how much of the log to load when connecting
- `page`: how many more lines to load when going back

To use the daemon from another computer, do not open its port: put a proxy with TLS in front of it, and use `wss://` in
`url`. With `ws://`, `ircling-tui` only connects to the same computer. In nginx, without the web interface and the
limits that [ircling-web/nginx.conf](ircling-web/nginx.conf) has:

```nginx
location /ws {
    proxy_pass http://127.0.0.1:7667;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_set_header X-Forwarded-For $remote_addr;
    proxy_read_timeout 90s;
}
```

## Who may enter

**Any of these gives access to the whole log and to your IRC connection.** Each one can be taken away without changing
the others:

```sh
irclingd access list              # who may enter, and when and from where it was last used
irclingd access add notebook      # creates a token for ircling-tui in another computer
irclingd access password          # creates or changes the password of the web interface
irclingd access revoke notebook   # a name of the list. Who is using it is out in a few seconds
```

- **Terminal interface**: one token for each computer, valid until it is revoked. The one in
  `~/.local/share/ircling/token`, called `local`, is for the computer of the daemon. Use `irclingd access revoke local`
  to replace it.
- **Web interface**: a password, which starts a session in that browser. In the list they have names such as `web-3`. A
  session ends with "Log out" in Help, when it is revoked, or after 30 days without use.
  Changing the password ends all of them.

`/sessions` shows, in both interfaces, who is connected now and who was before, with the address and the browser of each
one. In the web it is also in Help, and needs the password again. There, "Log out other browsers"
ends the sessions of all the others and gives a new cookie to this one, so that a stolen copy of it stops working too. To
end all of them, use the other button, or `/logoutweb` in the terminal.

![Creating the password and a token, and listing who may enter](docs/screenshots/access.png)

To log in with `ircling-tui` from another computer, after `irclingd access add notebook`, create `~/.config/ircling-tui`
there with the address of the daemon and the token. There is nothing to type when it opens:

```json
{
  "url": "wss://irc.example.org/ws",
  "token": "the token that irclingd access add showed"
}
```

To log in with a browser or a phone, open the address of the [web interface](#web-interface) and type the password:

<p>
  <img src="docs/screenshots/web-login.png" width="72%" alt="The login in a computer">
  <img src="docs/screenshots/mobile-login.png" width="21%" alt="The login in a phone">
</p>

After 5 wrong passwords an address has to wait, from 1 minute to 1 hour. After 100 in an hour, from any address, only
the addresses that someone entered from in the last 30 days can log in until the hour ends. Who is already in stays. Tokens and sessions are kept only as hashes, in
`~/.local/share/ircling/access.db`. Revoking doesn't erase the copy of the log that `ircling-tui` keeps in its computer.

## In a container

With Docker. The configuration and the data are in `~/srv/ircling`, and belong to your user:

```sh
docker build -t ircling .
mkdir -p ~/srv/ircling/config ~/srv/ircling/data
cp irclingd/compose.yml ~/srv/ircling/
cd ~/srv/ircling
# The first time, to create the configuration. Stop it with Ctrl+C when it is listening
docker compose run --rm ircling
docker compose up -d
```

The port is published only in `127.0.0.1`, for a proxy with TLS in the same computer. Don't use the network of the host,
which would open it to the others. To update, build again and repeat `docker compose up -d`.

The commands about [who may enter](#who-may-enter) run inside it, as in `docker exec -it ircling irclingd access list`.

To bring a log that you already have, stop the daemon and copy `~/.config/ircling` to `~/srv/ircling/config/` and the
folder `~/.local/share/ircling` to `~/srv/ircling/data/`.

Instead of `allowed_origins`, the variable `IRCLINGD_ORIGINS` can have the addresses of the web interface, separated by
spaces.

## Web interface

It is only static files, without anything to build or install. In the server:

1. Copy the content of `ircling-web/public` to a folder of nginx, such as `/var/www/ircling`.
2. Use [ircling-web/nginx.conf](ircling-web/nginx.conf) as the example of the site. It serves the files and passes
   `/ws`, `/login` and `/logout`, in the same folder, to the daemon. HTTPS is needed, since the password passes there.
3. Put the address in `allowed_origins`, in `~/.config/ircling`, and restart the daemon.
4. Create the password with `irclingd access password`.

Then open it and [log in](#who-may-enter). F1 or Help has the keys and commands, which are mostly the same ones of
`ircling-tui`. The theme, dark or light, is the one of the system.

In a phone, it can be installed to open like an app, without the bars of the browser:

- **Android**, in Chrome: the menu, then "Add to home screen" or "Install app"
- **iPhone and iPad**, in Safari: Share, then "Add to Home Screen"

It needs the network to open, and has no notifications.

"System", at the end of the list of conversations or with Alt+0, shows the log of the page since it was opened: when it
connected to the daemon or lost the connection, why, and the parts of the log that it asked for.

<details>
<summary>More images of the web interface</summary>

The light theme:

![The web interface with the light theme](docs/screenshots/web-light.png)

"+ New" joins a channel or opens a private conversation:

![The dialog of a new conversation](docs/screenshots/web-new.png)

F1 or Help has the keys and commands:

![The help of the web interface](docs/screenshots/web-help.png)

"System" shows the connection to the daemon:

<p>
  <img src="docs/screenshots/web-system.png" width="72%" alt="The log of the page in a computer">
  <img src="docs/screenshots/mobile-system.png" width="21%" alt="The log of the page in a phone">
</p>

`/log` shows the lines as they were on the network:

![The lines as they were on the network](docs/screenshots/web-raw.png)

</details>

To use it only in the same computer, create the password, put `http://localhost:8080` in `allowed_origins`, restart the
daemon, and serve it with a container:

```sh
docker run -d --rm --name ircling-web --network host --security-opt label=disable \
  -v "$PWD/ircling-web/public:/var/www/ircling:ro" \
  -v "$PWD/ircling-web/nginx.local.conf:/etc/nginx/conf.d/default.conf:ro" \
  docker.io/library/nginx:stable-alpine
```

Its tests are `node --test ircling-web/test/web.test.mjs`.

## Logging in automatically

Add the login to the network in `~/.config/ircling`, then restart the daemon. Clients never see it.

```json
"servers": [
  {
    "name": "QuakeNet",
    "address": "irc.quakenet.org",
    "port": 6667,
    "auth": { "method": "q", "account": "myaccount", "password": "mypassword" }
  },
  {
    "name": "Libera",
    "address": "irc.libera.chat",
    "port": 6697,
    "tls": true,
    "auth": { "method": "sasl", "account": "myaccount", "password": "mypassword" }
  }
]
```

- `q` answers a challenge from the Q bot, without sending the password.
- `sasl` uses SASL PLAIN and needs TLS.

With `"auth_required": true` in the network, beside `auth`, the daemon stays out of the channels while the login fails,
and keeps trying. It is for networks where the login is what hides your address. In QuakeNet it also sets the mode
`+x`, which hides it.

Channels are joined only after the login ends. The passwords are stored as plain text, in a file that only
your user can read.

## Log

All the traffic with the servers goes to the SQLite database `~/.local/share/ircling/log.db`, including what is never
shown, such as `PING` and malformed lines. Nothing is ever deleted, so the interfaces warn when the disk is getting
full. If the log can't be written, up to 1000 lines wait in memory and the next ones are lost, which the interfaces also
tell.

- `connections` has one row for each connection.
- `lines` has one row for each line, received (`direction` is `in`) or sent (`out`), both as it was (`line`) and
  parsed (`nick`, `command`, `params`...). When the text is not valid UTF-8, `raw` has the original bytes.
- `conversations` and `conversation_lines` tell the conversations of each line, and its number in each one.

Passwords you send to the server or to services such as NickServ and Q are replaced with `***`, and so are the keys of
channels, sent or received. The key of a channel you are in is only in `conversations`, to join it again.

```sql
-- Conversation in a channel, with the local time
SELECT datetime(at / 1000, 'unixepoch', 'localtime') AS time, nick, params ->> 1 AS message
FROM lines
WHERE command = 'PRIVMSG' AND params ->> 0 = '#channel'
ORDER BY id;
```

The terminal interface keeps a copy of what it has shown in `~/.cache/ircling-tui/log.db`. It is checked against the
daemon, and can be deleted.
