# UDP socket ownership in chat tests

At `fc688a96`, the chat tests release a UDP port before the overlay binds
it. A second process can take the port even while the node test holds its
mutex. In controlled Linux runs, that caused `EADDRINUSE` in both node
helpers, all three RPC helpers, and the RPC receiver restart. Each test
passed with the same delay and no competing socket. The earlier failure
during genesis validation showed only a missing overlay. Its cause remains
unconfirmed.

## Approaches

The user chose to fix both the node and RPC fixtures. Fixing only the node
tests would leave the same race in four RPC paths. A wider mutex cannot
reserve a port against other processes. Changing the address after startup
would leave the registry, the initial event, or cloned handles with an old
address.

## One socket per overlay

Bind `127.0.0.1:0` once for each new peer. Move the bound Tokio socket into
the overlay. Use its actual address before registration or publication.
The local socket, registry entry, `ExternalAddrDiscovered` event, and chat
handle must agree on the same nonzero loopback address. Keep real UDP
traffic, temporary key files, authenticated sessions, and normal shutdown.
Remove the port probes and the node test mutex.

The proposed implementation adds a `test-util` constructor in
`vtorrent-overlay`. Node and RPC tests enable it through dev-dependencies.
The constructor accepts an owned loopback socket and the fixture key path.
It shares the existing overlay setup after binding. The node fixture uses
the same code as normal startup to install the overlay, publish the chat
handle, and forward events. Test setup must report the operation, address,
and underlying error before a missing handle can obscure it. Keep payloads
and keys out of diagnostics.

Normal `Overlay::start` keeps the wildcard bind, explicit advertised
address, and STUN fallback. Production node startup still warns and publishes
`None` on failure. Enabling all features must preserve those behaviors.
The fixtures skip STUN and external bootstrap. Keep the protocol, wallet
formats, consensus, CI, dependencies, and release lock unchanged.

## Receiver restart

The RPC sender keeps the receiver's identity and address. After the old
receiver stops, bind its exact address and keep the successful socket.
Retry only `AddrInUse` during this bind. Keep the existing eight-second
limit and 20 ms interval. If the port stays busy, fail with the address
and the last error. All other errors fail immediately. Never select a new
port or retry a test. Preserve the original message ID, delivery checks,
attempt counts, and time limits.

## Verification and delivery

Start with failing Rust checks. Verify address consistency, concurrent
peers, error reporting, and restart under temporary and persistent port
contention. Repeat the Linux socket observations with competing binds.
Exercise direct chat, relays, version expiry, and receiver recovery with
the existing real traffic tests. Keep the normal startup tests for pinned
addresses and add a check for nonfatal startup failure.

Use locked offline builds, isolated replay state, independent review,
exact-commit validation, private evidence seals, and verified publication
to both remotes. Follow with a separately reviewed `docs/chat.md` update
for the local test commands. Preserve historical field reports. No merge,
release tag, deployment, seed or soak operations, live wallets, or
broadcasts. The implementer chooses helper names and test structure.
