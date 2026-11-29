//! Local, UAC-approved replacement of a per-user daemon. No service control,
//! token manipulation, installation, firewall change or forced termination.

use std::time::Duration;

use anyhow::{Context, bail, ensure};
use tokio::io::{AsyncRead, AsyncWrite};
use tsremote_core::paths::control_pipe_name;
use tsremote_core::{AppPaths, Config, DataScope};
use tsremote_ipc::codec::{MessageReader, MessageWriter};
use tsremote_ipc::control::{
    AgentView, ClientMessage, Request, Response, ServerMessage, StatusInfo,
};
use tsremote_platform::pipe::{self, ConnectError, server_process_id};
use tsremote_platform::process::{ProcessExitWaiter, process_image_path, process_token_info};
use tsremote_platform::security::current_token_info;
use tsremote_security::{DeviceIdentity, TrustStore, storage};

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const EXIT_TIMEOUT: Duration = Duration::from_secs(35);

pub(super) enum Prepared {
    Absent,
    Reuse,
    Restart(Box<(AppPaths, Config)>),
}

fn reuse_existing(elevated: bool, version: &str) -> bool {
    elevated
        && tsremote_core::version::background_compatible(
            version,
            tsremote_core::version::MIN_BACKGROUND_VERSION,
        )
        .unwrap_or(false)
}

fn validate_target(
    mode: &str,
    actual_instance: Option<&str>,
    expected_instance: Option<&str>,
    peer_sid: &str,
    current_sid: &str,
) -> anyhow::Result<()> {
    ensure!(
        mode == "console",
        "an installed Windows service cannot be replaced by administrator console control"
    );
    ensure!(
        actual_instance == expected_instance,
        "the running TS Remote instance does not match the requested one"
    );
    ensure!(
        peer_sid == current_sid,
        "administrator restart must use the same Windows account as the running TS Remote instance; switching accounts at UAC is not supported"
    );
    Ok(())
}

/// Reads the existing identity without ever creating a replacement, and
/// verifies that both protected stores can be opened by this same account.
/// Repeated after shutdown so missing/corrupt data fails closed.
fn verify_existing_data(paths: &AppPaths, status: &StatusInfo) -> anyhow::Result<()> {
    let key = storage::open_from_file(&paths.identity_file(), "identity")?
        .context("the existing device identity is missing; refusing to create a replacement")?;
    let identity =
        DeviceIdentity::from_pkcs8(&key).context("cannot open the existing device identity")?;
    ensure!(
        identity.device_id() == status.device_id,
        "the stored identity differs from the running device; refusing to replace it"
    );
    if status.trusted_devices > 0 {
        ensure!(
            paths.trust_store_file().is_file(),
            "the existing pairing store is missing"
        );
    }
    let _ = TrustStore::load(&paths.trust_store_file())
        .context("cannot open the existing pairing store")?;
    Ok(())
}

async fn rpc<R, W>(
    reader: &mut MessageReader<R>,
    writer: &mut MessageWriter<W>,
    id: u64,
    request: Request,
) -> anyhow::Result<Response>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    tokio::time::timeout(RPC_TIMEOUT, async {
        writer.write(&ClientMessage { id, request }).await?;
        match reader.read::<ServerMessage>().await? {
            ServerMessage::Reply {
                id: reply_id,
                ok: Some(response),
                error: None,
            } if reply_id == id => Ok(response),
            ServerMessage::Reply {
                error: Some(error), ..
            } => Err(anyhow::anyhow!(error)),
            _ => bail!("unexpected reply while preparing administrator restart"),
        }
    })
    .await
    .context("the running TS Remote instance did not answer")?
}

/// Called only after `ConsoleArgs` has confirmed that this process is
/// elevated. A compatible elevated daemon is reused without a shutdown.
pub(super) async fn request(instance: Option<&str>) -> anyhow::Result<Prepared> {
    let current = current_token_info().context("cannot inspect administrator restart rights")?;
    ensure!(
        current.elevated,
        "administrator restart requires local UAC approval"
    );
    let pipe_name = control_pipe_name(instance);
    let pipe = match pipe::connect(&pipe_name, RPC_TIMEOUT).await {
        Ok(pipe) => pipe,
        Err(ConnectError::NotFound(_)) => return Ok(Prepared::Absent),
        Err(error) => {
            return Err(error)
                .context("cannot inspect the existing TS Remote instance; it was not stopped");
        }
    };
    // Verify the actual server on this one connection. Do not reconnect
    // between checking its identity and sending the shutdown request.
    let pid = server_process_id(&pipe).context("cannot identify the running TS Remote instance")?;
    let peer = process_token_info(pid).context("cannot inspect the running account")?;
    ensure!(
        peer.user_sid == current.user_sid,
        "administrator restart must use the same Windows account; the running instance was not stopped"
    );
    ensure!(
        peer.session_id == current.session_id,
        "cannot replace an instance in another Windows session"
    );
    let image = process_image_path(pid).context("cannot inspect the running executable")?;
    ensure!(
        image
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(tsremote_core::version::exe::MAIN)),
        "the connected process is not tsremote.exe; the running instance was not stopped"
    );
    // Upgrades normally come from a new extraction directory. The connected
    // pipe's SID/session and the existing DPAPI identity, rather than its old
    // executable location, bind this handoff to the user's data.
    let exit =
        ProcessExitWaiter::open(pid).context("cannot wait safely for the running instance")?;
    let (read, write) = tokio::io::split(pipe);
    let mut reader = MessageReader::new(read);
    let mut writer = MessageWriter::new(write);
    let status = match rpc(&mut reader, &mut writer, 1, Request::GetStatus).await? {
        Response::Status(status) => status,
        _ => bail!("the running instance did not provide its status"),
    };
    validate_target(
        &status.mode,
        status.instance.as_deref(),
        instance,
        &peer.user_sid,
        &current.user_sid,
    )?;
    ensure!(
        status.process_id == pid,
        "the status does not describe the connected server"
    );
    if reuse_existing(peer.elevated, &status.app_version) {
        // Repeated administrator-control requests from separate windows must
        // not tear down the compatible daemon the first request just started.
        return Ok(Prepared::Reuse);
    }
    let dir = std::path::PathBuf::from(&status.data_dir);
    ensure!(
        dir.is_absolute(),
        "the running instance uses an ambiguous data directory; restart it locally with an absolute path"
    );
    let paths = AppPaths::with_data_dir(DataScope::User, dir, instance)?;
    let mut config = Config::load(&paths.config_file()).context(
        "cannot reload the existing configuration; the running instance was not stopped",
    )?;
    // These settings can have been supplied as command-line overrides.
    config.network.port = status.port;
    config.network.bind = match status.bind.as_str() {
        "loopback" => tsremote_core::config::BindMode::Loopback,
        "tailscale" => tsremote_core::config::BindMode::Tailscale,
        _ => bail!("the running instance reports an unsupported bind policy"),
    };
    if matches!(status.agent, AgentView::Disabled) {
        config.agent.auto_start = false;
    }
    config.validate()?;
    verify_existing_data(&paths, &status)?;
    // All checks that can leave the old instance untouched precede this.
    let shutdown = rpc(&mut reader, &mut writer, 2, Request::Shutdown).await;
    drop(reader);
    drop(writer);
    // Shutdown can close the pipe before its acknowledgement is flushed.
    // A natural exit of the exact process we validated is still sufficient;
    // an unacknowledged request must never be followed by a forced kill.
    let exited = exit.wait(EXIT_TIMEOUT).await?;
    match shutdown {
        Ok(Response::Ok) => {}
        Err(error) if exited => {
            tracing::debug!(%error, "the old console exited before acknowledging shutdown")
        }
        Err(error) => {
            return Err(error).context(
                "the old console did not acknowledge shutdown or exit; no replacement was started",
            );
        }
        Ok(_) => bail!("the running console instance did not accept a graceful shutdown"),
    }
    ensure!(
        exited,
        "the old console instance has not exited; no process was forced to stop and no replacement was started"
    );
    // Natural process exit releases both named pipes/single-instance locks.
    verify_existing_data(&paths, &status)?;
    Ok(Prepared::Restart(Box::new((paths, config))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_administrator_control_reuses_a_compatible_elevated_daemon() {
        let minimum = tsremote_core::version::MIN_BACKGROUND_VERSION;
        assert!(reuse_existing(true, minimum));
        assert!(reuse_existing(true, "9.0.0"));
        assert!(!reuse_existing(false, minimum));
        assert!(!reuse_existing(true, "0.0.1"));
        assert!(!reuse_existing(true, "unknown"));
    }

    #[test]
    fn administrator_handoff_never_switches_account_instance_or_service_mode() {
        assert!(
            validate_target(
                "console",
                Some("dev"),
                Some("dev"),
                "S-1-5-21-1",
                "S-1-5-21-1"
            )
            .is_ok()
        );
        assert!(validate_target("service", None, None, "S-1-5-18", "S-1-5-18").is_err());
        assert!(
            validate_target(
                "console",
                Some("other"),
                Some("dev"),
                "S-1-5-21-1",
                "S-1-5-21-1"
            )
            .is_err()
        );
        assert!(validate_target("console", None, None, "S-1-5-21-1", "S-1-5-21-2").is_err());
    }
}
