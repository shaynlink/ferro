# Ferro

**A Rust-first framework and toolchain for building native applications across platforms.**

[![CI](https://github.com/shaynlink/ferro/actions/workflows/ci.yml/badge.svg)](https://github.com/shaynlink/ferro/actions/workflows/ci.yml)
![Version](https://img.shields.io/badge/version-0.1.0%20developer%20preview-orange)
![Rust](https://img.shields.io/badge/rust-1.100%2B-blue)
![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-green)

Ferro is a developer platform: application teams use a CLI, shared Rust packages, and target
adapters to build and ship their own products. In that sense it is comparable to Expo or React
Native. Ferro is not itself the end-user desktop application described by its early prototype code.

Desktop is the first delivery surface (macOS, Windows, and Linux). iOS and Android follow once the
desktop foundation is stable; watchOS, tvOS, automotive, and other surfaces are later targets.

## Product direction

Ferro provides a common foundation for an application's product logic, development workflow, and
platform integration:

- **CLI and tooling** for creating, diagnosing, building, running, packaging, and eventually
  publishing application projects.
- **Shared Rust SDK packages** for domain logic, state, contracts, testing, and platform-neutral
  capabilities.
- **Target adapters** that connect an application to each platform's native lifecycle, UI,
  permissions, packaging, and distribution rules.
- **Native output**, not a browser shell or a lowest-common-denominator desktop app.

Ferro takes inspiration from Expo and React Native as a developer experience, not as a commitment
to JavaScript, a webview, or a universal widget hierarchy. The framework will share what is
meaningfully portable and preserve each target's native requirements.

Read [the framework guide](docs/framework.md) for the intended developer model and
[the architecture guide](docs/architecture.md) for package and target boundaries.

## Repository status

`v0.1.0` is a **source-checkout developer preview**, not a published SDK. macOS is the only
executable target; the APIs below are usable today but may still change before `1.0`.

| Area | State in `v0.1.0` |
|---|---|
| `ferro` CLI | `init`, `doctor`, `run`, `dev`, `build macos`, `package macos`, `target list`, `storage`, plus `debug`, `profile`, `network`, `test`, `ci` and `monitor` developer tools |
| Project contract | Strict, versioned `ferro.toml` (schemas 1 and 2) parsed by `ferro-project` |
| Public SDK | `ferro-sdk`: application reducer, lifecycle, typed `FerroError`, windows, menus and shortcuts, `AppEventProxy` for background work |
| macOS runtime | AppKit lifecycle, multi-window management, menu/command routing, status bar item, native open/save panels and alerts, DevTools HUD and UI inspector |
| Services | `ferro-services`: HTTP transport, retry, cancellation and cache primitives; opt-in LiliaDB Preferences and Recent Resources |
| Distribution | Debug/Release `.app` bundles, keychain signing, Developer ID DMG/ZIP for Apple Silicon with notarization |
| Developer tools | Hot reload, time-travel state, profiler and flamegraphs, network inspector with HAR export, hardware telemetry, UI automation and accessibility audits |
| Windows / Linux | Declarable targets and CI quality gates; native runtimes not yet implemented |
| Example | [`examples/project-notebook`](examples/project-notebook) — Ferro Sandbox, an end-to-end native macOS integration app built through the CLI |

The repository's `apps/ferro-macos` AppKit host and workspace catalogue are reference/prototyping
code. They do not define Ferro's product model or public API.

## Current workspace

```text
apps/
  ferro-macos/         macOS reference host
  ferro-windows/       Windows target placeholder
  ferro-linux/         Linux target placeholder
crates/
  ferro-sdk/           public, platform-neutral application vocabulary
  ferro-project/       `ferro.toml` parsing and validation
  ferro-macos-runtime/ native AppKit runtime for generated macOS hosts
  ferro-services/      portable HTTP, retry, cancellation and cache primitives
  ferro-contracts/     target-service boundaries (Preferences, Recent Resources, ...)
  ferro-state/         shared state primitives and time-travel store
  ferro-design/        semantic design intent, never a widget kit
  ferro-devtools/      diagnostics, telemetry, profiling, network inspection, local server
  ferro-storage/       LiliaDB-backed persistence for the optional services
  ferro-testkit/       test doubles, UI tree, accessibility audit, automation harness
  ferro-domain/        shared types and invariants prototype
  ferro-application/   shared use-case prototype
tools/
  ferro-cli/           the `ferro` developer CLI
  xtask/               repository CI, policy audit and smoke automation
examples/
  project-notebook/    Ferro Sandbox end-to-end macOS integration app
docs/
  framework.md         developer-platform model and roadmap
  architecture.md      package and target boundaries
  devtools.md          debugging, hot reload, profiling, testing, CI, network and telemetry
  macos-distribution.md Developer ID packaging and notarization
  storage.md           optional LiliaDB-backed services
```

## Development

Ferro currently requires Rust 1.100 or newer. Developing the reference macOS host also requires
Xcode and its command-line tools.

```sh
# Run the shared checks.
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Inspect the local development environment.
cargo run -p ferro -- doctor

# Create, diagnose and run a macOS development project.
cargo run -p ferro -- init /tmp/atlas --targets macos
cargo run -p ferro -- doctor --project /tmp/atlas
cargo run -p ferro -- run --project /tmp/atlas

# Inspect every target known by this Ferro version.
cargo run -p ferro -- target list

# Monitor CPU, memory, GPU, Neural Engine, network, and SSD/storage telemetry.
cargo run -p ferro -- monitor --section all --project .

# Debug, profile, inspect network traffic, run UI/unit tests, and run CI gates.
cargo run -p ferro -- debug inspect --project /tmp/atlas
cargo run -p ferro -- profile build --project /tmp/atlas
cargo run -p ferro -- network connections --listening
cargo run -p ferro -- test all --project /tmp/atlas
cargo run -p ferro -- ci check --project /tmp/atlas
cargo run -p xtask -- ci

# Run the end-to-end example application.
cargo run -p ferro -- run --project examples/project-notebook

# Launch the repository's AppKit reference host (not a Ferro application template).
cargo run -p ferro-macos
```

`ferro init` creates a Cargo workspace and a strict `ferro.toml` manifest. It defaults to macOS,
the sole executable target today; Windows and Linux remain explicitly declarable only. A generated
macOS project contains a portable typed reducer and a native AppKit host with lifecycle callbacks,
a persistent controller, a File menu (`Cmd+O`) and a native file picker.

On macOS, `ferro run --project <path>` compiles the project, assembles a Debug `.app` under
`target/ferro/macos/debug`, then launches it. `ferro dev --project <path>` keeps that application
running, watches Rust and Cargo inputs, and relaunches after a successful rebuild. `ferro build
macos --project <path>` produces the same Debug bundle without launching; use `--release` for an
optimized bundle and `--output <directory>` to choose its destination. The generated project links
to the checked-out Ferro runtime; this is a source-checkout developer preview, not yet a published
SDK dependency.

The optional `[macos] signing_identity` in `ferro.toml` (or `ferro build macos --sign <identity>`)
signs a local bundle with an identity present in the macOS keychain. Without it, bundles stay
unsigned for local development. `ferro doctor` verifies Rust, Cargo, Xcode, `codesign`, the project
structure and any configured identity.

For direct macOS distribution, generated schema-2 projects declare their version, build number,
ICNS icon and static resources in `ferro.toml`. `ferro package macos --arch arm64` creates a
Developer ID-signed Apple Silicon DMG by default (or `--format zip`). Add `--notarize
--notary-profile <profile>` to submit and staple it through Apple’s Notary service. See [the macOS
distribution guide](docs/macos-distribution.md). App Store sandboxing, entitlements and submission
remain a future target.

The public developer surface is deliberately small: `ferro-sdk` defines an application reducer,
lifecycle events, typed `FerroError`, window descriptors, menus and keyboard shortcuts; target hosts
own native UI and dialogues. Background work (for example HTTP requests through `ferro-services`)
runs on application-owned threads and returns to the native runtime through `AppEventProxy`.
Optional persistence exposes only preferences and recent resources, backed exclusively by LiliaDB. Enable it in a generated macOS
host with `cargo run -p <app>-macos --features persistence`; no SQLite backend is supported.

## Roadmap

- [x] macOS development workflow: project generation, diagnostics, run, hot reload and bundles.
- [x] Direct macOS distribution: Developer ID signing and notarization for Apple Silicon.
- [x] Developer tools: debugging, profiling, network inspection, telemetry, UI testing and CI.
- [ ] Mac App Store distribution: sandbox, reviewed entitlements and submission.
- [ ] Graduate Windows and Linux to supported native development targets.
- [ ] Establish a mobile target abstraction and validate iOS and Android with focused native spikes.
- [ ] Extend to additional device surfaces only after the core project and target model is stable.

## License

The intended license is MIT OR Apache-2.0. License texts will be added before the first public
release.
