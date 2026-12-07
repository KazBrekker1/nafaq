# Iroh Relay Deployment

This directory contains the Compose definition for the Nafaq project-controlled Iroh relay at `https://iroh-relay.sanad.ink`. To run your own, see [`docs/SELF_HOSTING_RELAY.md`](../../docs/SELF_HOSTING_RELAY.md).

## Posture

Nafaq is configured to use its own relay only. The application must not fall back to the public/default n0 relay network, and this relay is not an application backend: it does not store accounts, contacts, conversations, media, files, or call metadata beyond normal Iroh relay operation.

## Ports

- `3340/tcp` inside the container: HTTP relay service used by the hosting platform/reverse proxy for `https://iroh-relay.sanad.ink` and by the local healthcheck.
- `7842/udp` on the host: Iroh QUIC address-discovery port. The Compose file publishes this port, but the current `--dev` command does not enable the QUIC address-discovery listener; see [Production command status](#production-command-status).
- `9090/tcp` inside the container: relay metrics default when enabled by the relay binary. It is not published by this Compose file.

## Healthcheck

Compose probes the relay from inside the container with:

```sh
wget -qO- http://127.0.0.1:3340/generate_204 >/dev/null
```

This command must fail when the HTTP probe fails. Do not add `|| exit 0` or similar fallbacks that mask relay failures.

## Image pinning

The image is pinned to `n0computer/iroh-relay:v1.6.0` (Relay Protocol V3). Re-test before moving to another relay image tag.

## Production configuration (`relay.example.toml`)

The Compose file builds a thin image (`Dockerfile` on `n0computer/iroh-relay:v1.6.0`) with [`relay.coolify.toml`](./relay.coolify.toml) baked in at `/etc/iroh-relay/relay.toml` and runs `iroh-relay --dev --config-path /etc/iroh-relay/relay.toml`. `--dev` serves plain HTTP on `3340` so Coolify's reverse proxy (`SERVICE_FQDN_IROHRELAY_3340` → container port `3340`) serves `https://iroh-relay.sanad.ink` without conflicting with host port `443`. `relay_urls` in that file enables Relay Protocol V3 (without it the relay logs `relay protocol v3 is disabled`).

To enable QUIC Address Discovery (QAD) on UDP `7842` in a standalone TLS setup, copy [`relay.example.toml`](./relay.example.toml) to `relay.toml`, mount it at `/etc/iroh-relay/relay.toml`, and use `command: ["--config-path", "/etc/iroh-relay/relay.toml"]` (no `--dev`). `--dev` + QAD only works with `cert_mode = "Manual"`; `--dev` is incompatible with `LetsEncrypt`.

## Operational verification

Validate the Compose file before deployment:

```sh
docker compose -f deploy/iroh-relay/docker-compose.yml config
```

After deployment, verify:

```sh
curl -fsS https://iroh-relay.sanad.ink/generate_204 -o /dev/null
```

Then confirm the container health status is `healthy` and review relay logs for startup errors. If QUIC address discovery is enabled in a future production config, also verify UDP `7842` is reachable from outside the host.
