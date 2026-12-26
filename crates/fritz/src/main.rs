//! `fritz`: CLI and MCP server for FRITZ!Box routers.
//!
//! Unofficial, not affiliated with FRITZ! GmbH.
//!
//! Released as binaries, a Homebrew formula and a Docker image, see the
//! installation section of the README.

mod auth;
mod cache;
mod change;
mod completion;
mod context;
mod device;
mod diagnose;
mod discover;
mod dns;
mod doctor;
mod dsl;
mod handset;
mod interfaces;
mod logging;
mod mcp;
mod notes;
mod output;
mod personal;
mod qr;
mod reboot;
mod scenario;
mod settings;
mod status;
mod system;
mod tls;
mod tr64;
mod traffic;
mod update;
mod version;
mod watch;
mod web;

use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use clap::builder::BoolishValueParser;
use clap::{ArgAction, Args, CommandFactory as _, Parser, Subcommand};
use fritz_core::anonymize;
use fritz_core::capture::{self, Options, Plan};
use fritz_core::connection::Overrides;
use fritz_core::personal::{CallFilter, LogFilter, Since, call_kind, category};
use fritz_core::secrets::ENV_PASSWORD;
use fritz_core::secrets::command::{ENV_PASSWORD_COMMAND, PasswordCommand};
use tr064::{Client, SecretString, Url};

use crate::context::Context;
use crate::output::Format;

/// CLI and MCP server for FRITZ!Box routers (unofficial).
///
/// The password comes from the environment variable `FRITZ_PASSWORD`, else
/// from the command in `FRITZ_PASSWORD_COMMAND` or the profile (see `fritz
/// config init --password-command`), else from the keychain (see `fritz auth
/// login`). `FRITZ_NO_KEYCHAIN=1` turns the keychain off.
#[derive(Debug, Parser)]
#[command(name = "fritz", version, about)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Command,
}

/// Where and how to connect, ahead of the profile.
#[derive(Debug, Args)]
struct Global {
    /// The configuration file.
    #[arg(long, global = true, env = "FRITZ_CONFIG")]
    config: Option<PathBuf>,
    /// The profile in the configuration file, else the default one.
    #[arg(long, global = true, env = "FRITZ_PROFILE", add = completion::profiles())]
    profile: Option<String>,
    /// The device, like `192.168.178.1`. Defaults to fritz.box.
    ///
    /// A host name or address, optionally with a port, for HTTPS on port
    /// 49443, or a full address like `http://192.168.178.1:49000`.
    #[arg(long, global = true, env = "FRITZ_HOST")]
    host: Option<String>,
    /// The user on the device. Leave it out for devices with only a
    /// password, like FRITZ!Repeaters.
    #[arg(long, global = true, env = "FRITZ_USERNAME")]
    user: Option<String>,
    /// The SHA-256 fingerprint of the certificate to trust, instead of the
    /// one of the profile.
    #[arg(long, global = true, env = "FRITZ_TLS_FINGERPRINT")]
    fingerprint: Option<String>,
    /// How to print results: text, JSON or YAML.
    ///
    /// JSON is the default when the output is not a terminal. Set
    /// `FRITZ_OUTPUT=text` to keep text in pipes, like `fritz hosts | grep
    /// phone`. With YAML, errors are YAML on stderr as well.
    #[arg(short, long, global = true, value_enum, env = "FRITZ_OUTPUT")]
    output: Option<Format>,
    /// Log the requests to stderr, with secrets hidden: -v, -vv.
    ///
    /// -v logs one line per request, -vv also the details. `FRITZ_LOG` sets
    /// the level instead, like `debug` or `trace`, also per crate like
    /// `tr064=debug`, and `FRITZ_LOG_FILE` writes the log to a file too.
    #[arg(short, long, global = true, action = ArgAction::Count)]
    verbose: u8,
    /// Fetch the service descriptions from the device instead of the cache,
    /// and do not store them.
    #[arg(long, global = true, env = "FRITZ_NO_CACHE", value_parser = BoolishValueParser::new())]
    no_cache: bool,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// The model, firmware, uptime, internet connection and the rights of
    /// the user.
    Overview {
        /// Also the load of the device: CPU load, CPU temperature and memory,
        /// now and as the lowest, average and highest values the device
        /// keeps (24 hours). Experimental: read from a page of the web
        /// interface, which may change with FRITZ!OS. Needs the right to see
        /// the settings; without it, or on devices without the page, the
        /// section is left out with a note.
        #[arg(long)]
        system: bool,
    },
    /// The hosts the device knows, or one host with all details.
    ///
    /// With `--access` also the internet access of the one host: allowed or
    /// blocked, its access profile, and the online time and ticket time left
    /// where the device reports them.
    Hosts(status::HostsArgs),
    /// The access profiles of the parental controls: ID, name and type.
    Profiles,
    /// Diagnoses a host end to end, or the device itself with `router`.
    ///
    /// For a host: whether the device knows it and sees it connected, its
    /// address, its link and mesh node, whether its name resolves to that
    /// address on this machine, and whether TCP ports answer. `router` checks a
    /// private address, TR-064 over HTTPS and HTTP, the web interface and the
    /// certificate. Fails if a check fails.
    Diagnose {
        /// The host: a name, a MAC or an IPv4 address, or `router`.
        #[arg(value_name = "HOST")]
        target: String,
        /// A TCP port to probe on the host, from this machine. Repeat it for
        /// more ports.
        #[arg(long = "port", value_name = "PORT")]
        ports: Vec<u16>,
    },
    /// The mesh: its nodes with their IP addresses, and the links between
    /// all devices.
    Mesh {
        /// Show the mesh as a tree: which device is connected to which
        /// router or repeater.
        #[arg(long)]
        tree: bool,
    },
    /// The wireless networks, and which is the guest network.
    Wlan(WlanArgs),
    /// The internet connection and, for DSL, the line.
    Internet {
        /// Only the DSL line in detail: its values, error counters, the last
        /// loss of signal and the line diagnosis, with hints. Says so on a
        /// connection that is not DSL.
        #[arg(long, required_if_eq("watch", "true"))]
        dsl: bool,
        #[command(flatten)]
        watch: watch::Options,
    },
    /// The installed firmware and the update the device offers.
    ///
    /// Also automatic updates, whether the internet provider may install
    /// updates, and the last update. Only reads what the device knows;
    /// `fritz firmware check` asks it to look for a new version first.
    /// `fritz firmware update` installs the offered update.
    Firmware {
        #[command(subcommand)]
        command: Option<FirmwareCommand>,
    },
    /// The powerline adapters the device knows.
    ///
    /// Their name, model and MAC, whether they are connected and whether an
    /// update is offered.
    Powerline,
    /// The traffic of the internet connection.
    ///
    /// The current rates, how much of the line they use, the byte and packet
    /// counters, and where the device reports them, the upstream by priority
    /// and the multicast share. With `--watch`, one row per interval with the
    /// averages from the counters; JSON prints one line per interval. Ctrl-C
    /// stops.
    #[command(mut_arg("interval", |arg| arg.default_value("2")))]
    Traffic {
        #[command(flatten)]
        watch: watch::Options,
    },
    /// The LAN interfaces, wireless networks and LAN ports.
    ///
    /// The interfaces and networks with their counters. The ports need a login
    /// to the web interface.
    Interfaces {
        #[command(flatten)]
        watch: watch::Options,
    },
    /// The Smart Home devices and their values, or the history of one device.
    ///
    /// Read through the web interface (FRITZ!OS 8.20 and later).
    Smarthome(status::SmarthomeArgs),
    /// The port forwardings, and whether hosts may open ports through UPnP.
    Ports,
    /// The numbers, accounts, call deflections, answering machines and DECT
    /// handsets.
    ///
    /// With the firmware updates the device offers for the handsets;
    /// `fritz telephony update` installs one.
    Telephony {
        #[command(subcommand)]
        command: Option<TelephonyCommand>,
    },
    /// Checks the whole setup and says how to fix what fails.
    ///
    /// From the configuration to the login and the rights. The first step when
    /// something does not work. Logs in at most once and changes nothing.
    Doctor,
    /// The features the device offers and the rights of the user.
    Capabilities,
    /// The users of the device, your rights and how the login is protected.
    ///
    /// With hints on weak settings. No passwords are read.
    Users,
    /// Why a name does or does not resolve.
    ///
    /// Shows the local domain, the DNS servers handed out and the host table of
    /// the router, the answers of the router and of this machine, the resolvers
    /// of this machine and the likely cause. Only asks for this name; changes
    /// nothing.
    Dns(dns::DnsArgs),
    /// What can be reached from the internet or managed from outside.
    ///
    /// Remote access, MyFRITZ, dynamic DNS, port forwardings, exposed host,
    /// UPnP, FTP, shared links, VPN, TR-069 and USP, each with a severity hint.
    /// The exposed host and VPN need a login to the web interface.
    Exposure {
        /// Exit with code 3 if an item has the severity warning.
        #[arg(long)]
        strict: bool,
    },
    /// The settings of the device, like DNS and IPv6.
    ///
    /// Read through the web interface. Secrets are hidden.
    Settings {
        /// The modules to read, like ipv6 or dnscfg. Without, the common
        /// ones.
        modules: Vec<String>,
    },
    /// The latest calls, the latest first. Personal data.
    Calls(CallsArgs),
    /// The contacts of the phonebooks. Personal data.
    Phonebook {
        /// Only the contacts whose name contains this, ignoring case, or
        /// whose number contains its digits.
        search: Option<String>,
    },
    /// The latest entries of the event log, the latest first. Personal
    /// data.
    Log(LogArgs),
    /// Find FRITZ! routers and repeaters on the local network.
    ///
    /// Looks at the configured host, the default gateway, through SSDP and at
    /// the default addresses. Reads only their public device descriptions,
    /// without login.
    Discover(discover::DiscoverArgs),
    /// Manage the profiles in the configuration file.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Trust the certificate of the device.
    #[command(subcommand)]
    Tls(TlsCommand),
    /// Manage the password in the keychain.
    #[command(subcommand)]
    Auth(AuthCommand),
    /// The services and actions of the device. Calls only actions that read.
    #[command(subcommand, name = "tr064", alias = "tr64")]
    Tr064(Tr064Command),
    /// The cached service descriptions of devices. `FRITZ_CACHE_DIR` sets
    /// another directory.
    #[command(subcommand)]
    Cache(CacheCommand),
    /// Plan and apply changes.
    ///
    /// Needs `FRITZ_ALLOW_WRITE=1`, and the identity of the device on the allow
    /// list in the configuration.
    Change(change::ChangeArgs),
    /// Restart the device, and with `--wait` wait until it is back.
    ///
    /// Shows the plan and a token first; `--token` restarts. Critical: needs
    /// `FRITZ_ALLOW_WRITE=1`, `FRITZ_ALLOW_CRITICAL=1` and the device on the
    /// allow list.
    Reboot(reboot::RebootArgs),
    /// Serve the state of the device over MCP on stdin and stdout. Only
    /// reads, unless `--write` or `FRITZ_ALLOW_WRITE=1` allows changes.
    Mcp {
        /// Also offer the calls, the phonebooks and the event log, which
        /// name people and numbers.
        #[arg(long, env = "FRITZ_MCP_PERSONAL")]
        personal: bool,
        /// Also offer the tools that plan and apply changes, like
        /// `FRITZ_ALLOW_WRITE=1`. Critical changes need
        /// `FRITZ_ALLOW_CRITICAL=1` as well, and the device has to be on
        /// the allow list.
        #[arg(long)]
        write: bool,
    },
    /// Record the answers of read-only actions as test fixtures.
    Capture(CaptureArgs),
    /// Turn raw captures into fixtures, check fixtures for personal data,
    /// and record and compare runs of a scenario to align `fritz-sim` with a
    /// real device.
    #[command(subcommand)]
    Fixture(FixtureCommand),
    /// The version, commit, build date and target of this build.
    Version {
        /// Ask GitHub whether a newer release exists. Exits with 0 when this
        /// is the latest version, 10 when a newer one exists, and 1 on
        /// errors. Sends nothing but a generic user agent, downloads nothing.
        #[arg(long)]
        check: bool,
    },
    /// Print the completion script for a shell.
    ///
    /// The script completes the commands, options and the names of the
    /// profiles. It calls `fritz` from the `PATH` on every completion, which
    /// reads the configuration file but never contacts the device. Load the
    /// script from fritz when the shell starts, as shown below, so that it
    /// follows updates of fritz.
    #[command(after_help = completion::INSTALL)]
    Completion {
        /// The shell, by name or by path like `$SHELL`.
        #[arg(value_parser = completion::ShellParser, env = "SHELL", hide_env_values = true, allow_hyphen_values = true)]
        shell: completion::Shell,
    },
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
struct WlanArgs {
    #[command(subcommand)]
    command: Option<WlanCommand>,
    /// Only this network, with its details: its service, like
    /// `WLANConfiguration2`, its number, like `2`, or its SSID.
    network: Option<String>,
    /// Also the clients of each network: name, IP, MAC, signal and
    /// rate.
    #[arg(long)]
    clients: bool,
    /// Also the security settings, radio, WPS, night time switch-off and
    /// statistics of each network, with hints on weak settings.
    #[arg(long)]
    details: bool,
}

#[derive(Debug, Subcommand)]
enum WlanCommand {
    /// A QR code a phone scans to join a network.
    ///
    /// It holds the SSID and password of the network: on the terminal, or as
    /// PNG or SVG file. Reads the password, which nothing else does. Without a
    /// network, lists them, like `fritz wlan qr 1` or `fritz wlan qr guest`.
    Qr(qr::QrArgs),
}

/// What `fritz firmware` does besides reading.
#[derive(Debug, Subcommand)]
enum FirmwareCommand {
    /// Ask the device to look for a new version, then show the firmware.
    ///
    /// Only reads: the device asks its update server and changes nothing
    /// but the update it offers. Waits up to 30 seconds for the device to
    /// finish its check; the state is `unknown` if it has not by then.
    /// The check is logged in the audit log.
    Check(change::StateDir),
    /// Show what changed in FRITZ!OS: the release notes of the vendor.
    ///
    /// Without a version, those of the offered update, or of the installed
    /// version if there is none. Asks download.avm.de for the file of the
    /// model of the device and sends nothing else.
    Notes(notes::NotesArgs),
    /// Install the firmware update the device offers, and wait until it runs
    /// it.
    ///
    /// Shows the plan and a token first; `--token` with `--expect`, the
    /// offered version of the plan, sends the update once. Critical: needs
    /// `FRITZ_ALLOW_WRITE=1`, `FRITZ_ALLOW_CRITICAL=1` and the device on the
    /// allow list. The device is down for several minutes; the update is
    /// never sent again on its own.
    Update(update::UpdateArgs),
}

/// What `fritz telephony` does besides reading.
#[derive(Debug, Subcommand)]
enum TelephonyCommand {
    /// Install the firmware update the device offers for a DECT handset,
    /// and wait until the handset runs it.
    ///
    /// Shows the plan with the release notes and a token first; `--token`
    /// sends the update once, while the device still offers the version of
    /// the plan. Critical: needs `FRITZ_ALLOW_WRITE=1`,
    /// `FRITZ_ALLOW_CRITICAL=1` and the device on the allow list. The
    /// handset restarts and cannot be used for a few minutes; the update is
    /// never sent again on its own.
    Update(handset::HandsetArgs),
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Save --host, --user and --fingerprint to the profile, which becomes
    /// the default if there is none.
    Init {
        /// A command that prints the password, like a password manager: a
        /// JSON list like `["op", "read", "op://Private/FRITZ!Box/password"]`,
        /// or words separated by spaces, like `pass show fritz`. It runs
        /// without a shell.
        #[arg(long, value_name = "COMMAND")]
        password_command: Option<PasswordCommand>,
    },
    /// Show the settings in effect, without the password.
    Show,
    /// List the profiles, and mark the default one.
    List,
}

#[derive(Debug, Subcommand)]
enum TlsCommand {
    /// Print the fingerprint of the certificate the device presents.
    Fingerprint,
    /// Trust the certificate the device presents, after confirmation, and
    /// save it to the profile.
    Trust,
    /// Remove the trusted certificate from the profile.
    Forget,
}

#[derive(Debug, Subcommand)]
enum AuthCommand {
    /// Store the password in the keychain. Reads it from the terminal, or a
    /// line from the standard input.
    Login,
    /// Remove the password from the keychain.
    Logout,
    /// Tell where the password comes from.
    Status,
}

#[derive(Debug, Subcommand)]
enum Tr064Command {
    /// List the services. Needs no login.
    Services,
    /// List the actions of a service with their classes: read, personal,
    /// secret, write or critical. Needs no login.
    Actions {
        /// The service, like `DeviceInfo1` or `DeviceInfo:1`.
        service: String,
    },
    /// Show the class and the arguments of an action. Needs no login.
    Describe {
        /// The service, like `DeviceInfo1` or `DeviceInfo:1`.
        service: String,
        /// The action, like `GetInfo`.
        action: String,
    },
    /// Call an action that reads, and print its output with secrets hidden.
    /// Other actions are refused before anything is sent.
    Call {
        /// The service, like `DeviceInfo1` or `DeviceInfo:1`.
        service: String,
        /// The action, like `GetInfo`.
        action: String,
        /// The inputs, like `NewIndex=0`.
        #[arg(value_name = "NAME=VALUE")]
        arguments: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
enum CacheCommand {
    /// List the cached devices and the size of their files.
    Show,
    /// Remove the cached descriptions.
    Clear,
}

#[derive(Debug, Subcommand)]
enum FixtureCommand {
    /// Replace the personal values of a raw capture with placeholders.
    Anonymize {
        /// The directory of the raw capture.
        raw: PathBuf,
        /// A new directory for the fixture, like `fixtures/<model>/<version>`.
        #[arg(long)]
        out: PathBuf,
        #[command(flatten)]
        private: PrivateArgs,
    },
    /// Look for personal values in fixtures. Reports the files and the kinds
    /// of values, never the values.
    Check {
        /// The directory to check.
        #[arg(default_value = "fixtures")]
        dir: PathBuf,
        #[command(flatten)]
        private: PrivateArgs,
    },
    /// Run a scenario of reads, changes and waits against the device, and
    /// write what it answers to a transcript.
    ///
    /// The whole scenario is checked before the first step runs.
    /// Reads only call actions that read. Changes are planned and applied
    /// like with `fritz change`: they need `FRITZ_ALLOW_WRITE=1`, critical
    /// ones `FRITZ_ALLOW_CRITICAL=1` too, and the device on the allow list.
    /// Run the same scenario against `fritz-sim` with the fixture of the
    /// device, and compare the transcripts.
    Record(scenario::RecordArgs),
    /// Compare two transcripts of the same scenario step by step, and print
    /// every difference. Exits with 0 if they are equal, else with 1.
    Compare(scenario::CompareArgs),
}

#[derive(Debug, Args)]
struct PrivateArgs {
    /// A file with texts that must not be in a fixture, one per line, like
    /// one's own name or street. Defaults to `.private-patterns` if it exists.
    #[arg(long)]
    private_patterns: Option<PathBuf>,
}

impl PrivateArgs {
    fn load(&self) -> anyhow::Result<Vec<String>> {
        let default = Path::new(".private-patterns");
        let path = match &self.private_patterns {
            Some(path) => path,
            None if default.exists() => default,
            None => return Ok(Vec::new()),
        };
        anonymize::read_private_patterns(path)
            .with_context(|| format!("cannot read {}", path.display()))
    }
}

#[derive(Debug, Args)]
struct CaptureArgs {
    /// Only list what a capture would read. Loads the device and service
    /// descriptions, which need no login, and calls no action.
    #[arg(long)]
    plan: bool,

    /// A new directory for the raw capture. It contains personal data, so it
    /// must not be inside a git repository.
    #[arg(long, required_unless_present = "plan")]
    out: Option<PathBuf>,

    /// Also read call lists, phonebooks and voice messages.
    #[arg(long)]
    include_personal: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    completion::complete(Cli::command);
    let cli = Cli::parse();
    logging::init(cli.global.verbose)?;
    let global = cli.global;
    let format = global
        .output
        .unwrap_or_else(|| Format::for_terminal(io::stdout().is_terminal()));
    let load = move || {
        let overrides = Overrides {
            host: global.host,
            username: global.user,
            fingerprint: global.fingerprint,
        };
        let password = std::env::var(ENV_PASSWORD).ok().map(SecretString::from);
        let command = std::env::var(ENV_PASSWORD_COMMAND).ok();
        let command = command
            .map(|text| text.parse::<PasswordCommand>())
            .transpose()
            .with_context(|| format!("{ENV_PASSWORD_COMMAND} is invalid"))?;
        Ok::<_, anyhow::Error>(
            Context::load(
                global.config,
                global.profile,
                overrides,
                password,
                system::keychains(),
            )?
            .with_password_command(command),
        )
        .map(|context| {
            context.with_cache((!global.no_cache).then(cache::open).and_then(Result::ok))
        })
    };
    let result = match cli.command {
        // Before stdout is locked: the transport writes to it.
        Command::Mcp { personal, write } => match load() {
            Ok(ctx) => mcp::serve(ctx, personal, write).await,
            Err(e) => Err(e),
        },
        command => run(command, format, load).await,
    };
    if let (Format::Yaml, Err(error)) = (format, &result) {
        io::Write::flush(&mut io::stdout())?;
        output::yaml(&output::failure(error), &mut io::stderr())?;
        std::process::exit(1);
    }
    if let Err(error) = &result
        && unreachable(error)
    {
        eprintln!("Error: {error:?}");
        eprintln!("hint: run `fritz discover` to find the device on the local network");
        std::process::exit(1);
    }
    result
}

/// The filters of `fritz calls`.
#[derive(Debug, Args)]
struct CallsArgs {
    /// The most calls to show, after the filters.
    #[arg(long, default_value_t = 50)]
    limit: u32,
    /// Only calls of these kinds: incoming, missed, outgoing, rejected,
    /// active or all. Repeat it or separate them with commas.
    #[arg(long, value_delimiter = ',', value_parser = call_kind)]
    kind: Vec<&'static str>,
    /// Only calls of the last this many days.
    #[arg(long)]
    days: Option<u32>,
    /// Only calls whose name contains this, ignoring case, or whose
    /// number contains its digits.
    #[arg(long)]
    search: Option<String>,
    #[command(flatten)]
    watch: personal::WatchArgs,
}

impl CallsArgs {
    fn filter(&self) -> CallFilter {
        CallFilter {
            kinds: self.kind.clone(),
            days: self.days,
            search: self.search.clone(),
        }
    }
}

/// The filters of `fritz log`.
#[derive(Debug, Args)]
struct LogArgs {
    /// The most entries to show, after the filters.
    #[arg(long, default_value_t = 50)]
    limit: usize,
    /// Only entries whose message contains this, ignoring case.
    #[arg(long)]
    search: Option<String>,
    /// Only entries since a duration ago, like 30m, 24h, 7d or 2w, or
    /// since a date like 2026-11-20.
    #[arg(long)]
    since: Option<Since>,
    /// Only entries of this category: system, internet, telephony, wlan
    /// or usb. Reads the event log of the web interface, which needs a
    /// login there.
    #[arg(long, value_parser = category)]
    category: Option<&'static str>,
}

impl LogArgs {
    fn filter(&self) -> LogFilter {
        LogFilter {
            search: self.search.clone(),
            since: self.since,
            category: self.category,
        }
    }
}

/// Whether the error is that the device could not be reached or did not
/// answer in time.
fn unreachable(error: &anyhow::Error) -> bool {
    error.chain().any(|error| {
        matches!(error.downcast_ref(), Some(tr064::Error::Http(error)) if error.is_connect() || error.is_timeout())
    })
}

/// Runs a command with the context from `load`, which it loads only when
/// the command needs it. The caller handles [`Command::Mcp`] before calling
/// this function; calling it with [`Command::Mcp`] panics.
/// Runs `fritz firmware` and its subcommands.
async fn firmware(
    context: &Context,
    command: Option<FirmwareCommand>,
    format: Format,
    out: &mut impl io::Write,
) -> anyhow::Result<()> {
    match command {
        None => status::firmware(context, None, format, out).await,
        Some(FirmwareCommand::Check(state)) => {
            status::firmware(context, Some(state), format, out).await
        }
        Some(FirmwareCommand::Notes(args)) => notes::run(context, args, format, out).await,
        Some(FirmwareCommand::Update(args)) => {
            update::run(context, args, format, out, &mut io::stderr()).await
        }
    }
}

async fn run(
    command: Command,
    format: Format,
    load: impl FnOnce() -> anyhow::Result<Context>,
) -> anyhow::Result<()> {
    let out = &mut io::stdout().lock();
    match command {
        Command::Mcp { .. } => unreachable!("Command::Mcp must be handled before run()"),
        Command::Overview { system } => status::overview(&load()?, system, format, out).await,
        Command::Hosts(args) => status::hosts(&load()?, args, format, out).await,
        Command::Profiles => status::profiles(&load()?, format, out).await,
        Command::Diagnose { target, ports } => {
            diagnose::run(&load()?, &target, ports, format, out).await
        }
        Command::Mesh { tree } => status::mesh(&load()?, tree, format, out).await,
        Command::Wlan(WlanArgs {
            command: Some(WlanCommand::Qr(args)),
            ..
        }) => {
            qr::run(
                &load()?,
                args,
                io::stdout().is_terminal(),
                out,
                &mut io::stderr(),
            )
            .await
        }
        Command::Wlan(WlanArgs {
            command: None,
            network,
            clients,
            details,
        }) => {
            let views = fritz_core::wlan::Views {
                clients,
                details: details || network.is_some(),
            };
            status::wlan(&load()?, network.as_deref(), views, format, out).await
        }
        Command::Internet { dsl: false, .. } => status::internet(&load()?, format, out).await,
        Command::Internet { dsl: true, watch } => dsl::dsl(&load()?, watch, format, out).await,
        Command::Firmware { command } => firmware(&load()?, command, format, out).await,
        Command::Powerline => status::powerline(&load()?, format, out).await,
        Command::Traffic { watch } => traffic::traffic(&load()?, watch, format, out).await,
        Command::Interfaces { watch } => interfaces::interfaces(&load()?, watch, format, out).await,
        Command::Smarthome(args) => status::smarthome(&load()?, &args, format, out).await,
        Command::Ports => device::ports(&load()?, format, out).await,
        Command::Telephony { command: None } => device::telephony(&load()?, format, out).await,
        Command::Telephony {
            command: Some(TelephonyCommand::Update(args)),
        } => handset::run(&load()?, args, format, out, &mut io::stderr()).await,
        Command::Doctor => doctor::run(load(), format, out).await,
        Command::Capabilities => device::capabilities(&load()?, format, out).await,
        Command::Users => status::users(&load()?, format, out).await,
        Command::Dns(args) => dns::dns(&load()?, args, format, out).await,
        Command::Exposure { strict } => exposure(&load()?, strict, format, out).await,
        Command::Settings { modules } => device::settings(&load()?, &modules, format, out).await,
        Command::Calls(args) if args.watch.watch => {
            personal::watch_calls(&load()?, args.watch, format, out, &mut io::stderr()).await
        }
        Command::Calls(args) => {
            personal::calls(&load()?, &args.filter(), args.limit, format, out).await
        }
        Command::Phonebook { search } => {
            personal::phonebook(&load()?, search.as_deref(), format, out).await
        }
        Command::Log(args) => {
            personal::log(&load()?, &args.filter(), args.limit, format, out).await
        }
        Command::Discover(args) => discover::system(&mut load()?, args, format, out).await,
        Command::Config(ConfigCommand::Init { password_command }) => {
            settings::init(&mut load()?, password_command, out)
        }
        Command::Config(ConfigCommand::Show) => settings::show(&load()?, out).await,
        Command::Config(ConfigCommand::List) => settings::list(&load()?, format, out),
        Command::Tls(TlsCommand::Fingerprint) => tls::fingerprint(&load()?, out).await,
        Command::Tls(TlsCommand::Trust) => {
            tls::trust(&mut load()?, &mut io::stdin().lock(), out).await
        }
        Command::Tls(TlsCommand::Forget) => tls::forget(&mut load()?, out),
        Command::Auth(AuthCommand::Login) => auth::login(&load()?, system::read_password, out),
        Command::Auth(AuthCommand::Logout) => auth::logout(&load()?, out),
        Command::Auth(AuthCommand::Status) => auth::status(&load()?, out).await,
        Command::Tr064(command) => tr64(&load()?, command, format, out).await,
        Command::Cache(CacheCommand::Show) => cache::show(&cache::open()?, format, out),
        Command::Cache(CacheCommand::Clear) => cache::clear(&cache::open()?, out),
        Command::Change(args) => change::run(&load()?, args, format, out).await,
        Command::Reboot(args) => reboot::run(&load()?, args, format, out, &mut io::stderr()).await,
        Command::Capture(args) => capture(&load()?, args).await,
        Command::Fixture(command) => fixture(command, format, load, out).await,
        Command::Version { check } => {
            if version::run(check, format, out).await? {
                out.flush()?;
                std::process::exit(version::NEWER);
            }
            Ok(())
        }
        Command::Completion { shell } => Ok(completion::script(shell, out)?),
    }
}

/// Shows what is reachable from outside; with `strict`, exits with
/// [`status::EXPOSURE_WARNING`] if an item has the severity warning.
async fn exposure(
    context: &Context,
    strict: bool,
    format: Format,
    out: &mut impl io::Write,
) -> anyhow::Result<()> {
    if status::exposure(context, format, out).await? && strict {
        out.flush()?;
        std::process::exit(status::EXPOSURE_WARNING);
    }
    Ok(())
}

async fn tr64(
    context: &Context,
    command: Tr064Command,
    format: Format,
    out: &mut impl io::Write,
) -> anyhow::Result<()> {
    match command {
        Tr064Command::Services => tr64::services(context, format, out).await,
        Tr064Command::Actions { service } => tr64::actions(context, &service, format, out).await,
        Tr064Command::Describe { service, action } => {
            tr64::describe(context, &service, &action, format, out).await
        }
        Tr064Command::Call {
            service,
            action,
            arguments,
        } => {
            let call = tr64::Call {
                service: &service,
                action: &action,
                arguments: &arguments,
            };
            tr64::call(context, &call, format, out).await
        }
    }
}

async fn fixture(
    command: FixtureCommand,
    format: Format,
    load: impl FnOnce() -> anyhow::Result<Context>,
    out: &mut impl io::Write,
) -> anyhow::Result<()> {
    match command {
        FixtureCommand::Anonymize { raw, out, private } => {
            match anonymize::anonymize(&raw, &out, &private.load()?) {
                Ok(count) => {
                    println!("anonymized {count} files into {}", out.display());
                    Ok(())
                }
                Err(anonymize::Error::Leftovers(findings)) => {
                    report(&findings);
                    bail!("personal values remain, nothing was written")
                }
                Err(error) => Err(error.into()),
            }
        }
        FixtureCommand::Check { dir, private } => {
            let findings = anonymize::check(&dir, &private.load()?)?;
            report(&findings);
            if !findings.is_empty() {
                bail!(
                    "{} personal values found in {}",
                    findings.len(),
                    dir.display()
                );
            }
            println!("no personal values found in {}", dir.display());
            Ok(())
        }
        FixtureCommand::Record(args) => {
            scenario::record(&load()?, args, out, &mut io::stderr()).await
        }
        FixtureCommand::Compare(args) => {
            if !scenario::compare(&args, format, out)? {
                out.flush()?;
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

fn report(findings: &[anonymize::Finding]) {
    for finding in findings {
        eprintln!("{finding}");
    }
}

async fn capture(context: &Context, args: CaptureArgs) -> anyhow::Result<()> {
    let target = context.target()?;
    let url = &target.url;
    let builder = target.client()?;
    if args.plan {
        let plan = read_plan(&builder.build()?, url).await?;
        println!("{plan}");
        return Ok(());
    }
    let out = args.out.expect("clap requires --out without --plan");
    check_outside_git(&out)?;
    let (password, _) = context.password(&target).await?;
    if url.scheme() == "http" {
        eprintln!("warning: the answers travel unencrypted, use https and run `fritz tls trust`");
    }
    let client = builder.credentials(target.username()?, password).build()?;
    let plan = read_plan(&client, url).await?;
    std::fs::create_dir(&out).with_context(|| format!("cannot create {}", out.display()))?;
    let options = Options {
        include_personal: args.include_personal,
        ..Options::default()
    };
    let result = capture::run(&client, &plan, &options, |r| eprintln!("{r}")).await;
    capture::write(&plan, &result, &out)
        .with_context(|| format!("cannot write the capture to {}", out.display()))?;
    println!("{result}, saved to {}", out.display());
    match result.stopped {
        Some(error) => Err(anyhow::Error::new(error).context("the capture stopped early")),
        None => Ok(()),
    }
}

async fn read_plan(client: &Client, url: &Url) -> anyhow::Result<Plan> {
    capture::plan(client)
        .await
        .with_context(|| format!("cannot read the descriptions of {url}"))
}

/// Refuses directories inside a git repository, so that raw captures do not
/// end up in a commit.
fn check_outside_git(dir: &Path) -> anyhow::Result<()> {
    let absolute = std::path::absolute(dir)?;
    if let Some(repository) = absolute.ancestors().find(|p| p.join(".git").exists()) {
        bail!(
            "{} is inside the git repository {}, but raw captures contain personal data",
            dir.display(),
            repository.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[should_panic(expected = "Command::Mcp must be handled before run()")]
    async fn run_panics_for_mcp() {
        let _ = run(
            Command::Mcp {
                personal: false,
                write: false,
            },
            Format::Text,
            || panic!("load not expected"),
        )
        .await;
    }
}
