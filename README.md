# smartycraft-api-bridge

Carries SmartyCraft connections for players whose provider does not route to them.

SmartyCraft's site, its sign-in and its game servers all answer on one address, and that address is unreachable for part of the audience. It answers normally from a server elsewhere. This is that server's half: a named route, under our own domain, that a player turns on instead of reaching for a VPN.

Direct stays the default. The bridge is a route, never a replacement, so a bridge that is blocked or down costs nothing to anyone who did not need it.

## What it carries

Two halves, because a game connection and an HTTP call are different things.

| Half  | Carried by                        | What goes through                                              |
|-------|-----------------------------------|----------------------------------------------------------------|
| Game  | this binary, one port per server  | the Minecraft stream, with the server's own name put back in the handshake |
| HTTP  | nginx, `deploy/nginx-*.conf`      | the launcher's sign-in, the game's three session calls, client files, the official jar |

The HTTP half is configuration rather than code because nginx already holds the certificate on the machine this runs on. Putting a second process in front of the same sockets would buy nothing.

The paths it carries are an allow list, taken from the code that calls them rather than from the site. Anything not named answers 404.

## What it keeps

Nothing is written down. No connection is recorded, no address is kept, and the only lines the service prints are about itself: a listener that came up, a server that would not take a connection, and the two counts it reports when it stops.

How much it looks at differs by half, and the difference is worth stating rather than averaging.

The game half reads one field of one packet and copies every byte after it without inspection. That is the whole of its involvement, and the encryption the two ends agree on is not something it could read if it wanted to.

The HTTP half today is an nginx forward: the request goes on as it came, with nothing of ours added, no forwarded-for header and no identity, and no body parsed by anything here.

That second sentence has a planned end. The launcher is meant to stop performing SmartyCraft's sign-in ritual itself, the official jar and its hash and the version among it, and to ask this service for a sign-in instead. A service that signs in on somebody's behalf receives their credentials by definition. It will still keep nothing, and it will no longer be true that it does not look. When that lands, this section says so in those words.

## The game half

A client that connects to the bridge names the bridge in its handshake, and the server routes on that name, so the first packet is read and the name is put back. Everything after it is copied in both directions without being looked at: the encryption that follows is agreed between the client and the server, and the bridge is not part of it.

The first segment of the address is replaced and the rest is left alone, because the rest is not an address. Forge appends its own marker there and a proxy appends what it forwarded for, and replacing the whole field makes a Forge client fail a handshake it would have passed.

A port carries one server, and it is the port that server already answers on, so a player's address keeps its port and changes only its host:

```
skyblock.smartycraft.ru:25571  ->  skyblock.smartycraft-api.hivens.dev:25571
```

An opening the bridge does not understand, a pre-1.7 ping among them, is carried as it came rather than guessed at.

## Configuration

`config.json`, read at start. A server is added or moved by editing it, with no release anywhere.

```json
{
  "bind": "0.0.0.0",
  "handshake_timeout_ms": 5000,
  "routes": [
    { "listen_port": 25571, "upstream": "skyblock.smartycraft.ru:25571" }
  ]
}
```

| Key                    | Means                                                                     |
|------------------------|---------------------------------------------------------------------------|
| `bind`                 | the address every listener binds to                                        |
| `handshake_timeout_ms` | how long a connection has to say something before it is dropped            |
| `routes[].listen_port` | the port this bridge answers on                                            |
| `routes[].upstream`    | the server as `host:port`                                                  |

A target that is not `host:port`, or two routes on one port, is a startup failure rather than a failed connection later.

## Build and install

The binary is static, so the machine it runs on needs nothing installed:

```
cargo build --release --target x86_64-unknown-linux-musl
```

```
install -m755 target/x86_64-unknown-linux-musl/release/smartycraft-api-bridge /usr/local/bin/
install -D -m644 deploy/smartycraft-api-bridge.service /etc/systemd/system/
install -D -m644 config.example.json /etc/smartycraft-api-bridge/config.json
install -D -m644 deploy/scbridge-upstream.conf /etc/nginx/snippets/
install -D -m644 deploy/nginx-smartycraft-api.conf /etc/nginx/sites-available/
```

The service runs as its own unprivileged user and binds nothing below 1024.

## Why this can be trusted, and what that does not cover

A service that carries somebody's sign-in cannot ask to be believed, so "nothing is kept" has to be checkable instead. It is worth being exact about what the checks cover: they prove which code is running, not what that code was told. The less this service has to be trusted with, the more they are worth, which is an argument for keeping the game half a pipe even after the HTTP half stops being one.

What is checkable:

- the source is here, and the whole thing is two files of code and one nginx configuration
- every release is built by CI from a tagged commit, and its binary carries a signed provenance statement tying it to that commit and that workflow, which `gh attestation verify` checks
- the release publishes the binary's sha256 beside it
- the machine serves what it is running at `/.well-known/bridge`, so the version and the hash can be compared with the release without asking whoever runs it
- `deploy/install.sh` installs the published asset and refuses one whose hash does not match, so nothing between the tag and the running process is done by hand

What that does not cover, plainly:

- the file at `/.well-known/bridge` is written by the machine, so a machine in the wrong hands can lie in it. It catches a stale deploy and an honest mistake, not a determined operator.
- nothing proves what nginx is configured with at this moment. The configuration is in this repository, which is intent rather than measurement.
- a release build here is not bit for bit reproducible, so what ties the binary to the source is the attestation, not a rebuild anyone can repeat.

The one guarantee that needs no trust at all: direct stays the default, and the bridge is something a player turns on. Anyone who can reach SmartyCraft has no reason to send a byte through this.

## Tests

`cargo test` covers the protocol by hand and the whole path through a listener: the server is told its own name, a second packet sent in the same write arrives, a Forge marker survives, an opening that is not a handshake is carried untouched, and a connection that says nothing is dropped rather than held.
