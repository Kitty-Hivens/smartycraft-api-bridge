# smartycraft-api-bridge

Carries SmartyCraft connections for Nexira, and answers SmartyCraft's API in a shape of its own for any client.

SmartyCraft's site, its sign-in and its game servers all answer on one address, and that address is unreachable for part of the audience. It answers normally from a server elsewhere. This is that server's half, under our own domain.

Nexira has no other route. It signs in, reads the news and players and uploads a skin through this service and nowhere else, whether or not a player's provider reaches SmartyCraft. When SmartyCraft changes something, this is the one place it can be repaired without a release of the launcher. The cost is the other side of the same choice: this machine down is SmartyCraft down for every Nexira player. The one thing Nexira still fetches from SmartyCraft itself is a player's skin and cape picture, and only when this machine cannot be reached.

## What it carries

Two halves, because a game connection and an HTTP call are different things.

| Half      | Carried by                       | What goes through                                                                                                                                               |
|-----------|----------------------------------|-----------------------------------------------------------------------------------------------------------------------------------------------------------------|
| Game      | this binary, one port per server | the Minecraft stream, with the server's own name put back in the handshake, and the datagrams of a voice chat where a route asks for them                       |
| API       | this binary, on the loopback     | signing in, the second factor, the news, a skin or a cape                                                                                                       |
| Forwarded | nginx, `deploy/nginx-*.conf`     | the game's three session calls, client files, the official jar, the pictures a launcher and the game show (news images, skins, capes), and the old sign-in path |

The API answers a surface of our own, under `/v1`: signing in, the second factor, a page of the news archive, a player's clan standing, and a skin or a cape. A launcher asks it for a sign-in and gets a session: what SmartyCraft demands to grant one, the official jar and its hash and the version among it, happens here. Before this, every launcher did that ritual itself, and the sign-in form it built carried the player's operating system, their Java version and the path Java sits at, which on a Linux install carries their own name in it. None of that leaves a player's machine now.

The forwarded half is configuration rather than code because nginx already holds the certificate on the machine this runs on. Putting a second process in front of the same sockets would buy nothing. The old sign-in path stays in it for launchers built before the surface existed.

From 26.3 on the game reads no host for its session calls but the address of one document that names every endpoint. nginx answers it at `/minecraft/client`, and it names the calls carried here and the address the skins are on. A client is pointed at it with `-Dminecraft.api.discovery.host=https://smartycraft-api-bridge.hivens.dev/minecraft/client`, and so is a server from 26.3 on that lets SmartyCraft accounts in. Chat reports, telemetry, friends and a player's attributes are not in it. A server of that kind has to run with `enforce-secure-profile=false`: these accounts have no key to sign the chat with.

The paths it carries are an allow list, taken from the code that calls them rather than from the site. Anything not named answers 404.

## The `/v1` surface

Any client may use it, not only Nexira: it is SmartyCraft's API with the ritual done here, and the answers are shapes of ours rather than theirs. Everything is JSON over HTTPS at `https://smartycraft-api-bridge.hivens.dev`. A field this table does not name may be added later, so a client ignores fields it does not know.

| Call                     | Asks                                                  | Answers                                         |
|--------------------------|-------------------------------------------------------|-------------------------------------------------|
| `POST /v1/session`       | `{"login", "password"}`                               | a sign-in, see below                            |
| `POST /v1/session/code`  | `{"continuation", "code"}`                            | a sign-in, see below                            |
| `POST /v1/session/check` | `{"token", "uuid"}`                                   | `{"state": "stands"}` or `{"state": "over"}`    |
| `GET /v1/news?page=N`    | a page of the news archive, from 1                    | `{"page", "totalPages", "fallback", "entries"}` |
| `GET /v1/player/<name>`  | a player by name, no session needed                   | `{"clanRole", "skin", "cape"}`                  |
| `PUT /v1/player/skin`    | the PNG as the body, `Authorization: Bearer <ticket>` | `{"state": "accepted"}` or a refusal            |
| `PUT /v1/player/cape`    | the same, for the cape                                | the same                                        |

A sign-in answers one of three states:

| `state`      | With it        | Means                                                                               |
|--------------|----------------|-------------------------------------------------------------------------------------|
| `signed-in`  | `session`      | done                                                                                |
| `needs-code` | `continuation` | the account has a second factor: send the code with this value within five minutes  |
| `refused`    | `reason`       | `login`, `password`, `not-activated`, `virtual`, and for a code `code` or `expired` |

A sign-in ends the session the account had before it, so a client that holds one asks `check` first. `stands` means that a server would let the player in with it, and `over` that it was ended or never was one. Asking changes nothing. What cannot be told is a 503 like any other answer that cannot be read.

A sign-in names no server: a session opens every server of theirs, and a `server` sent by an older client is not read.

A wrong code answers `code` and may be typed again against the same continuation. `expired` means the flow is over and only a fresh sign-in goes on.

`session` carries `playerName`, `uuid`, `token` (what the game is handed as its access token), `ticket`, `hd`, `money`, `clan`, `cape`, `skinChangedAt`, `capeChangedAt` and `files`. The `ticket` is what an upload carries back as its bearer. It is not stored here: it is the account's session id and login together, which is why this service needs no table of who is signed in.

A news entry carries `id`, `title`, `views`, `postedAt` (Unix seconds, 0 where none was readable), `image` and `thumbnail`, both addresses on this service. `fallback` is true where the archive could not be read and the dashboard's few entries stand in for page one.

`clanRole` is `leader`, `member`, `none` or `unknown`, the last for a page that could not be read as a profile. `skin` and `cape` are addresses on this service and not a promise that a picture is there: a name with none answers 404. A cape is not tied to the clan standing, since one set while leading a clan stays on the account after the player leaves it.

An upload refused answers `{"state": "refused", "reason"}` with `size`, `format`, `hd` or `refused`.

The other answers:

| Status | Body                                                   | Means                                                                                                                    |
|--------|--------------------------------------------------------|--------------------------------------------------------------------------------------------------------------------------|
| 400    | `{"state": "refused", "reason": "malformed"}`          | a request or a body that does not read                                                                                   |
| 400    | `{"state": "refused", "reason": "format"}`             | an upload with an empty body                                                                                             |
| 401    | `{"state": "refused", "reason": "no ticket"}`          | an upload without a ticket, or with one that does not read                                                               |
| 404    | `{"state": "refused", "reason": "no such call"}`       | a call this surface does not have                                                                                        |
| 404    | `{"state": "refused", "reason": "no such player"}`     | a player call with an empty name or a name with a slash in it                                                            |
| 503    | `{"state": "upstream-unreadable", "detail": "<call>"}` | SmartyCraft answered something this service cannot read, which is a deploy here to fix and nothing the client can change |

Each address may make 30 calls a minute, with a burst of 10.

## What it keeps

Nothing is written down. No connection is recorded, no address is kept, and the only lines the service prints are about itself: a listener that came up, a server that would not take a connection, and the two counts it reports when it stops.

How much it looks at differs by half, and the difference is worth stating rather than averaging.

The game half reads one field of one packet and copies every byte after it without inspection. That is the whole of its involvement, and the encryption the two ends agree on is not something it could read if it wanted to.

The forwarded half is an nginx forward: the request goes on as it came, with nothing of ours added, no forwarded-for header and no identity, and no body parsed by anything here. One thing is taken off it: the `Authorization` header. The game puts its token there for calls SmartyCraft answers over plain http alone, and the answer is the same without it.

**The API half receives passwords, and that is said here rather than implied.** `POST /v1/session` carries a login and a password, because signing in on somebody's behalf means exactly that. The password is hashed the way SmartyCraft demands, sent on in the same request, and dropped. It is not written anywhere, not logged, not cached and not kept in memory past the call. What the service does hold is a sign-in that demanded a code: the session that code unlocks waits in memory for five minutes against an opaque value and is dropped by a clock after that, because SmartyCraft's own flow answers the code call with a bare status and the session came with the demand. After that, nothing of the player is here. There is no table of who is signed in, by design: what a later call needs comes back from whoever asks, so a restart of this service costs nobody a sign-in and there is no list anywhere to read.

`POST /v1/session/check` receives the token a game joins with, asks SmartyCraft about it and drops it with the answer.

What this half still does not do is look at a player's files or at a game's own session calls. The three session calls the game makes at every join, the client files and the official jar are forwarded bytes, as they were.

## The game half

A client that connects to the bridge names the bridge in its handshake, and the server routes on that name, so the first packet is read and the name is put back. Everything after it is copied in both directions without being looked at: the encryption that follows is agreed between the client and the server, and the bridge is not part of it.

The first segment of the address is replaced and the rest is left alone, because the rest is not an address. Forge appends its own marker there and a proxy appends what it forwarded for, and replacing the whole field makes a Forge client fail a handshake it would have passed.

A port carries one server, and it is the port that server already answers on, so a player's address keeps its port and changes only its host:

```
skyblock.smartycraft.ru:25571  ->  smartycraft-api-bridge.hivens.dev:25571
```

An opening the bridge does not understand, a pre-1.7 ping among them, is carried as it came rather than guessed at.

The server's name is resolved per connection and its addresses are tried in turn, each given three seconds. A server may take one address family and leave the other unanswered (25672 takes IPv4 only), and without a limit per address that one would hold the connection past the point a game client gives up.

A voice chat speaks UDP, on the port the game speaks TCP on or on one of its own. A route with `"udp": true` carries datagrams as well as the game, and with `"tcp": false` beside it nothing but datagrams: each address that sends gets a socket of its own towards the server, and what comes back on it goes to that address. A sender that has been quiet for a minute is let go, one the server never answered after ten seconds, which the server's addresses share, and a route carries 512 at once. The addresses are held in memory for that long and written nowhere.

## Configuration

`config.json`, read at start. A server is added or moved by editing it, with no release anywhere.

```json
{
  "bind": "0.0.0.0",
  "handshake_timeout_ms": 5000,
  "api_port": 8787,
  "upstream": "https://www.smartycraft.ru",
  "upstream_timeout_ms": 30000,
  "routes": [
    { "listen_port": 25571, "upstream": "skyblock.smartycraft.ru:25571" }
  ]
}
```

| Key                    | Means                                                                                 |
|------------------------|---------------------------------------------------------------------------------------|
| `bind`                 | the address every game listener binds to                                              |
| `handshake_timeout_ms` | how long a connection has to say something before it is dropped                       |
| `api_port`             | the loopback port the API answers on, which nginx is in front of                      |
| `upstream`             | where SmartyCraft answers, so a staging one is named rather than compiled in          |
| `public`               | this service's own address, which every picture a launcher is handed is built against |
| `upstream_timeout_ms`  | how long one call upstream has                                                        |
| `routes[].listen_port` | the port this bridge answers on                                                       |
| `routes[].upstream`    | the server as `host:port`                                                             |
| `routes[].tcp`         | `false` carries no game on that port, `true` by default                               |
| `routes[].udp`         | `true` carries datagrams on that port, for a voice chat, `false` by default           |

The API binds the loopback and nothing else, whatever `bind` says. A password crosses that port, and nginx holds the certificate that makes it safe to carry at all.

A target that is not `host:port`, or two routes on one port, or one that carries neither, is a startup failure rather than a failed connection later.

## Build and install

The binary is static, so the machine it runs on needs nothing installed:

```
cargo build --release --target x86_64-unknown-linux-musl
```

A machine is given a published release rather than a local build:

```
deploy/install.sh v0.1.4
```

A release carries the binary together with the systemd unit, the nginx configuration and the starting config, all listed in its `SHA256SUMS` and covered by its provenance statement. The installer takes every one of them from the release and checks each hash, puts the previous nginx files back if `nginx -t` refuses the new ones, restarts the service onto the new binary and puts the previous one back if it does not stay up. The starting config is written only where there is none, so a machine's own routes survive every release.

`deploy/deploy-user.sh` sets up the deploy key a release workflow installs through. It is run again by hand whenever `install.sh` or `bridge-deploy` changes, because the copy of the installer on the machine is what a release runs.

The service runs as its own unprivileged user and binds nothing below 1024.

## Why this can be trusted, and what that does not cover

A service that carries somebody's sign-in cannot ask to be believed, so "nothing is kept" has to be checkable instead. It is worth being exact about what the checks cover: they prove which code is running, not what that code was told. The less this service has to be trusted with, the more they are worth, which is an argument for keeping the game half a pipe even after the HTTP half stops being one.

What is checkable:

- the source is here, and the whole thing is six files of code and one nginx configuration
- every release is built by CI from a tagged commit, and its binary carries a signed provenance statement tying it to that commit and that workflow, which `gh attestation verify` checks
- the release publishes the binary's sha256 beside it
- the machine serves what it is running at `/.well-known/bridge`: the version, the hash of the running process's binary, and the hashes of the unit and nginx files as installed, so each can be compared with the release without asking whoever runs it
- `deploy/install.sh` installs the published assets and refuses any whose hash does not match, so nothing between the tag and the running process is done by hand

What that does not cover, plainly:

- the file at `/.well-known/bridge` is written by the machine, so a machine in the wrong hands can lie in it. It catches a stale deploy and an honest mistake, not a determined operator.
- the configuration hashes are of the files on disk. They show which nginx configuration was installed and accepted, not that nothing was changed by hand around it.
- a release build here is not bit for bit reproducible, so what ties the binary to the source is the attestation, not a rebuild anyone can repeat.

What none of this changes: every Nexira player who signs in to SmartyCraft goes through this service, so the checks above are the whole of what stands between them and having to take it on trust. That is why the service keeps nothing, and why the game half stays a pipe.

## Tests

`cargo test` covers the protocol by hand and the whole path through a listener: the server is told its own name, a second packet sent in the same write arrives, a Forge marker survives, an opening that is not a handshake is carried untouched, an address that refuses or stays silent gives way to the next, and a connection that says nothing is dropped rather than held. The datagrams are covered the same way: two senders are two to the server, a large one arrives whole, and a sender nobody answers is let go.
