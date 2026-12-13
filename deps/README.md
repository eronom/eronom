# Eronom Native Dependencies (`deps/`)

This directory contains vendored third-party C and C++ libraries compiled directly during the Eronom build process.

---

## Vendored Libraries

| Directory | Purpose | Used In |
| :--- | :--- | :--- |
| **`brotli/`** | Upstream C Brotli `1.2.1` (`c/common`, `c/enc`, patched `c/dec`, `c/include`) for static & HTTP compression. | `crates/eronom-net/` for `Content-Encoding: br` encoding and roundtrip tests. |
| **`libdeflate/`** | Upstream C `libdeflate` `1.27` (`lib/`, `libdeflate.h`, `common_defs.h`) for SIMD-accelerated DEFLATE, zlib, gzip, CRC-32, and Adler-32. | `crates/eronom-net/` for HTTP compression, CLI `.gz` sidecars, outbound `er_fetch`, and `std/compress`. |
| **`zlib/`** | Upstream C `zlib` `1.4` for stateful `z_stream` compression, WebSocket `permessage-deflate`, HTTP streaming, and dictionary/header APIs. | `crates/eronom-net/` (`zlib.rs`), `uWebSockets`, HTTP streaming, outbound `er_fetch`, and `std/compress`. |
| **`zstd/`** | Upstream C `zstd` `v1.6.0` (`lib/common`, `lib/compress`, `lib/decompress`, `lib/dictBuilder`) for fast one-shot, streaming, and dictionary compression. | `crates/eronom-net/` (`zstd.rs`), HTTP compression, CLI `.zst` sidecars, outbound `er_fetch`, and `std/compress`. |
| **`uWebSockets/`** | High-performance C++ web server and WebSocket networking engine (includes `uSockets`). | `crates/eronom-net/` for ultra-low latency HTTP I/O. |
| **`libuv/`** | Cross-platform asynchronous I/O and event loop library. | Windows event demultiplexing backend for `uSockets`. |

---

## Compilation

These native dependencies are automatically configured and compiled by Rust's build script ([build.rs](file:///home/vishnus/Downloads/eronom/build.rs)) via `cc` and `cmake` crates during `cargo build`.
