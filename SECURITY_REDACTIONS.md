# Security and Showcase Redactions

This public copy was prepared for professional review and intentionally excludes or redacts operationally sensitive content.

## Removed from the showcase copy

- Production `.env` with funded key material
- Private RPC endpoints and WebSocket credentials
- Historical logs, telemetry, and runtime caches
- Compiled artifacts under `target/`
- Deployment helper scripts tied to private operational use
- Recovery and deterministic-deployment assets not required for code review
- Contract and utility files that expose non-essential execution details or proprietary operational workflows

## Replaced with safe equivalents

- `.env` -> `.env.example`
- Private RPCs -> placeholder endpoints
- Production addresses -> zero-address placeholders where appropriate

## Reviewer guidance

The goal of this release is to showcase:

- async systems engineering
- Rust error handling patterns
- scanner/engine coordination
- observability and resilience patterns
- optional GPU integration boundaries

The goal is **not** to provide a production-ready trading package or funded execution setup.
