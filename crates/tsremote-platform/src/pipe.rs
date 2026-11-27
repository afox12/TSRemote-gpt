//! Named pipes with explicit access control and verified peer identity.
//!
//! The service is the pipe server. Each pipe is created with a security
//! descriptor that names exactly who may connect, remote clients are
//! rejected, and the first instance is created with
//! `FILE_FLAG_FIRST_PIPE_INSTANCE` so that another process cannot have
//! created ("squatted") the pipe name beforehand.
//!
//! The server learns who connected from the client's access token
//! ([`client_identity`]), which Windows captures when the client opens the
//! pipe and which the client cannot forge.

use std::os::windows::io::AsRawHandle;
use std::time::{Duration, Instant};

use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, PipeMode, ServerOptions,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::{RevertToSelf, TOKEN_QUERY};
use windows::Win32::System::Pipes::{
    GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, ImpersonateNamedPipeClient,
};
use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

use crate::error::{PlatformError, Result};
use crate::security::{SecurityDescriptor, query_token, validate_sid_text};
use crate::util::OwnedHandle;

/// Win32 error codes used while connecting.
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_PIPE_BUSY: i32 = 231;

/// `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION`: the server may read the
/// client's identity but cannot act on the client's behalf.
const QOS_IDENTIFICATION: u32 = 0x0010_0000 | 0x0001_0000;

/// Size of the pipe's kernel buffers.
const PIPE_BUFFER: u32 = 64 * 1024;

/// SDDL fragment denying all access to network logons, so the pipe can never
/// be reached through SMB even if another check were to fail.
const DENY_NETWORK: &str = "(D;;GA;;;NU)";

/// Who may connect to a pipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipeAccess {
    /// LocalSystem, Administrators and interactively logged-on users.
    /// Used for the control pipe of the installed service.
    InteractiveUsers,
    /// LocalSystem and one specific account. Used for the agent pipe and for
    /// every pipe of a console-mode (single user) instance.
    User(String),
}

impl PipeAccess {
    /// Security descriptor implementing this policy.
    pub fn sddl(&self) -> Result<String> {
        match self {
            PipeAccess::InteractiveUsers => Ok(format!(
                "D:P{DENY_NETWORK}(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)"
            )),
            PipeAccess::User(sid) => {
                validate_sid_text(sid)?;
                Ok(format!("D:P{DENY_NETWORK}(A;;GA;;;SY)(A;;GRGW;;;{sid})"))
            }
        }
    }
}

/// Creates instances of one named pipe, all with the same access policy.
pub struct PipeListener {
    name: String,
    descriptor: SecurityDescriptor,
    max_instances: usize,
    first_created: bool,
}

impl PipeListener {
    /// Prepares a listener; no pipe exists until [`PipeListener::create`].
    pub fn new(name: impl Into<String>, access: &PipeAccess, max_instances: usize) -> Result<Self> {
        let name = name.into();
        if !name.starts_with(r"\\.\pipe\") || name.len() <= r"\\.\pipe\".len() {
            return Err(PlatformError::InvalidArgument(format!(
                "{name:?} is not a local pipe name"
            )));
        }
        Ok(Self {
            name,
            descriptor: SecurityDescriptor::from_sddl(&access.sddl()?)?,
            max_instances: max_instances.clamp(1, 254),
            first_created: false,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Creates the next pipe instance. The very first call fails when a pipe
    /// with this name already exists, whoever created it.
    pub fn create(&mut self) -> Result<NamedPipeServer> {
        let mut options = ServerOptions::new();
        options
            .pipe_mode(PipeMode::Byte)
            .reject_remote_clients(true)
            .first_pipe_instance(!self.first_created)
            .max_instances(self.max_instances)
            .in_buffer_size(PIPE_BUFFER)
            .out_buffer_size(PIPE_BUFFER);
        let mut attributes = self.descriptor.attributes();
        // SAFETY: `attributes` is a valid SECURITY_ATTRIBUTES whose descriptor
        // is owned by `self` and outlives the call.
        let server = unsafe {
            options.create_with_security_attributes_raw(&self.name, (&raw mut attributes).cast())
        }
        .map_err(PlatformError::io(format!("creating pipe {}", self.name)))?;
        self.first_created = true;
        Ok(server)
    }
}

/// Identity of the process at the other end of a pipe connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIdentity {
    pub process_id: u32,
    pub user_sid: String,
    pub session_id: u32,
    pub elevated: bool,
}

/// Undoes thread impersonation when dropped, including on early returns.
struct ImpersonationGuard;

impl Drop for ImpersonationGuard {
    fn drop(&mut self) {
        // SAFETY: no arguments. Failing to revert would leave the thread
        // running with the client's identity, which must never happen.
        if unsafe { RevertToSelf() }.is_err() {
            std::process::abort();
        }
    }
}

/// Identity of the client connected to `pipe`, taken from the access token
/// Windows captured when the client opened the pipe.
///
/// The function is synchronous on purpose: impersonation is a property of
/// the thread, so there must be no `.await` between impersonating and
/// reverting.
pub fn client_identity(pipe: &NamedPipeServer) -> Result<PeerIdentity> {
    let handle = HANDLE(pipe.as_raw_handle());

    let mut process_id = 0u32;
    // SAFETY: `handle` is a live pipe handle and the out pointer is valid.
    unsafe { GetNamedPipeClientProcessId(handle, &mut process_id) }
        .map_err(PlatformError::win32("GetNamedPipeClientProcessId"))?;

    // SAFETY: `handle` is a connected pipe handle owned by `pipe`.
    unsafe { ImpersonateNamedPipeClient(handle) }
        .map_err(PlatformError::win32("ImpersonateNamedPipeClient"))?;
    let guard = ImpersonationGuard;
    let mut token = HANDLE::default();
    // SAFETY: the current-thread pseudo handle is always valid. `openasself`
    // is true so that the access check uses the service's own identity.
    let opened = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token) };
    drop(guard);
    opened.map_err(PlatformError::win32("OpenThreadToken"))?;
    let token = OwnedHandle(token);

    let info = query_token(token.raw())?;
    Ok(PeerIdentity {
        process_id,
        user_sid: info.user_sid,
        session_id: info.session_id,
        elevated: info.elevated,
    })
}

/// Process id of the server a client is connected to.
pub fn server_process_id(pipe: &NamedPipeClient) -> Result<u32> {
    let mut process_id = 0u32;
    // SAFETY: `pipe` owns a live handle and the out pointer is valid.
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut process_id) }
        .map_err(PlatformError::win32("GetNamedPipeServerProcessId"))?;
    Ok(process_id)
}

/// Why a client could not connect.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// No process is serving the pipe.
    #[error("no process is listening on {0}")]
    NotFound(String),
    /// Every instance stayed busy until the deadline.
    #[error("{0} stayed busy")]
    Busy(String),
    /// Windows refused the connection.
    #[error("cannot connect to {name}: {source}")]
    Io {
        name: String,
        #[source]
        source: std::io::Error,
    },
}

impl ConnectError {
    pub fn is_access_denied(&self) -> bool {
        matches!(self, ConnectError::Io { source, .. } if source.raw_os_error() == Some(5))
    }
}

/// Connects to a pipe, retrying while all instances are busy.
///
/// The connection only grants the server the right to *identify* the client,
/// never to act on its behalf.
pub async fn connect(
    name: &str,
    timeout: Duration,
) -> std::result::Result<NamedPipeClient, ConnectError> {
    let deadline = Instant::now() + timeout;
    loop {
        let mut options = ClientOptions::new();
        options
            .pipe_mode(PipeMode::Byte)
            .security_qos_flags(QOS_IDENTIFICATION);
        match options.open(name) {
            Ok(client) => return Ok(client),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                if Instant::now() >= deadline {
                    return Err(ConnectError::Busy(name.to_owned()));
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => {
                return Err(ConnectError::NotFound(name.to_owned()));
            }
            Err(source) => {
                return Err(ConnectError::Io {
                    name: name.to_owned(),
                    source,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::process::current_process_id;
    use crate::security::{current_token_info, current_user_sid};

    fn unique_name(tag: &str) -> String {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        format!(
            r"\\.\pipe\tsremote-test-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        )
    }

    fn own_access() -> PipeAccess {
        PipeAccess::User(current_user_sid().unwrap())
    }

    #[test]
    fn access_policies_produce_valid_sddl() {
        for access in [PipeAccess::InteractiveUsers, own_access()] {
            let sddl = access.sddl().unwrap();
            assert!(sddl.starts_with("D:P(D;;GA;;;NU)"), "{sddl}");
            assert!(
                !sddl.contains(";WD)"),
                "Everyone must never be granted access"
            );
            SecurityDescriptor::from_sddl(&sddl).unwrap();
        }
        assert!(
            PipeAccess::User("S-1-1-0)(A;;GA;;;WD".into())
                .sddl()
                .is_err()
        );
    }

    #[test]
    fn pipe_names_are_validated() {
        assert!(PipeListener::new("tsremote", &own_access(), 1).is_err());
        assert!(PipeListener::new(r"\\server\pipe\x", &own_access(), 1).is_err());
        assert!(PipeListener::new(r"\\.\pipe\", &own_access(), 1).is_err());
    }

    #[tokio::test]
    async fn round_trip_and_peer_identity() {
        let name = unique_name("rt");
        let mut listener = PipeListener::new(&name, &own_access(), 4).unwrap();
        let mut server = listener.create().unwrap();

        let client_name = name.clone();
        let client = tokio::spawn(async move {
            let mut client = connect(&client_name, Duration::from_secs(5)).await.unwrap();
            assert_eq!(server_process_id(&client).unwrap(), current_process_id());
            client.write_all(b"ping").await.unwrap();
            let mut reply = [0u8; 4];
            client.read_exact(&mut reply).await.unwrap();
            reply
        });

        server.connect().await.unwrap();
        let peer = client_identity(&server).unwrap();
        let me = current_token_info().unwrap();
        assert_eq!(peer.process_id, current_process_id());
        assert_eq!(peer.user_sid, me.user_sid);
        assert_eq!(peer.session_id, me.session_id);
        assert_eq!(peer.elevated, me.elevated);
        // Reading the identity must not leave the thread impersonating.
        assert_eq!(current_token_info().unwrap(), me);

        let mut request = [0u8; 4];
        server.read_exact(&mut request).await.unwrap();
        assert_eq!(&request, b"ping");
        server.write_all(b"pong").await.unwrap();
        assert_eq!(&client.await.unwrap(), b"pong");
    }

    #[tokio::test]
    async fn a_second_listener_cannot_take_over_the_name() {
        let name = unique_name("squat");
        let mut first = PipeListener::new(&name, &own_access(), 4).unwrap();
        let _server = first.create().unwrap();
        // The same listener may add instances ...
        let _second_instance = first.create().unwrap();
        // ... but an independent listener must fail on its first instance.
        let mut intruder = PipeListener::new(&name, &own_access(), 4).unwrap();
        assert!(intruder.create().is_err());
    }

    #[tokio::test]
    async fn connecting_to_a_missing_pipe_reports_not_found() {
        let err = connect(&unique_name("missing"), Duration::from_millis(200))
            .await
            .unwrap_err();
        assert!(matches!(err, ConnectError::NotFound(_)), "{err:?}");
        assert!(!err.is_access_denied());
    }

    #[tokio::test]
    async fn busy_pipe_times_out() {
        let name = unique_name("busy");
        let mut listener = PipeListener::new(&name, &own_access(), 1).unwrap();
        let server = listener.create().unwrap();
        // The only instance is taken by this client ...
        let _first = connect(&name, Duration::from_secs(5)).await.unwrap();
        server.connect().await.unwrap();
        // ... so a second client finds the pipe busy until its deadline.
        let err = connect(&name, Duration::from_millis(150))
            .await
            .unwrap_err();
        assert!(matches!(err, ConnectError::Busy(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_pipe_for_another_account_denies_this_user() {
        // LocalService never matches the account running the tests.
        let name = unique_name("deny");
        let mut listener =
            PipeListener::new(&name, &PipeAccess::User("S-1-5-19".into()), 1).unwrap();
        let _server = listener.create().unwrap();
        let err = connect(&name, Duration::from_millis(500))
            .await
            .unwrap_err();
        assert!(err.is_access_denied(), "{err:?}");
    }
}
