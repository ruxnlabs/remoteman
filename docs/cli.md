# Headless CLI (`remoteman-ctl`)

`remoteman-ctl` is a headless QUIC controller that speaks versioned JSON-lines (v1) over `stdin`/`stdout`. It is built for scripts, CI checks, and out-of-process integrations such as [ruxn-mcp](https://github.com/ruxnlabs/ruxn-mcp).

## Build

```sh
cargo build --release -p remoteman-ctl
install -m 755 target/release/remoteman-ctl ~/.local/bin/remoteman-ctl
```

## CLI options

```text
remoteman-ctl [--state DIR]
              [--relay HOST:PORT]
              [--relay-tls HOST:PORT [--relay-tls-fp HEX]]
              [--relay-token TOKEN]
              [--pair HOST:PORT [--fingerprint HEX] [--totp CODE]]
```

- `--state <DIR>`: override the state directory (otherwise reads `REMOTEMAN_STATE_DIR`, `~/.local/state/remoteman` on Linux, `~/Library/Application Support/remoteman` on macOS, or `%LOCALAPPDATA%\remoteman` on Windows).
- `--pair <HOST:PORT>`: perform one-time pairing, save the host's pinned certificate fingerprint, print JSON confirmation, and exit. Pass `--totp <CODE>` when the host enforces second-factor auth.
- `--fingerprint <HEX>`: pin the expected host certificate fingerprint during pairing.
- `--relay*`: connect through a self-hosted `remoteman-relay` (see [WAN relay guide](wan-relay.md)).

## JSON-lines v1 protocol

Without `--pair`, `remoteman-ctl` reads one JSON request per line from `stdin` and writes one JSON response per line to `stdout`. Every request carries a numeric `id` and an `op` field.

### Operations

- `connect`: connect to a paired host (`addr`, optional `fingerprint`, `pair`, `width`, `height`, `scale`, `refresh`, `placement`, `decoders`, `totp`, `relay`, `relay_token`, `relay_tls`, `relay_tls_fp`). Defaults to `1280x800`, scale `1.0`, refresh `60`.
- `screenshot`: capture the current frame (`format`, optional `quality`, `max_width`, `out_path`, `wait_new_frame`).
- `input`: send batched pointer/keyboard/wait actions (`coord_space`: `pixels` or `normalized`, `actions`: up to `64` items).
- `resize`: resize the remote display (`width`, `height`, optional `scale`, `refresh`, `placement`).
- `clipboard`: read or write clipboard text (`action`, `text`).
- `status`: return current connection status.
- `disconnect`: close the active session cleanly.

### Limits

- `MAX_ACTIONS`: `64` actions per `input` request
- `MAX_TEXT_BYTES`: `65535` bytes
- `MAX_WAIT_MS`: `10000` ms
- Display dimensions: `64` to `8192` pixels

### Example

```json
{"id":1,"op":"connect","addr":"10.0.0.50:7791"}
{"id":2,"op":"screenshot","format":"jpeg","max_width":1280,"wait_new_frame":true}
{"id":3,"op":"disconnect"}
```

Invalid JSON returns `{"id":0,"ok":false,"error":{"code":"bad_json",...}}`.

## Using with `ruxn-mcp`

Place `remoteman-ctl` on `PATH` (or `~/.local/bin/remoteman-ctl`), pair your host once with `remoteman-ctl --pair HOST:7791`, and run `ruxn-mcp --check` to verify auto-detection.
