# Security policy

Nafaq is a communication app, so security reports get priority.

## Reporting a vulnerability

Please **don't open a public issue**. Report privately through GitHub:
[**Report a vulnerability**](https://github.com/KazBrekker1/nafaq/security/advisories/new).

Include what you found, how to reproduce it, and the version and platform you tested. You'll get a reply within a week. Once a fix is released, the advisory is published with credit to you unless you'd rather stay anonymous.

## Supported versions

Only the [latest release](https://github.com/KazBrekker1/nafaq/releases/latest) gets fixes. The apps update themselves, so most users are on it within days.

## In scope

- Anything that lets someone read, alter or inject calls, messages or files between two Nafaq users.
- Impersonating another Node ID, or bypassing blocking and message requests.
- Leaking the identity key, local database or files to another app or person.
- Remote crashes or code execution through crafted network input.
- Tampering with the update channel.

## How Nafaq protects you

- Each device has an Ed25519 key; peers authenticate each other by key.
- All traffic is QUIC with TLS 1.3 between device keys ([Iroh](https://iroh.computer)), so it's end-to-end encrypted, including when it passes through the relay.
- The relay ([`deploy/iroh-relay`](deploy/iroh-relay)) forwards encrypted packets. It can see IP addresses, Node IDs and traffic volume, but not content.
- Messages, contacts and settings are stored locally. The identity key is a `0600` file in the app's private data directory (or the OS keychain on Windows and Linux when available).
- Updates are signed and the app verifies them before installing.

Nafaq hasn't had an independent security audit yet.
