//! `tsremote.exe` - command line and diagnostics tool of TS Remote.
//!
//! The tool talks to the running TS Remote service over its control pipe.
//! `service ...` manages the Windows service itself and `diagnostics` also
//! works while the service is down.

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
    /// Talk to a named instance of the service (development).
    #[arg(long, global = true)]
    instance: Option<String>,
    /// Print machine readable JSON instead of text.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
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
    /// End a session.
    Disconnect {
        /// Session id from `tsremote sessions`.
        session: u64,
    },
    /// Send a text message on a session.
    Send { session: u64, text: String },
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
    /// Allow a paired device to connect to this device.
    Allow { device: String },
    /// Forbid a paired device to connect to this device (pairing is kept).
    Deny { device: String },
    /// Print events of the service as they happen.
    Watch,
    /// Manage the Windows service (needs an elevated prompt).
    #[command(subcommand)]
    Service(ServiceCommand),
    /// Check every layer and print a report.
    Diagnostics {
        /// Also measure the path to this device.
        #[arg(long, value_name = "DEVICE")]
        target: Option<String>,
        /// Replace IP addresses with placeholders, for sharing the report.
        #[arg(long)]
        redact: bool,
    },
    /// Stop a service running in console mode.
    Shutdown,
}

#[derive(Subcommand)]
enum ServiceCommand {
    /// Register the service and start it.
    Install {
        /// Register only; do not start the service.
        #[arg(long)]
        no_start: bool,
    },
    /// Stop and remove the service.
    Uninstall,
    Start,
    Stop,
    Status,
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
                if let (Some(id), Event::Session(tsremote_session::SessionEvent::Updated { session })) = (only_session, &event) {
                    if session.local_id == id && session.state.is_closed() {
                        return Ok(());
                    }
                }
            }
            result = tokio::signal::ctrl_c() => {
                result.context("cannot wait for Ctrl+C")?;
                return Ok(());
            }
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let instance = match cli.instance {
        Some(instance) => {
            validate_instance_name(&instance)?;
            Some(instance)
        }
        None => instance_from_env()?,
    };
    let ctx = Context_ {
        instance,
        json: cli.json,
    };

    match cli.command {
        Command::Service(command) => match command {
            ServiceCommand::Install { no_start } => service_cmd::install(!no_start),
            ServiceCommand::Uninstall => service_cmd::uninstall(),
            ServiceCommand::Start => service_cmd::start(),
            ServiceCommand::Stop => service_cmd::stop(),
            ServiceCommand::Status => service_cmd::status(),
        },
        Command::Diagnostics { target, redact } => {
            let report = diagnostics::report(ctx.instance.as_deref(), target.as_deref()).await;
            print!(
                "{}",
                if redact {
                    output::redact(&report)
                } else {
                    report
                }
            );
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
            ctx.client().await?.call(request, TIMEOUT).await?;
            println!("{device} may now connect to this device.");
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

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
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
    match runtime.block_on(run(cli)) {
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
