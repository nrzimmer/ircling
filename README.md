A simple IRC client written in rust

## State

The client is becoming a daemon, with interfaces that connect to it. For now:

- `cargo run -- <host> <port>` connects without encryption and prints what happens. Use `+<port>` for TLS.
- `cargo run -p crust-tui` opens the terminal interface, which is not connected to anything yet.

## Logging in automatically

Add the server to `~/.config/crust`, next to `user`. The `address` must be the host given on the command line.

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
    "auth": { "method": "sasl", "account": "myaccount", "password": "mypassword" }
  }
]
```

- `q` answers a challenge from the Q bot, without sending the password.
- `sasl` uses SASL PLAIN and needs TLS.

Channels are joined only after the login ends. The passwords are stored as plain text, in a file that only
your user can read.

## Log

All the traffic with the servers goes to the SQLite database `~/.local/share/crust/log.db`, including what is
never shown, such as `PING` and malformed lines. Nothing is ever deleted.

- `connections` has one row for each connection.
- `lines` has one row for each line, received (`direction` is `in`) or sent (`out`), both as it was (`line`) and
  parsed (`nick`, `command`, `params`...). When the text is not valid UTF-8, `raw` has the original bytes.

Passwords you send to the server or to services such as NickServ and Q are replaced with `***`.

```sql
-- Conversation in a channel, with the local time
SELECT datetime(at / 1000, 'unixepoch', 'localtime') AS time, nick, params ->> 1 AS message
FROM lines
WHERE command = 'PRIVMSG' AND params ->> 0 = '#channel'
ORDER BY id;
```
