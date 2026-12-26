# Contributing

## Setup

You need a Rust stable toolchain (rustup recommended),
[mise](https://mise.jdx.dev), which runs the tasks of `mise.toml`, and, for
the git hooks, [qlty](https://docs.qlty.sh/cli/quickstart), `jq`, Docker and
Python 3.

```sh
mise run hooks     # install the hooks that run the checks of CI
mise run lint      # cargo fmt --check and clippy with warnings as errors
mise run test      # all workspace tests
mise run coverage  # check that the tests cover every changed line
```

`mise tasks` lists all tasks, like `build`, `release` and `run`. Arguments
after `--` go to the binary: `mise run run -- --help`.

Where rustup is installed, the tasks and the hooks put its latest stable
toolchain first in PATH, like CI, also for clippy and rustfmt
(`scripts/stable-toolchain.sh`). An older toolchain, like Homebrew's, misses
new lints that then fail in CI.

`mise run lint` runs `cargo fmt --check` and clippy with `-D warnings`. The
workspace enables
`clippy::pedantic` and forbids `unsafe_code`.

The pre-commit hook needs qlty and `jq`. Like CI, it blocks a commit on lint
findings, on code that `cargo fmt` would change and on code smells that are
new compared to `origin/main`. When the commit changes `.github/` or
`mise.toml`, it also runs actionlint (with shellcheck) and zizmor in the
versions of `mise.toml`, which needs mise.

The pre-push hook runs the check of `mise run coverage`. Like the patch
status of Codecov, it blocks a push if a line under `crates/` that changed against `origin/main` is
executable but no test runs it. It measures the working tree and only runs
when Rust files changed; `git push --no-verify` skips it.

CI measures coverage on Linux, where llvm-cov counts lines that macOS does
not, like error paths after `?`. So `mise run coverage` measures in a Linux
container with the current stable toolchain (`scripts/coverage-linux.sh`).
The Docker volume `fritz-coverage-cargo` keeps the toolchain between runs,
and a volume per working tree, `fritz-coverage-target-<directory>`, keeps its
build, so checks in two worktrees at once do not get in each other's way.
A build volume takes several GB: when you remove a worktree, remove its
volume too, like `docker volume rm fritz-coverage-target-feat-x`; list them
with `docker volume ls --filter name=fritz-coverage`. The volume
`fritz-coverage-target` of earlier versions is no longer used; remove it
with `docker volume rm fritz-coverage-target`. To measure
with the local toolchain and
[cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov) instead, set
`FRITZ_COVERAGE=native`.

`mise run docker-build` builds the Docker image, and `mise run docker` also
adds it to a profile of the Docker MCP Toolkit.

## Tests

All tests run against recorded fixtures and the simulator in `fritz-sim`, a
fake TR-064 server on loopback. Tests must not reach the network except
loopback, and CI never talks to a real device.

`mise run test` runs `cargo test --workspace`.

One test:

```sh
cargo test -p <crate> --test <file> -- <name>
```

The tool list of the MCP server is checked against
`crates/fritz/tests/data/mcp-tools.json`. After changing tools, rewrite it,
and review the difference:

```sh
FRITZ_UPDATE_GOLDEN=1 cargo test -p fritz --test mcp
```

The `tdqs` job of CI lints that tool list with
[mcp-tdqs](https://www.npmjs.com/package/mcp-tdqs), the deterministic checks
of Glama's Tool Definition Quality Score, in the version of `mise.toml`.
Warnings fail it. Locally:

```sh
mise exec -- tdqs lint --file crates/fritz/tests/data/mcp-tools.json --fail-on warning
```

## A real device

Never send a write action to a device that is in use, also not to check a
change by hand. Against such a device, only actions that read (`Get*`
without side effects) and discovery are allowed.

Writes go only to a dedicated test device that nobody relies on. Every
write path is tested on such a device once, and `fritz-sim` is aligned with
what the device does, see
[Align the sim with a real device](#align-the-sim-with-a-real-device).
Development and the automated tests never write to a real device; they run
against `fritz-sim`.

## Project rules

- `crates/tr064` is a vendor-neutral TR-064 client. It must not contain
  anything FRITZ!-specific, like AVM or FRITZ! fault codes, services or URLs.
  That belongs in `fritz-core`.
- Never log or print secrets: passwords, keys, session IDs.
- Library crates (`tr064`, `fritz-core`, `fritz-sim`) use regular version
  requirements, so their users don't run into version conflicts. The `fritz`
  binary and dev-dependencies use exact versions (`=x.y.z`) for external
  crates. The crates of the workspace come from `[workspace.dependencies]`.
- CodeQL (`.github/workflows/codeql.yml`) runs from the Test workflow, one
  analysis per language, each only when its `codeql-<language>` filter
  matches. The `required` job covers it: a skipped analysis passes, and an
  analysis fails on an open alert of severity `error` or of security severity
  high or above. Fix such an alert, or dismiss a false positive on GitHub with
  its reason (for example "used in tests"): a dismissed alert no longer blocks.

## Documentation

Keep these in step with the code they describe: the README (commands, MCP
tools, settings, environment variables), [SECURITY.md](SECURITY.md) (every
check of the security model), the agent skill in
[skills/fritz/SKILL.md](skills/fritz/SKILL.md) and the Docker Hub page in
[DOCKERHUB.md](DOCKERHUB.md) (quick start, variables, MCP tools; at most
25,000 bytes, absolute links only).

## Bug reports

Please add the log of the failing command, run with `FRITZ_LOG=debug`:

```sh
FRITZ_LOG=debug fritz overview 2> fritz.log
```

The log hides passwords, keys and session IDs, but shows the address of the
device, the user and the names of services and actions. Read it before you
post it.

## Commits and pull requests

Commit messages and pull request titles follow
[Conventional Commits](https://www.conventionalcommits.org/):

- `feat:` and `fix:` only for changes to shipped code.
- `chore:` for tooling, CI and dev-dependencies.
- `build(deps):` for updates of runtime dependencies.
- `docs:` for documentation.

Pull requests are merged by squash. The squash commit takes the pull request
title as its message, with an empty body, also when there is just one commit,
so the title decides what release-please reads.
`.github/workflows/pr-conventional-title.yml` checks the title and allows these
scopes: `tr064`, `fritz-core`, `fritz-sim`, `fritz` and `deps`.

release-please writes the release notes of each crate from the changes to
its files outside `tests/`. When a change belongs to one crate but also
touches others, name that crate as scope, for example
`feat(fritz-sim): add a fixture of the FRITZ!Box 7590`. It then appears in
the notes of that crate only. Without a scope, a change is listed under every
crate whose files it changes.

## Fixtures from other models

Fixtures recorded from other FRITZ!Box models and FRITZ!OS versions are
welcome. They live in `crates/fritz-sim/fixtures/` and are published with
`fritz-sim`, so every project that tests against it gains the device.
Recording one only reads from the device, and nothing personal ends up in the
repository:

1. Set up a user on the device as described in [docs/box-setup.md](docs/box-setup.md).
2. Look at what a capture would read. This loads only the service
   descriptions, which need no login:

   ```sh
   fritz capture --plan
   ```

3. Record the raw capture. It contains personal data, so write it to a new
   directory outside the repository, like
   `~/.local/share/fritz/captures/<name>/`:

   ```sh
   FRITZ_PASSWORD=… fritz capture --user <user> \
     --out ~/.local/share/fritz/captures/<name>
   ```

4. List what is personal to you and must not appear anywhere, one text per
   line, in `.private-patterns` at the root of the repository: your name,
   street, real WLAN names and so on. The file is ignored by git, and lines
   starting with `#` are comments.
5. Anonymize the capture into the fixtures, named by model and FRITZ!OS
   version:

   ```sh
   fritz fixture anonymize ~/.local/share/fritz/captures/<name> \
     --out crates/fritz-sim/fixtures/<model>/<fritzos>
   ```

   Addresses, UUIDs, serial numbers, host and WLAN names, user names, phone
   numbers and similar values become placeholders like `AA:BB:CC:00:00:01`,
   `192.0.2.1` or `device-1`; the same value always gets the same
   placeholder. If any replaced value or private pattern is still found
   afterwards, nothing is written and the affected files are listed.

   A fixture of a new FRITZ!OS version of a device that already has one
   gets its placeholders anew. Give the device's own serial number the
   placeholder of the older fixture, swapping it with the value that has it,
   so that the simulator can update the older fixture into the new one as
   the same device (`Injection::Update` with `fixture`).
6. Check all fixtures and read through the new one before opening a pull
   request:

   ```sh
   fritz fixture check crates/fritz-sim/fixtures
   ```

   It names the files and kinds of the personal values it finds, never the
   values. Delete the raw capture when you no longer need it.

Raw captures are personal and never go into the repository.

## Align the sim with a real device

`fritz-sim` answers like the device of its fixture, but it cannot know what
a real device does after a change: which other values change along with it,
how long it takes, which faults it returns. To find out, run the same
scenario against a test device and against the simulator, and compare the
two runs. A scenario with a change changes the device it runs against, so
use a dedicated test device, which nobody relies on, never your home
router, see [A real device](#a-real-device). A scenario of reads alone is
safe on any device.

1. Capture the test device and anonymize the capture into a fixture, as in
   [Fixtures from other models](#fixtures-from-other-models), or use the
   fixture of its model and FRITZ!OS version if there is one.
2. Start the simulator with that fixture, in a terminal of its own:

   ```sh
   cargo run -p fritz-sim -- --fixture fritzbox-7690/8.25 --port 49000
   ```

3. Write the scenario as a TOML file, as described in the README under
   [Record and compare scenarios](https://github.com/udondan/fritz#record-and-compare-scenarios).
   Put outputs that change on their own, like `NewUpTime`, in `ignore`.
4. Add the identities of both devices (`fritz change identity`) to `allow`
   of the section `[write]` of the configuration, if the scenario changes
   anything, and record it against both. Write the transcripts outside the
   repository: the one of the real device can be personal.

   ```sh
   export FRITZ_ALLOW_WRITE=1
   fritz fixture record scenario.toml --out ~/.local/share/fritz/runs/device.json
   FRITZ_PASSWORD=fritz-sim-password fritz --host http://127.0.0.1:49000 \
     --user fritz-sim fixture record scenario.toml \
     --out ~/.local/share/fritz/runs/sim.json
   ```

5. Compare the two runs. It exits with 1 and lists every difference: a
   value, an output only one of them returned, a fault instead of a result,
   or a step of another kind.

   ```sh
   fritz fixture compare ~/.local/share/fritz/runs/device.json \
     ~/.local/share/fritz/runs/sim.json
   ```

6. Fix the simulator or its fixture until the comparison shows no
   differences, and add a test to `fritz-sim` for what was fixed.

Transcripts of a real device never go into the repository.
