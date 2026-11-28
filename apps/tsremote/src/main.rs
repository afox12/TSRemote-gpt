//! `tsremote.exe` - TS Remote in one executable.
//!
//! The same file plays every role, chosen by the arguments:
//!
//! * **window** (no arguments, e.g. a double-click): the user interface;
//! * **command line tool** (`status`, `connect`, `pair`, ...): talks to the
//!   running service over its control pipe;
//! * **service** (`service run`, started by Windows, or `service console`,
//!   started by a person or by the window): the background daemon;
//! * **desktop agent** (`agent`, started by the service in the user's
//!   session).
//!
//! Window, service and agent are still separate *processes* - Windows
//! isolates services from every desktop - they just share one file.
//!
//! The program is built for the Windows GUI subsystem so that a double-click
//! does not flash a console window. When it is used from a terminal it
//! attaches to that terminal's console for its output. One consequence: an
//! interactive shell does not wait for a GUI-subsystem program, so the prompt
//! returns before the output is complete. Scripts are unaffected when they
//! capture the output or wait explicitly (`tsremote status | Out-String`,
//! `Start-Process -Wait`, `cmd /c start /wait`).

#![windows_subsystem = "windows"]

mod diagnostics;
mod output;
mod service_cmd;

use std::collections::HashMap;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use tsremote_core::paths::{control_pipe_name, instance_from_env, validate_instance_name};
use tsremote_ipc::ControlClient;
use tsremote_ipc::client::ClientError;
use tsremote_ipc::control::{Event, Request, Response};

/// Time allowed for ordinary requests.
const TIMEOUT: Duration = Duration::from_secs(20);
/// Time allowed for requests that open a connection to another device.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Parser)]
#[command(
    name = "tsremote",
    version,
    about = "TS Remote - peer-to-peer remote control over Tailscale"
)]
struct Cli {
    /// Use a named instance of the service (development).
    #[arg(long, global = true)]
    instance: Option<String>,
    /// Print machine readable JSON instead of text.
    #[arg(long, global = true)]
    json: bool,
    /// Start hidden with a notification icon (used by Windows sign-in startup).
    #[arg(long)]
    background: bool,
    /// Without a command the window is opened.
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Show the state of this device: service, Tailscale, listener, agent.
    Status,
    /// List the devices of the tailnet with their pairing and session state.
    Devices {
        /// Ask Tailscale again instead of using the cached list.
        #[arg(long)]
        refresh: bool,
    },
    /// List the current sessions.
    Sessions,
    /// List the paired (trusted) devices.
    Trusted,
    /// Measure the TS Remote round-trip time to a paired device.
    Ping {
        device: String,
        /// Number of round-trip samples (1-20).
        #[arg(short = 'c', long, default_value_t = 5)]
        count: u32,
    },
    /// Open a session to a device.
    Connect {
        /// Device name, Tailscale address or node id.
        device: String,
        /// Pair first, using the code shown by `tsremote pair` on the device.
        #[arg(long, value_name = "CODE")]
        pair: Option<String>,
        /// Send this text once connected.
        #[arg(short, long)]
        message: Option<String>,
        /// Stay attached and print session events until Ctrl+C.
        #[arg(short, long)]
        watch: bool,
    },
    /// Open the window and show the screen of a paired device.
    View {
        /// Device name, Tailscale address or node id.
        device: String,
    },
    /// End a session.
    Disconnect {
        /// Session id from `tsremote sessions`.
        session: u64,
    },
    /// Send a text message on a session.
    Send { session: u64, text: String },
    /// Send files to the device of a session; they are saved in its
    /// `Downloads\TS Remote` folder.
    SendFile {
        /// Session id from `tsremote sessions`.
        session: u64,
        #[arg(required = true)]
        files: Vec<std::path::PathBuf>,
    },
    /// Let another device pair with this one: shows a one-time code.
    Pair {
        /// Switch pairing mode off again.
        #[arg(long)]
        cancel: bool,
    },
    /// Remove a paired device and end its sessions.
    Revoke {
        /// Name or device id from `tsremote trusted`.
        device: String,
    },
    /// Allow a paired device to view and control this device, including audio, clipboard and files.
    Allow { device: String },
    /// Forbid a paired device to connect to this device (pairing is kept).
    Deny { device: String },
    /// Print events of the service as they happen.
    Watch,
    /// Manage or run the service (`install`, `start`, ... need an elevated prompt).
    #[command(subcommand)]
    Service(ServiceCommand),
    /// Run as the desktop agent. Started by the service, not by hand.
    #[command(hide = true)]
    Agent(tsremote_agent::AgentArgs),
    /// Check every layer and print a report.
    Diagnostics {
        /// Also measure the path to this device.
        #[arg(long, value_name = "DEVICE")]
        target: Option<String>,
        /// Replace IP addresses with placeholders, for sharing the report.
        #[arg(long)]
        redact: bool,
        /// Save the report to a new text file (existing files are never overwritten).
        #[arg(long, value_name = "FILE")]
        output: Option<std::path::PathBuf>,
    },
    /// Stop a service running in console mode.
    Shutdown,
}

#[derive(Subcommand)]
enum ServiceCommand {
    /// Install TS Remote as a Windows service and start it: copies this
    /// program to %ProgramFiles%\TS Remote and registers the copy.
    Install {
        /// Register only; do not start the service.
        #[arg(long)]
        no_start: bool,
        /// Register this file where it is instead of copying it.
        #[arg(long)]
        in_place: bool,
        /// Also allow inbound connections from Tailscale addresses in
        /// Windows Firewall.
        #[arg(long)]
        firewall: bool,
    },
    /// Stop and remove the service.
    Uninstall,
    Start,
    Stop,
    Status,
    /// Run the service as an ordinary process of the current user: no
    /// installation, no administrator rights. Stops with Ctrl+C.
    Console(tsremote_service::console::ConsoleArgs),
    /// Entry point used by Windows to start the installed service.
    #[command(hide = true)]
    Run,
}

struct Context_ {
    instance: Option<String>,
    json: bool,
}

impl Context_ {
    async fn client(&self) -> anyhow::Result<ControlClient> {
        let pipe = control_pipe_name(self.instance.as_deref());
        Ok(ControlClient::connect(&pipe, Duration::from_secs(5)).await?)
    }

    /// Prints a response either as JSON or with `render`.
    fn show<T: serde::Serialize>(
        &self,
        value: &T,
        render: impl FnOnce(&T) -> String,
    ) -> anyhow::Result<()> {
        if self.json {
            println!("{}", serde_json::to_string_pretty(value)?);
        } else {
            println!("{}", render(value));
        }
        Ok(())
    }
}

fn unexpected(response: Response) -> anyhow::Error {
    anyhow::anyhow!("unexpected answer from the service: {response:?}")
}

fn print_event(event: &Event, states: &mut HashMap<u64, String>) {
    let text = match event {
        Event::Session(event) => output::session_event(event, states),
        Event::PathChanged {
            local_id,
            peer_name,
            old,
            new,
        } => Some(format!(
            "session {local_id} with {peer_name}: Tailscale path changed from {old} to {new}"
        )),
        Event::Listener(view) => Some(format!(
            "listener: {}",
            serde_json::to_string(view).unwrap_or_default()
        )),
        Event::Agent(view) => Some(format!(
            "desktop agent: {}",
            serde_json::to_string(view).unwrap_or_default()
        )),
        Event::InputStatus { blocked, reason } => Some(if *blocked {
            reason
                .clone()
                .unwrap_or_else(|| "Windows is blocking remote input.".to_owned())
        } else {
            "Windows accepts remote input again.".to_owned()
        }),
        Event::TrustChanged => Some("the list of paired devices changed".to_owned()),
        Event::PairingChanged { active } => Some(format!(
            "pairing mode {}",
            if *active { "enabled" } else { "ended" }
        )),
    };
    if let Some(text) = text {
        let now =
            tsremote_core::timeutil::format_unix_local(tsremote_core::timeutil::unix_now_secs());
        println!("{} {text}", &now[11..]);
    }
}

/// Prints events until Ctrl+C or until the service goes away. With
/// `only_session` set, returns once that session has closed.
async fn watch(
    ctx: &Context_,
    client: &ControlClient,
    only_session: Option<u64>,
) -> anyhow::Result<()> {
    let mut events = client.subscribe(TIMEOUT).await?;
    let mut states = HashMap::new();
    loop {
        tokio::select! {
            event = events.recv() => {
                let Some(event) = event else {
                    bail!("the connection to the TS Remote service was lost");
                };
                if ctx.json {
                    println!("{}", serde_json::to_string(&event)?);
                } else {
                    print_event(&event, &mut states);
                }
                if let (Some(id), Event::Session(tsremote_session::SessionEvent::Updated { session })) = (only_session, &event)
                    && session.local_id == id && session.state.is_closed() {
                        return Ok(());
                    }
            }
            result = tokio::signal::ctrl_c() => {
                result.context("cannot wait for Ctrl+C")?;
                return Ok(());
            }
        }
    }
}

fn resolve_instance(explicit: Option<String>) -> anyhow::Result<Option<String>> {
    match explicit {
        Some(instance) => {
            validate_instance_name(&instance)?;
            Ok(Some(instance))
        }
        None => Ok(instance_from_env()?),
    }
}

async fn run(command: Command, ctx: Context_) -> anyhow::Result<()> {
    match command {
        // The long-running roles never reach this function (see `main`).
        Command::Agent(_) | Command::View { .. } => {
            unreachable!("long-running roles are dispatched before the client runtime starts")
        }
        Command::Service(command) => match command {
            ServiceCommand::Install {
                no_start,
                in_place,
                firewall,
            } => service_cmd::install(!no_start, in_place, firewall).await,
            ServiceCommand::Uninstall => service_cmd::uninstall(),
            ServiceCommand::Start => service_cmd::start().await,
            ServiceCommand::Stop => service_cmd::stop(),
            ServiceCommand::Status => service_cmd::status(),
            ServiceCommand::Run | ServiceCommand::Console(_) => {
                unreachable!("long-running roles are dispatched before the client runtime starts")
            }
        },
        Command::Diagnostics {
            target,
            redact,
            output,
        } => {
            let report = diagnostics::report(ctx.instance.as_deref(), target.as_deref()).await;
            let report = if redact {
                output::redact(&report)
            } else {
                report
            };
            let report = if ctx.json {
                serde_json::to_string_pretty(&serde_json::json!({
                    "schema_version": 1, "version": tsremote_core::version::VERSION, "report": report
                }))?
            } else {
                report
            };
            if let Some(path) = output {
                diagnostics::export(&path, &report)?;
                println!("Saved diagnostics to {}.", path.display());
            } else {
                print!("{report}");
            }
            Ok(())
        }
        Command::Status => match ctx
            .client()
            .await?
            .call(Request::GetStatus, TIMEOUT)
            .await?
        {
            Response::Status(status) => ctx.show(&status, |s| output::status(s)),
            other => Err(unexpected(other)),
        },
        Command::Devices { refresh } => {
            match ctx
                .client()
                .await?
                .call(Request::ListDevices { refresh }, TIMEOUT)
                .await?
            {
                Response::Devices(devices) => ctx.show(&devices, |d| output::devices(d)),
                other => Err(unexpected(other)),
            }
        }
        Command::Sessions => match ctx
            .client()
            .await?
            .call(Request::ListSessions, TIMEOUT)
            .await?
        {
            Response::Sessions(sessions) => ctx.show(&sessions, |s| output::sessions(s)),
            other => Err(unexpected(other)),
        },
        Command::Trusted => match ctx
            .client()
            .await?
            .call(Request::ListTrusted, TIMEOUT)
            .await?
        {
            Response::Trusted(devices) => ctx.show(&devices, |d| output::trusted(d)),
            other => Err(unexpected(other)),
        },
        Command::Ping { device, count } => {
            let request = Request::Ping {
                target: device,
                count,
            };
            match ctx.client().await?.call(request, CONNECT_TIMEOUT).await? {
                Response::Ping(result) => ctx.show(&result, |r| output::ping(r)),
                other => Err(unexpected(other)),
            }
        }
        Command::Connect {
            device,
            pair,
            message,
            watch: stay,
        } => {
            let client = ctx.client().await?;
            let request = Request::Connect {
                target: device,
                pairing_code: pair,
            };
            let view = match client.call(request, CONNECT_TIMEOUT).await? {
                Response::Session(view) => view,
                other => return Err(unexpected(other)),
            };
            ctx.show(&view, |v| {
                format!("Connected.\n{}", output::session_details(v))
            })?;
            let local_id = view.session.local_id;
            if let Some(text) = message {
                match client
                    .call(Request::SendText { local_id, text }, TIMEOUT)
                    .await?
                {
                    Response::TextSent { seq } if !ctx.json => println!("Sent message #{seq}."),
                    Response::TextSent { .. } => {}
                    other => return Err(unexpected(other)),
                }
            }
            if stay {
                if !ctx.json {
                    println!(
                        "Watching session {local_id}; press Ctrl+C to detach (the session stays open)."
                    );
                }
                watch(&ctx, &client, Some(local_id)).await
            } else {
                if !ctx.json {
                    println!(
                        "The session stays open in the service. `tsremote sessions` shows it; \
                         `tsremote disconnect {local_id}` ends it."
                    );
                }
                Ok(())
            }
        }
        Command::Disconnect { session } => {
            ctx.client()
                .await?
                .call(Request::Disconnect { local_id: session }, TIMEOUT)
                .await?;
            println!("Session {session} closed.");
            Ok(())
        }
        Command::Send { session, text } => {
            let request = Request::SendText {
                local_id: session,
                text,
            };
            match ctx.client().await?.call(request, TIMEOUT).await? {
                Response::TextSent { seq } => {
                    println!("Sent message #{seq}.");
                    Ok(())
                }
                other => Err(unexpected(other)),
            }
        }
        Command::SendFile { session, files } => {
            let pipe = control_pipe_name(ctx.instance.as_deref());
            let never = std::sync::atomic::AtomicBool::new(false);
            let mut failed = 0;
            for path in &files {
                let sent =
                    tsremote_ipc::transfer::send_file(&pipe, session, path, |_, _| {}, &never)
                        .await;
                match sent {
                    Ok(answer) => println!("{}: {answer}", path.display()),
                    Err(e) => {
                        failed += 1;
                        eprintln!("{}: {e}", path.display());
                    }
                }
            }
            if failed > 0 {
                anyhow::bail!("{failed} of {} file(s) were not sent", files.len());
            }
            Ok(())
        }
        Command::Pair { cancel: true } => {
            ctx.client()
                .await?
                .call(Request::CancelPairing, TIMEOUT)
                .await?;
            println!("Pairing mode is off.");
            Ok(())
        }
        Command::Pair { cancel: false } => {
            match ctx.client().await?.call(Request::StartPairing, TIMEOUT).await? {
                Response::Pairing(started) => ctx.show(&started, |p| {
                    format!(
                        "Pairing code:  {}\n\nOn the other device run:\n    tsremote connect <this device> --pair {}\n\n\
                         The code is valid for {} minutes, for one device and {} attempts.\n\
                         Only share it with the person at the other device.",
                        p.code,
                        p.code.replace(' ', ""),
                        p.expires_in_secs / 60,
                        p.max_attempts
                    )
                }),
                other => Err(unexpected(other)),
            }
        }
        Command::Revoke { device } => {
            match ctx
                .client()
                .await?
                .call(Request::Revoke { device }, TIMEOUT)
                .await?
            {
                Response::Revoked {
                    name,
                    device_id,
                    sessions_closed,
                } => {
                    println!(
                        "Revoked {name} [{}]; {sessions_closed} session(s) closed. The device must pair again to connect.",
                        device_id.short()
                    );
                    Ok(())
                }
                other => Err(unexpected(other)),
            }
        }
        Command::Allow { device } => {
            let request = Request::SetIncomingAllowed {
                device: device.clone(),
                allowed: true,
            };
            let client = ctx.client().await?;
            client.call(request, TIMEOUT).await?;
            let response = client.call(Request::ListTrusted, TIMEOUT).await?;
            let Response::Trusted(trusted) = response else {
                return Err(unexpected(response));
            };
            let query = device.trim();
            let prefix: String = query
                .chars()
                .filter(|c| !matches!(c, '-' | ':' | ' '))
                .collect::<String>()
                .to_lowercase();
            let is_prefix = prefix.len() >= 8 && prefix.bytes().all(|b| b.is_ascii_hexdigit());
            let granted = trusted.iter().any(|entry| {
                (entry.name.eq_ignore_ascii_case(query)
                    || (is_prefix && entry.device_id.to_hex().starts_with(&prefix)))
                    && entry
                        .permissions
                        .contains(tsremote_protocol::Permissions::granted_by_pairing())
            });
            if !granted {
                anyhow::bail!(
                    "the background service has not granted full remote control. Update the installed background program to 0.2.4 or later, then run allow again; opening a new window does not update the service."
                );
            }
            println!(
                "{device} may now view and control this device, including audio, clipboard text and file transfer. Reconnect from that device to use the updated permissions."
            );
            Ok(())
        }
        Command::Deny { device } => {
            let request = Request::SetIncomingAllowed {
                device: device.clone(),
                allowed: false,
            };
            ctx.client().await?.call(request, TIMEOUT).await?;
            println!("{device} may no longer connect to this device.");
            Ok(())
        }
        Command::Watch => {
            let client = ctx.client().await?;
            if !ctx.json {
                println!("Watching TS Remote events; press Ctrl+C to stop.");
            }
            watch(&ctx, &client, None).await
        }
        Command::Shutdown => {
            ctx.client().await?.call(Request::Shutdown, TIMEOUT).await?;
            println!("The service is shutting down.");
            Ok(())
        }
    }
}

fn report_error(error: &anyhow::Error) -> ExitCode {
    eprintln!("error: {error:#}");
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    // Started with arguments: this is a command line use, so connect the
    // output to the terminal that started the program (if there is one).
    if std::env::args_os().len() > 1 {
        tsremote_platform::console::attach_parent_console();
    }
    let cli = Cli::parse();
    let json = cli.json;

    // The Windows service entry point takes no options: the installed
    // service is always the default instance with machine-wide data.
    if matches!(cli.command, Some(Command::Service(ServiceCommand::Run))) {
        return match tsremote_service::winservice::run_as_service() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => report_error(&e),
        };
    }
    let instance = match resolve_instance(cli.instance) {
        Ok(instance) => instance,
        Err(e) => return report_error(&e),
    };
    // Roles that run for the life of the process set up their own runtime.
    let command = match cli.command {
        None => {
            return match tsremote_gui::run_with_background(instance, None, cli.background) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => report_error(&anyhow::anyhow!("cannot open the window: {e}")),
            };
        }
        Some(Command::View { device }) => {
            return match tsremote_gui::run(instance, Some(device)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => report_error(&anyhow::anyhow!("cannot open the window: {e}")),
            };
        }
        Some(Command::Service(ServiceCommand::Console(args))) => {
            return match tsremote_service::console::run(args, instance) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => report_error(&e),
            };
        }
        Some(Command::Agent(args)) => return tsremote_agent::run(args, instance),
        Some(command) => command,
    };

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("error: cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(command, Context_ { instance, json })) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let kind = error
                .downcast_ref::<ClientError>()
                .and_then(ClientError::service_kind)
                .map(str::to_owned);
            if json {
                let body = serde_json::json!({ "error": { "kind": kind, "message": format!("{error:#}") } });
                eprintln!("{body}");
            } else {
                eprintln!("error: {error:#}");
            }
            // 2: the service answered with an error; 1: everything else.
            if kind.is_some() {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
