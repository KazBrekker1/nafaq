# Self-Hosting an Iroh Relay for Nafaq

Nafaq uses `https://iroh-relay.sanad.ink` by default. You can run your own relay and switch to it explicitly; Nafaq never falls back to n0's public relays.

## Requirements

- A VPS/server and a domain pointing at it.
- HTTPS on TCP 443. UDP 7842 is optional (QUIC address discovery, QAD).
- Image `n0computer/iroh-relay:v1.6.0`. Nafaq requires **Relay Protocol V3**, which needs `relay_urls` set in the relay config.
- A public hostname: Nafaq rejects private/loopback relay hosts.

## Option 1: Standalone VPS

Relay terminates TLS itself with Let's Encrypt (ports 80, 443, UDP 7842 must be reachable).

1. Copy [`deploy/iroh-relay/relay.example.toml`](../deploy/iroh-relay/relay.example.toml) to `/etc/iroh-relay/relay.toml`.
2. Set `relay_urls`, `tls.hostname` and `tls.contact` to your domain/email.
3. Run:

```sh
docker run -d --name iroh-relay --restart unless-stopped \
  -p 80:80 -p 443:443 -p 7842:7842/udp \
  -v /etc/iroh-relay/relay.toml:/etc/iroh-relay/relay.toml:ro \
  -v iroh-certs:/var/lib/iroh-relay/certs \
  n0computer/iroh-relay:v1.6.0 --config-path /etc/iroh-relay/relay.toml
```

4. Verify: `curl -fsS https://relay.example.com/generate_204 -o /dev/null`

## Option 2: Behind Coolify / a reverse proxy

The proxy (Traefik/Caddy/Nginx) terminates HTTPS; the relay runs plain HTTP with `--dev` on port 3340. Set `relay_urls` to the **public HTTPS URL** or the relay falls back to V2 (`relay protocol v3 is disabled` in logs).

```toml
# relay.toml
relay_urls = ["https://relay.example.com"]
access = "everyone"
```

```sh
iroh-relay --dev --config-path /etc/iroh-relay/relay.toml
```

- Coolify: use [`deploy/iroh-relay/docker-compose.yml`](../deploy/iroh-relay/docker-compose.yml) and [`relay.coolify.toml`](../deploy/iroh-relay/relay.coolify.toml); change `relay_urls` to your domain.
- Other proxies: forward `relay.example.com` to `127.0.0.1:3340` with WebSocket/HTTP upgrade support.
- `--dev` ignores TLS config, so QAD (UDP 7842) is not available unless you add `[tls]` with `cert_mode = "Manual"` (`LetsEncrypt` is rejected with `--dev`).

## Open vs. private relay

Set `access` in the relay config:

| Mode | Config | Use when |
|---|---|---|
| Open | `access = "everyone"` | Anyone may relay; interoperates with contacts on any relay. |
| Private (token) | `access.shared_token = ["<long-random-token>"]` | Family/team relay. Clients present the token. Recommended private mode. |
| Private (allowlist) | `access.allowlist = ["<node-id-1>", "<node-id-2>"]` | Pin exact devices. Every member must be listed. |

A private relay is a **closed group**: access control gates *all* callers that connect to the relay, including your own devices. Anyone without the token (or not on the allowlist) cannot use it, so contacts outside the group must run/use their own relay and reach you via per-contact relay addresses (`nafaq:<id>@<host>`).

Generate a token with `openssl rand -base64 32`. `IROH_RELAY_ACCESS_TOKEN` overrides the config list with a single token. Optionally set `min_protocol_version = "iroh-relay-v3"` to reject pre-V3 clients.

Onboard devices to a token-gated relay with **Share relay QR** in Nafaq on a configured device; scan it on the new device to import the relay URL and token. For `allowlist`, add each new device's node ID to the config and restart the relay.

## Connect in Nafaq

**Settings → Relay → Add relay** → enter `https://relay.example.com` (and the token if private) → **Test** → **Save & use**.

Existing contacts keep working via their per-contact relay addresses; new contacts you share will use your relay.
