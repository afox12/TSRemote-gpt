//! Tests of the real `tsremote.exe`: one file, started in its different
//! roles as separate processes.
//!
//! The service runs in console mode on the loopback interface, so nothing
//! here needs administrator rights, Tailscale or a second machine - and
//! nothing here says anything about those.

use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_tsremote");

fn unique(tag: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}

fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A service process in console mode, stopped and cleaned up on drop.
struct Service {
    child: Child,
    instance: String,
    dir: PathBuf,
    port: u16,
}

impl Service {
    fn start(tag: &str, agent: bool) -> Self {
        let instance = unique(tag);
        let dir = std::env::temp_dir().join(format!("tsremote-exe-{instance}"));
        let port = free_port();
        let mut command = Command::new(EXE);
        command
            .args(["--instance", &instance, "service", "console", "--loopback"])
            .args(["--port", &port.to_string()])
            .arg("--data-dir")
            .arg(&dir);
        if !agent {
            command.arg("--no-agent");
        }
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("tsremote.exe starts");
        let service = Self {
            child,
            instance,
            dir,
            port,
        };
        service.wait_until("the service answers", |s| {
            s.tool(&["status"]).status.success()
        });
        service
    }

    /// Runs the command line tool against this service.
    fn tool(&self, args: &[&str]) -> Output {
        Command::new(EXE)
            .args(["--instance", &self.instance])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("tsremote.exe runs")
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        let output = self.tool(&all);
        assert!(
            output.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("JSON output")
    }

    fn wait_until(&self, what: &str, check: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !check(self) {
            assert!(Instant::now() < deadline, "timed out waiting for: {what}");
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    fn address(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// Asks the service to stop and returns its exit code.
    fn shutdown(&mut self) -> Option<i32> {
        assert!(self.tool(&["shutdown"]).status.success());
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            assert!(Instant::now() < deadline, "the service did not exit");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn one_file_runs_as_service_agent_and_command_line_tool() {
    let mut service = Service::start("roles", true);

    // The service started the desktop agent - the same file, as a second
    // process - and accepted it on the agent pipe.
    service.wait_until("the agent attaches", |s| {
        s.json(&["status"])["agent"]["state"] == "connected"
    });
    let status = service.json(&["status"]);
    assert_eq!(status["mode"], "console");
    assert_eq!(status["bind"], "loopback");
    assert_eq!(status["listener"]["state"], "listening");
    let agent_pid = status["agent"]["process_id"].as_u64().unwrap();
    let service_pid = status["process_id"].as_u64().unwrap();
    assert_eq!(service_pid, u64::from(service.child.id()));
    assert_ne!(
        agent_pid, service_pid,
        "service and agent are separate processes"
    );
    assert!(
        status["agent"]["desktop"]["monitor_count"]
            .as_u64()
            .is_some()
    );

    // Plain text output reaches a redirected stdout although the program is
    // built for the GUI subsystem.
    let plain = service.tool(&["status"]);
    assert!(
        text(&plain).contains("Desktop agent    connected"),
        "{}",
        text(&plain)
    );

    // The agent exits together with the service.
    assert_eq!(service.shutdown(), Some(0));
    let gone = Instant::now() + Duration::from_secs(10);
    loop {
        let listed = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {agent_pid}"), "/NH"])
            .output()
            .unwrap();
        if !String::from_utf8_lossy(&listed.stdout).contains(&agent_pid.to_string()) {
            break;
        }
        assert!(
            Instant::now() < gone,
            "the agent process {agent_pid} is still running"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn two_services_pair_and_exchange_messages_through_the_command_line() {
    let a = Service::start("pair-a", false);
    let b = Service::start("pair-b", false);

    // Exit code 2: the service answered with an error.
    let refused = b.tool(&["connect", &a.address()]);
    assert_eq!(refused.status.code(), Some(2), "{}", text(&refused));
    assert!(text(&refused).contains("not paired"), "{}", text(&refused));

    let code = a.json(&["pair"])["code"].as_str().unwrap().replace(' ', "");
    let connected = b.tool(&[
        "connect",
        &a.address(),
        "--pair",
        &code,
        "-m",
        "hello from b",
    ]);
    assert!(connected.status.success(), "{}", text(&connected));
    assert!(text(&connected).contains("Connected."));

    a.wait_until("the message arrives", |s| {
        s.json(&["sessions"])
            .as_array()
            .is_some_and(|list| list.len() == 1 && list[0]["texts_received"] == 1)
    });
    let incoming = a.json(&["sessions"])[0]["local_id"]
        .as_u64()
        .unwrap()
        .to_string();
    assert!(
        a.tool(&["send", &incoming, "hello from a"])
            .status
            .success()
    );
    b.wait_until("the reply arrives", |s| {
        s.json(&["sessions"])[0]["texts_received"] == 1
    });

    let ping = b.json(&["ping", &a.address(), "-c", "3"]);
    assert!(ping["rtt"]["samples"].as_u64().unwrap() >= 3, "{ping}");

    let trusted = a.json(&["trusted"]);
    let device = trusted[0]["device_id"].as_str().unwrap().to_owned();
    assert!(a.tool(&["revoke", &device]).status.success());
    b.wait_until("the session ends", |s| {
        s.json(&["sessions"]).as_array().unwrap().is_empty()
    });
    assert_eq!(b.tool(&["connect", &a.address()]).status.code(), Some(2));
}

#[test]
fn command_line_errors_have_distinct_exit_codes() {
    // No service is listening for this instance: exit code 1 and a hint.
    let instance = unique("nobody");
    let output = Command::new(EXE)
        .args(["--instance", &instance, "status"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output).contains("tsremote service console"),
        "{}",
        text(&output)
    );

    // The Windows service entry point refuses to run by hand.
    let output = Command::new(EXE)
        .args(["service", "run"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output).contains("Windows starts it"),
        "{}",
        text(&output)
    );

    // Help and version work and name the single program.
    let output = Command::new(EXE)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(text(&output).starts_with("tsremote "), "{}", text(&output));
    let help = Command::new(EXE)
        .arg("--help")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let help = text(&help);
    for word in [
        "status",
        "devices",
        "connect",
        "pair",
        "service",
        "diagnostics",
    ] {
        assert!(help.contains(word), "help lacks {word}: {help}");
    }
    // Internal roles are not advertised as commands.
    assert!(
        !help
            .lines()
            .any(|line| line.trim_start().starts_with("agent")),
        "{help}"
    );
}
