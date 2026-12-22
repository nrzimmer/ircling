A simple IRC client written in rust

## Connecting

`/connect <host> <port>` connects without encryption, and `/connect <host> +<port>` with TLS.

## Logging in automatically

Add the server to `~/.config/crust`, next to `user`. The `address` must be the host given to `/connect`
(`/c` uses `irc.quakenet.org`).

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
