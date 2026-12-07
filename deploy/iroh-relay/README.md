# Iroh Relay Deployment

This directory contains the Compose definition for the Nafaq project-controlled Iroh relay at `https://iroh-relay.sanad.ink`.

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

The image is pinned to `n0computer/iroh-relay:v1.4.1` (the app uses `iroh = "1.4"`). Keep the relay on 1.x and re-test before moving to another relay image tag.

## Production configuration (`relay.example.toml`)

The Compose file keeps `iroh-relay --dev` so Coolify's reverse proxy (`SERVICE_FQDN_IROHRELAY_3340` → container port `3340`) continues serving `https://iroh-relay.sanad.ink` without conflicting with host port `443`.

To enable QUIC Address Discovery (QAD) on UDP `7842` in a standalone TLS setup (or with certificates mounted via `cert_mode = "Manual"`), copy [`relay.example.toml`](./relay.example.toml) to `relay.toml`, mount it at `/etc/iroh-relay/relay.toml`, and switch `command` to `["--config-path", "/etc/iroh-relay/relay.toml"]`.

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
