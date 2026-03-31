# AXION-MIRROR2: High-Performance Rust Arbitrage Engine

AXION-MIRROR2 is a low-latency event-driven trading systems showcase centered on a Rust execution engine and an asynchronous market data scanner. The repository is curated for technical review: it highlights system architecture, concurrency patterns, and performance-oriented engineering choices while intentionally omitting private production credentials and sensitive proprietary deployment assets.

## Abstract

This project demonstrates a multi-component execution stack designed for low-latency cross-venue opportunity processing on EVM-compatible networks. The core engine receives normalized pool activity from a lightweight scanner, applies a bounded asynchronous processing pipeline, evaluates cross-DEX route candidates, and conditionally simulates execution paths before submission. The emphasis of this public release is on infrastructure quality, memory-safe systems programming, observability, and runtime resilience.

## Key Features

- **Asynchronous event loop**
  - Tokio-based TCP ingestion bridge with bounded channels for backpressure.
  - Dedicated worker task for RPC-heavy evaluation so the ingress path remains responsive under burst traffic.

- **Zero-cost abstractions where practical**
  - Rust-native data modeling for route candidates and runtime configuration.
  - Minimal-copy processing of inbound scanner payloads and structured event logging.

- **Memory safety and controlled low-level escape hatches**
  - Safe Rust across the main execution path.
  - Explicitly documented `unsafe` CUDA boundary in the GPU helper module.

- **Operational observability**
  - Structured event logs.
  - Failure classification for transport, revert, gas, timeout, and receipt issues.
  - Circuit-breaker style pause after repeated failures.

- **Runtime flexibility**
  - Environment-driven configuration for RPC providers, token pairs, and spread filters.
  - Optional GPU acceleration path for specialized address-search workloads.

## Repository Scope

This repository is published as a **technical showcase**, not as a production trading bundle.

Included:

- Rust execution engine
- Python market scanner
- Cargo manifests and build script
- Windows launcher example
- Public-safe environment template

Intentionally excluded or redacted:

- Production secrets and funded account material
- Private RPC endpoints
- Historical runtime logs and compiled artifacts
- Deployment utilities and operational recovery assets
- Proprietary strategy-specific assets not required to review the system architecture

See `SECURITY_REDACTIONS.md` for details.

## Tech Stack

- **Rust**
- **Tokio** for async networking and task orchestration
- **Ethers-rs** for EVM RPC access and transaction handling
- **Python** for the scanner and RPC/WebSocket ingestion glue
- **CUDA (optional)** via `cust` for specialized GPU-assisted search flows

## Architecture Overview

```text
Polygon/EVM Pool Activity
        |
        v
Python Scanner (WebSocket + HTTPS fallback)
        |
        v
Local TCP Bridge (127.0.0.1:3030)
        |
        v
Rust Event Loop (Tokio)
        |
        +--> Deduplication / backpressure / failure controls
        |
        +--> Route evaluation and simulation
        |
        +--> Structured logging and execution outcome tracking
```

## Performance Benchmarks

Add your measured numbers here before publishing final results:

- **Scanner-to-engine enqueue latency:** `TODO µs`
- **Pool evaluation latency:** `TODO µs`
- **Simulation decision latency:** `TODO µs`
- **Peak sustained events/sec:** `TODO`
- **GPU-assisted search throughput:** `TODO`

## Build

### Rust engine

```powershell
cargo build --release
```

### Optional CUDA path

If you build with CUDA support, ensure the CUDA toolkit and `nvcc` are available.

```powershell
cargo build --release --features cuda
```

## Configuration

Copy `.env.example` to `.env` and provide your own values locally.

```powershell
copy .env.example .env
```

Do **not** commit your populated `.env` file.

## Project Layout

```text
AXION-MIRROR2/
├── core/
│   ├── Cargo.toml
│   ├── build.rs
│   └── src/
│       ├── main.rs
│       └── gpu_miner.rs
├── scanners/
│   └── polygon_scanner.py
├── START_ARBITRAGE.bat
├── .env.example
├── .gitignore
├── README.md
└── SECURITY_REDACTIONS.md
```

## Notes for Reviewers

- The public copy favors architectural clarity over production completeness.
- Some operational assets have been intentionally omitted to avoid disclosing credentials, private infrastructure, or proprietary deployment techniques.
- The launcher and environment template are preserved only as examples of local development ergonomics.

## License

Add the license you want to publish under before the first public commit.
