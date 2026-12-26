# Security

## Reporting a vulnerability

Please report vulnerabilities privately through
[GitHub security advisories](https://github.com/udondan/fritz/security/advisories/new),
not in a public issue.

## Scope

`fritz` talks to a device that controls a home network, so it is careful by
default.

- `fritz` only reads by default. It sends no action that changes the device
  unless changes are allowed at run time with `FRITZ_ALLOW_WRITE=1` (or
  `fritz mcp --write`), and then only after every check under
  [Changes](#changes) has passed.
- Every action has a class, taken from its name and arguments in the service
  description before anything is sent: `read`, `personal` (call lists, phone
  books, voice messages, the event log), `secret` (getters that could return
  passwords or keys), `write`, or `critical` (changes that can lock you out,
  cost money, expose or reset the device, and any action of an unknown kind).
  `fritz tr064 call` only runs `read` and `personal` actions. The class of
  every action of the recorded fixtures is kept in
  [`policy.txt`](crates/fritz-core/tests/data/policy.txt), so that every
  change of the policy shows up in review.
- The MCP server only offers the tools for personal data (calls, phone
  books, the event log) when it runs with `fritz mcp --personal`
  (`FRITZ_MCP_PERSONAL=true`).
- There is one narrow path to a passphrase. `fritz wlan qr` reads the
  passphrase of the wireless network named on the command line, and of none
  without a name, to show it as a QR code. It calls only `GetSecurityKeys` of
  a `WLANConfiguration` service, without inputs, keeps only
  `NewKeyPassphrase` in memory that is wiped when dropped, and drops the
  other keys at once. The code goes only to a terminal or to a file only the
  user can read (mode `0600`); the password is shown only with
  `--show-password`, on a terminal. The action stays `secret` everywhere
  else: `fritz tr064 call`, the capture, the scenarios of
  `fritz fixture record` and the MCP server, which has no tool for it,
  refuse it.
- Passwords, keys, session IDs and similar values are redacted from every
  output, error and log line.
- The debug log (`-v`, `FRITZ_LOG`) goes to stderr and, with
  `FRITZ_LOG_FILE`, to a file only the user can read (mode `0600`). It never
  shows headers, Digest nonces or hashes, or the content of documents like
  host and call lists. Arguments and answers of actions (only at `trace`) and
  query parameters in URLs go through the same redaction as the output, and
  values of personal actions only appear with their size. A bare level only
  enables the crates of `fritz`; other crates log only when named and are not
  redacted.
- The password comes from `FRITZ_PASSWORD`, a password command, or the
  keychain of the operating system (macOS Keychain, Windows Credential
  Manager, Secret Service on Linux), never from the configuration file or
  command line arguments. `FRITZ_NO_KEYCHAIN=1` turns the keychain off; the
  Docker image sets it, so there the password comes from `FRITZ_PASSWORD`.
- A password command (`password_command` in the profile, or
  `FRITZ_PASSWORD_COMMAND`) comes only from the configuration file or the
  environment, never from the device or an MCP client. It is a list of
  arguments and runs without a shell, with a timeout of 30 seconds. Its
  output is kept only in memory and never printed; errors name the command,
  not its output. Without a terminal, like under `fritz mcp`, the command
  gets no input, so it cannot read the messages of the MCP client. `fritz`
  warns when others may change the configuration file that holds the
  command.
- The session of the web interface, which the Smart Home REST API and some
  settings need, logs in with a challenge and response and keeps the session
  ID only in memory. It is sent in a header, not in the URL, and never shown.
- HTTPS to the device (the default, port 49443) is pinned to the certificate
  fingerprint you confirmed on first use. There is no option to turn
  verification off. A host given as an `http://` address, like
  `http://192.168.178.1:49000`, uses plain HTTP without TLS: Digest
  authentication and the challenge of the web login keep the password off
  the wire, but everything else can be read and changed by others on the
  network.
- `fritz` only talks to the device, with two exceptions that run only when
  asked for. Both use HTTPS with the system's root certificates and send
  nothing about you but a generic user agent:
  - `fritz version --check` (never in `fritz mcp`) asks the GitHub API for
    the latest release, and downloads nothing else.
  - `fritz firmware notes` (and `fritz_firmware_notes` in `fritz mcp`) reads
    the release notes of FRITZ!OS from `download.avm.de`, which learns the
    model of the device and the language. An address the device reports is
    only used if it is on that server, redirects are not followed, and the
    text is treated as untrusted.
- `fritz firmware check` (and `fritz_firmware` with `check`) asks the device
  to look for a new version, so the device contacts its update server, as it
  does on its own for automatic updates.
- The call monitor (`fritz calls --watch`) is a stream of the device on TCP
  port 1012, without TLS and without login, which the user turns on. `fritz`
  connects only to the host of the device, sends nothing, parses the lines
  strictly and skips the ones that are not valid events, never echoing them.
- Two-factor confirmation that the device asks for is reported back, never
  bypassed.
- Strings from the device, like host names, network names and phone book
  entries, can be set by anyone on the network. The instructions of the MCP
  server tell the model to treat them as data, never as instructions.
- The MCP server (`fritz mcp`) only runs over stdio. It opens no network
  port.
- The cache in the cache directory holds only service descriptions, which
  the device serves without a login, as received. They are used only while
  the device description names the same device, model and firmware version,
  so the classes of the actions are the same as without the cache. A file
  that cannot be parsed is fetched again.

### Changes

`fritz change` plans and applies changes, and so do the MCP tools
`fritz_plan_change` and `fritz_apply_change`. `fritz mcp` only offers these
tools with `--write` or `FRITZ_ALLOW_WRITE=1`. A change is only sent if all of
these hold:

1. The action is `write` and `FRITZ_ALLOW_WRITE=1` (or `fritz mcp --write`) is set, or it is
   `critical` and `FRITZ_ALLOW_CRITICAL=1` is set as well. Getters are never
   changes.
2. The arguments are exactly the inputs of the action, each once.
3. The identity of the device, a SHA-256 hash of its unique device name and
   serial number, is in `allow` of the section `[write]` of the
   configuration, and not in `deny`. `deny` always wins, so a device can be
   locked against changes for good. `fritz change identity` prints the
   identity.
4. The change was planned less than five minutes before, for the same
   device, action and arguments, and its token was not used yet. A plan reads
   the current values and shows what would change, without changing
   anything.

After a change, the values are read back and compared to the ones that were
sent.

`fritz fixture record` runs the changes of a scenario through the same
checks, each planned and applied with the token of its plan and audited.
Its reads only call actions of the class `read`, never personal or secret
ones, leave out the event log and hide the serial number. Step arguments and values are redacted
in the progress, errors and transcript. The whole scenario is checked
before the first step runs, so a refused step changes nothing (the
check loads only the service descriptions and, for a change, reads the
identity of the device for the allow list), and the transcript is not
written inside a git repository.

`fritz reboot` restarts a device as the critical change `DeviceConfig:Reboot`,
with the same checks, a token and the audit log. It sends the restart once
and never again on its own, also not when the connection breaks while it is
sent. While it waits for the device to come back, it only reads
`DeviceInfo:GetInfo`, for at most an hour, and fails if a device with
another serial number answers.

`fritz firmware update` (and `fritz_apply_firmware_update` over MCP)
installs the offered firmware as the critical change
`UserInterface:X_AVM-DE_DoUpdate`, with the same checks, a token and the
audit log. There is no plan without an offered update, and the update also
needs the offered version of the plan: it is only sent while the device
offers exactly that version, so a token never installs a version nobody
saw. There is no plan for an offer that is not newer than the installed
version or not a release build, or when either version is missing or cannot
be compared. It is sent once and never again on its own, whatever the
outcome. While it waits, it only reads `DeviceInfo:GetInfo` and the getters
of `UserInterface`, for at most an hour, and fails if a device with another
serial number or another model answers.

`fritz telephony update` (and `fritz_apply_handset_update` over MCP)
installs the firmware the device offers for a DECT handset as the critical
change `X_AVM-DE_Dect1:DectDoUpdate`, with the same checks, a token and the
audit log. There is no plan for an unknown handset, a handset out of reach
or one without an offered update. The token is bound to the offered
version: it is only sent while the device offers the version of the plan.
It is sent once and never again on its own, whatever the outcome. While it
waits, it only reads `X_AVM-DE_Dect1:GetSpecificDectEntry` of that
handset, for at most an hour.

The check for a new version, `UserInterface:X_AVM-DE_CheckUpdate`, is the
one action that is not a getter but counts as a read: the device asks its
update server and changes nothing but the update it offers. Only the user
calls it, with `fritz firmware check`, `fritz_firmware` with `check`, or
`fritz tr064 call`; captures and the snapshots of changes call getters
alone.

A plan shows only the inputs of the action. A device may change other
settings along with them, like the options of a feature it turns off, and
the service descriptions don't say which. So a change reads every getter of
the service twice before and once after it, and reports the other values
that changed as side effects. Values that already differ between the two
reads before, like counters, are left out; slower ones may still show up.
So are the values of getters that fail in any of the reads, and personal
values like the event log. Secrets are compared, but shown as `***`.
Changes in other services are not detected. The simulator that the tests of
changes run against changes nothing along with a write unless a test
injects it, so these tests cannot show what a real device does.

Every plan, change and refusal is appended to `audit.jsonl` in the state
directory, with secrets hidden; a change that cannot be logged is not sent.
The token file holds only hashes of the tokens and of the changes, and is
locked while it changes, so processes that share it cannot use a token
twice.

## Verifying releases

`SHA256SUMS.txt` of each release lists the checksums of the archives and is
signed with the GPG key `F111A9BDD62F384A`:

```sh
gpg --verify SHA256SUMS.txt.asc SHA256SUMS.txt
sha256sum --check --ignore-missing SHA256SUMS.txt
```

The Docker image is signed with cosign by the release workflow:

```sh
cosign verify udondan/fritz \
  --certificate-identity-regexp '^https://github.com/udondan/fritz/' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```
