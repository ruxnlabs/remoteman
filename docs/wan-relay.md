# WAN relay guide

Connect `remoteman` viewers and hosts across strict NATs, CGNAT, or corporate firewalls without port forwarding or exposing unencrypted traffic. `remoteman-relay` (`https://github.com/ruxnlabs/remoteman-relay`) is a blind, zero-knowledge packet relay that never terminates TLS 1.3 or QUIC.

## How `MagicSocket` connects

When a relay is configured, peers try paths in order:

1. **Direct LAN and UDP hole punch:** tries local addresses and signed `\0RMD` (`RMD0`) hole punching first so peers communicate directly whenever possible.
2. **Blind `RMR0` UDP relay (default port 3478):** relays opaque encrypted QUIC datagrams routed strictly by 32-byte X.509 SHA-256 certificate fingerprint.
3. **Pinned `tls://` TCP relay (e.g. port 443):** fallback for firewalls that block outbound UDP entirely, while keeping inner TLS 1.3 QUIC untouched.

The relay cannot read video frames, audio, clipboard text, files, or keystrokes.

## Running `remoteman-relay`

Build from [ruxnlabs/remoteman-relay](https://github.com/ruxnlabs/remoteman-relay) or run via Docker:

```sh
./target/release/remoteman-relay \
  --listen 0.0.0.0:3478 \
  --tls-listen 0.0.0.0:443 \
  --tls-cert /etc/relay/fullchain.pem \
  --tls-key /etc/relay/privkey.pem \
  --token-secret "$RELAY_SECRET" \
  --max-peers 1024 \
  --idle-secs 60
```

Useful security and ops flags on `remoteman-relay`:

- `--public-addr <ADDR:PORT>` and `--tls-public-addr <ADDR:PORT>`: public addresses peers sign in AUTH transcripts behind DNAT.
- `--tls-self-signed`: generate an ephemeral TLS certificate for `--tls-listen` and print its `tls_cert_fp`.
- `--token-pubkey <HEX>`: 32-byte Ed25519 public key (64 hex chars) for stateless `rmt1` bearer tokens.
- `--allow-hosts <FILE>`: file of allowed peer SHA-256 fingerprints, one 64-hex line each.
- `--max-bps-per-peer <BPS>`: optional per-peer token-bucket payload cap in bytes/sec.

## Pointing hosts and clients at the relay

Pass the same relay flags to `remoteman-agent` or `remoteman-ctl`:

```sh
remoteman-agent \
  --relay relay.example.com:3478 \
  --relay-tls relay.example.com:443 \
  --relay-tls-fp <64-hex-cert-fingerprint> \
  --relay-token "$RELAY_TOKEN"
```

For `ruxn-mcp`, add `"relay"` and `"relay_token"` fields to a host entry in `~/.config/ruxn-mcp/hosts.json`. See the [Headless CLI guide](cli.md) for `remoteman-ctl` examples.

## Over Tailscale or WireGuard

If you already connect over Tailscale or WireGuard without a relay, `remoteman` automatically pins a 1200-byte MTU on VPN links to avoid packet fragmentation stalls.
