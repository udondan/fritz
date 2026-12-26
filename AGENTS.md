# Notes for coding agents

Instructions for coding agents. `CLAUDE.md` is a symlink to this file.

Read [CONTRIBUTING.md](CONTRIBUTING.md) before you change anything: its rules for setup, tests and commits apply to agents too.

## Layout

Cargo workspace:

- `crates/tr064`: vendor-neutral TR-064 client.
- `crates/fritz-core`: FRITZ!-specific logic on top of `tr064`.
- `crates/fritz-sim`: fake TR-064 server for tests, published with its
  fixtures.
- `crates/fritz`: the binary (CLI and `fritz mcp`).

## Architecture

- `tr064` speaks SOAP/UPnP: device and service descriptions (SCPD), Digest
  authentication, pinned TLS certificates. `fritz-core` adds everything
  FRITZ!-specific: reads, policy, redaction, configuration, secrets, the
  web interface session for the Smart Home REST API, capture and
  anonymization. `fritz` is a thin CLI and MCP server on top;
  `crates/fritz/src/context.rs` resolves the profile, flags, environment and
  password source of every command.
- `fritz-core/src/policy.rs` classifies every action by the names in its SCPD
  alone (read, denied getter, write, critical), before anything is sent. Read
  paths only run plain getters. Calls of arbitrary actions (`fritz tr064 call`,
  `fritz_call_action`) go through `generic::call`.
- Values from the device pass `redact` before they are shown or stored. Calls,
  phonebooks and the event log are personal and only served by the MCP server
  with `--personal` (`FRITZ_MCP_PERSONAL=true`). Strings from the device, like
  host names and SSIDs, are untrusted; the MCP instructions tell the model to
  treat them as data.
- There is one build; nothing is gated at build time. Changes
  (`fritz_core::change`) need `FRITZ_ALLOW_WRITE=1` at run time (or
  `fritz mcp --write`), critical ones `FRITZ_ALLOW_CRITICAL=1` too, and a
  device on the allow list and not on the deny list. A plan shows
  the current and new values and returns a token, which apply requires; every
  change is audited (`change/audit.rs`). SECURITY.md lists all checks.
- `fritz-sim` serves the fixtures in
  `crates/fritz-sim/fixtures/<model>/<fritzos>/` on loopback; they are
  published with the crate (`Fixture::bundled`). It checks calls against the
  SCPDs, keeps the state that writes change, serves list documents, the Smart
  Home REST API and pages of `data.lua`, can inject faults, delays and a
  locked login (`Sim::inject`), and records requests.
  The CLI and MCP tests remove inherited `FRITZ_*` variables.
- Fixtures come from `fritz capture` (reads only, writes outside the
  repository), `fritz fixture anonymize` and `fritz fixture check`; see
  CONTRIBUTING.md. Raw captures are personal and never go into the
  repository.

## Documentation

- When a change touches what the docs describe, update every document that
  describes it in the same change: README.md, SECURITY.md,
  skills/fritz/SKILL.md and DOCKERHUB.md (see CONTRIBUTING.md).
- DOCKERHUB.md is the page on Docker Hub, set by the publish workflow on
  every release. Keep its quick start, variables, MCP tools and tags in step
  with the README. Docker Hub takes at most 25,000 bytes, and every link must
  be an absolute URL.
