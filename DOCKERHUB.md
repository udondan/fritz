# fritz

A command line tool and MCP server that lets you and your AI agents read the status and settings of a FRITZ!Box router
over TR-064 and the Smart Home REST API. It only reads unless changes are explicitly allowed.

> Unofficial. This project is not affiliated with, endorsed by or supported by FRITZ! GmbH (formerly AVM). FRITZ! and
> FRITZ!Box are trademarks of FRITZ! GmbH.

Source, full documentation and issues: [github.com/udondan/fritz](https://github.com/udondan/fritz). `fritz` is also on
[crates.io](https://crates.io/crates/fritz) and in Homebrew (`brew install udondan/software/fritz`), and the server is
listed in the [MCP Registry](https://registry.modelcontextprotocol.io/) as `io.github.udondan/fritz`.

## Quick start

Without a command, the image starts the MCP server on stdin and stdout. With a command, it runs the CLI. A container has
no keychain, so the device and the password come from the environment. Get the fingerprint of the box's certificate
once with `fritz tls fingerprint`:

```sh
docker run --rm udondan/fritz tls fingerprint --host 192.168.178.1
```

Use the CLI:

```sh
export FRITZ_HOST=192.168.178.1 FRITZ_USERNAME=agent FRITZ_PASSWORD FRITZ_TLS_FINGERPRINT
alias fritz='docker run --rm -i -e FRITZ_HOST -e FRITZ_USERNAME -e FRITZ_PASSWORD -e FRITZ_TLS_FINGERPRINT udondan/fritz'

fritz overview
fritz hosts --output json
fritz wlan
```

The container must be able to reach the box.

## MCP server

For Claude Code:

```sh
claude mcp add fritz -e FRITZ_HOST=192.168.178.1 -e FRITZ_USERNAME=agent -e FRITZ_PASSWORD=… -e FRITZ_TLS_FINGERPRINT=… \
  -- docker run --rm -i -e FRITZ_HOST -e FRITZ_USERNAME -e FRITZ_PASSWORD -e FRITZ_TLS_FINGERPRINT udondan/fritz
```

For Claude Desktop, add the server to `claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "fritz": {
      "command": "docker",
      "args": [
        "run", "--rm", "-i",
        "-e", "FRITZ_HOST", "-e", "FRITZ_USERNAME", "-e", "FRITZ_PASSWORD", "-e", "FRITZ_TLS_FINGERPRINT",
        "udondan/fritz"
      ],
      "env": {
        "FRITZ_HOST": "192.168.178.1",
        "FRITZ_USERNAME": "agent",
        "FRITZ_PASSWORD": "…",
        "FRITZ_TLS_FINGERPRINT": "…"
      }
    }
  }
}
```

For the [Docker MCP Toolkit](https://docs.docker.com/ai/mcp-catalog-and-toolkit/toolkit/), the repository has a server
definition, [`docker-mcp.yml`](https://github.com/udondan/fritz/blob/main/docker-mcp.yml). The steps to add it are in
the [README](https://github.com/udondan/fritz#docker).

### Variables

| Variable | |
| --- | --- |
| `FRITZ_HOST` | The box, e.g. `192.168.178.1` (`https://192.168.178.1:49443`), or `http://192.168.178.1:49000` without TLS |
| `FRITZ_USERNAME` | The user on the box; leave it out for devices with only a password |
| `FRITZ_PASSWORD` | The password of that user |
| `FRITZ_PASSWORD_COMMAND` | A command that prints the password, instead of `FRITZ_PASSWORD` |
| `FRITZ_TLS_FINGERPRINT` | The SHA-256 fingerprint of the box's certificate, from `fritz tls fingerprint` |
| `FRITZ_MCP_PERSONAL` | `true` adds the tools for calls, contacts and the event log |
| `FRITZ_OUTPUT` | `text`, `json` or `yaml` for the CLI |
| `FRITZ_LOG` | The log level on stderr, e.g. `debug`, or one per crate, like `tr064=trace` |

[docs/box-setup.md](https://github.com/udondan/fritz/blob/main/docs/box-setup.md#5-without-a-configuration-file) lists
all variables, and how to set up a user on the box for `fritz`.

### Tools

| Tool | Returns |
| --- | --- |
| `fritz_overview` | Model, firmware, uptime, connection, rights, system load |
| `fritz_internet` | Internet connection, DNS, rates, DSL line |
| `fritz_firmware` | Installed and offered firmware, auto update, last update |
| `fritz_firmware_notes` | Release notes of the offered or installed version |
| `fritz_wlan` | Wireless networks, guest network, clients |
| `fritz_interfaces` | LAN and WLAN counters, LAN ports |
| `fritz_traffic` | WAN rates, utilization, totals |
| `fritz_hosts` | Known hosts, or one host by MAC or IP, with its internet access |
| `fritz_profiles` | Access profiles of the parental controls |
| `fritz_mesh` | Mesh nodes with IPs and links, or a tree of who is where |
| `fritz_diagnose` | Checks a host end to end, or the router |
| `fritz_powerline` | Powerline adapters |
| `fritz_smarthome` | Smart Home devices and their history (FRITZ!OS 8.20 and later) |
| `fritz_ports` | Port forwardings and whether UPnP is on |
| `fritz_telephony` | Numbers, accounts, deflections, answering machines, DECT |
| `fritz_capabilities` | Features of the device, rights of the user, two-factor |
| `fritz_users` | Users, login settings, hints |
| `fritz_dns` | Why a name resolves or not |
| `fritz_exposure` | What is reachable from outside, with severity and hints |
| `fritz_settings` | Settings like DNS, IPv6, MTU, DHCP and time, secrets hidden |
| `fritz_list_services` | TR-064 services, or the actions of one |
| `fritz_describe_action` | The arguments of an action and their types |
| `fritz_call_action` | Calls an action that only reads, with secrets hidden |

With `FRITZ_MCP_PERSONAL=true`, the server adds `fritz_calls`, `fritz_phonebook` and `fritz_log`. Without it, calls,
contacts and the event log are not served at all.

Strings from the device, like host names and SSIDs, are untrusted. The server tells the model to treat them as data,
never as instructions. Changes to the box are off by default; see
[SECURITY.md](https://github.com/udondan/fritz/blob/main/SECURITY.md) for what it takes to allow them.

With `FRITZ_ALLOW_WRITE=1` (or `fritz mcp --write`), the server adds `fritz_plan_change` and `fritz_apply_change`. With
`FRITZ_ALLOW_CRITICAL=1` too, `fritz_plan_firmware_update` and `fritz_apply_firmware_update` install the firmware update
of the box, and `fritz_plan_handset_update` and `fritz_apply_handset_update` the one of a DECT handset. Every change is
planned first and applied with the token of the plan.

## Tags and signatures

Images are built for `linux/amd64` and `linux/arm64`. Each release is tagged `1.2.3`, `1.2` and `latest`. They come with
provenance and an SBOM, and are signed with [cosign](https://docs.sigstore.dev/) without a key:

```sh
cosign verify udondan/fritz:latest \
  --certificate-identity-regexp '^https://github\.com/udondan/fritz/\.github/workflows/publish\.yml@' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

## License

[Apache-2.0](https://github.com/udondan/fritz/blob/main/LICENSE). This is an unofficial, independent open source
project. The names FRITZ! and FRITZ!Box are only used to describe compatibility. Use this tool at your own risk.
