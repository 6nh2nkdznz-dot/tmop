//! Connection factory: turns an [`Endpoint`] into a connected `bollard::Docker`.
//!
//! SSH hosts are reached through an `ssh` child process that forwards a local TCP
//! port to the remote Docker socket. The process is killed when the [`SshTunnel`]
//! is dropped, so it lives exactly as long as the [`Connection`].

use super::context::Endpoint;
use super::local;
use bollard::{Docker, API_DEFAULT_VERSION};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Timeout for requests to the engine, in seconds.
pub const API_TIMEOUT_SECS: u64 = 20;

/// Remote socket that the SSH tunnel forwards to.
const REMOTE_SOCKET: &str = "/var/run/docker.sock";

/// How long to wait for the tunnel's local port to accept connections.
const TUNNEL_WAIT: Duration = Duration::from_secs(5);

/// A connected engine. Keep it alive while the engine is in use.
pub struct Connection {
    pub docker: Docker,
    pub ssh_tunnel: Option<SshTunnel>,
}

/// A running `ssh -L` process. Killed on drop.
pub struct SshTunnel {
    child: Child,
    pub local_port: u16,
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Connects to `endpoint`. Blocking: an SSH endpoint waits up to five seconds for the tunnel.
pub fn connect(endpoint: &Endpoint) -> Result<Connection, String> {
    match endpoint {
        Endpoint::NamedPipe(path) => connect_named_pipe(path).map(plain),
        Endpoint::Unix(path) => connect_unix(path).map(plain),
        Endpoint::Tcp { host, tls: None } => Docker::connect_with_http(&format!("http://{host}"), API_TIMEOUT_SECS, API_DEFAULT_VERSION)
            .map(plain)
            .map_err(|e| e.to_string()),
        Endpoint::Tcp { tls: Some(_), .. } => Err("TLS hosts are not supported in this build".into()),
        Endpoint::Ssh { host, user, port } => connect_ssh(host, user.as_deref(), *port),
    }
}

/// Settles the API version with the engine; the first request on a new connection. The client is
/// created for bollard's own API version ([`API_DEFAULT_VERSION`]), and an engine older than
/// that refuses every request that names it ("client version 1.57 is too new. Maximum supported
/// API version is 1.48"); this lowers the client's version to the engine's. bollard 0.21 leaves
/// the version out of its request paths, bollard 0.22 puts it in. An engine that does not state
/// its API version keeps the client as it is.
pub async fn negotiate(docker: Docker) -> Result<Docker, bollard::errors::Error> {
    match docker.clone().negotiate_version().await {
        Ok(negotiated) => Ok(negotiated),
        Err(bollard::errors::Error::APIVersionParseError {}) => Ok(docker),
        Err(e) => Err(e),
    }
}

/// Text for a failed first request to `endpoint`. A unix socket that is missing, refuses or
/// denies access gets a plain explanation (see [`local::explain`]); anything else keeps the
/// engine's message.
pub fn connect_error(endpoint: &Endpoint, e: &bollard::errors::Error) -> String {
    match endpoint {
        Endpoint::Unix(path) => unix_error(path, e),
        _ => super::backend::err_text(e),
    }
}

fn unix_error(path: &str, e: &bollard::errors::Error) -> String {
    let kind = match e {
        // bollard checks that the socket exists before it builds a client.
        bollard::errors::Error::SocketNotFoundError(_) => Some(std::io::ErrorKind::NotFound),
        other => local::io_kind(other),
    };
    kind.and_then(|k| local::explain(path, k)).unwrap_or_else(|| super::backend::err_text(e))
}

fn plain(docker: Docker) -> Connection {
    Connection { docker, ssh_tunnel: None }
}

#[cfg(windows)]
fn connect_named_pipe(path: &str) -> Result<Docker, String> {
    Docker::connect_with_named_pipe(path, API_TIMEOUT_SECS, API_DEFAULT_VERSION).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn connect_named_pipe(_path: &str) -> Result<Docker, String> {
    Err("named pipes are only available on Windows".into())
}

#[cfg(unix)]
fn connect_unix(path: &str) -> Result<Docker, String> {
    Docker::connect_with_unix(path, API_TIMEOUT_SECS, API_DEFAULT_VERSION).map_err(|e| unix_error(path, &e))
}

#[cfg(not(unix))]
fn connect_unix(_path: &str) -> Result<Docker, String> {
    Err("unix sockets are not available on this platform".into())
}

fn connect_ssh(host: &str, user: Option<&str>, port: Option<u16>) -> Result<Connection, String> {
    let local_port = free_local_port()?;
    let args = ssh_args(host, user, port, local_port);
    let mut command = Command::new(ssh_program());
    command.args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    crate::platform::hide_console(&mut command);
    let child = command.spawn().map_err(|e| format!("could not start ssh: {e}"))?;
    // Owning the tunnel now means a failed wait below still kills the process.
    let mut tunnel = SshTunnel { child, local_port };
    wait_for_port(&mut tunnel)?;
    let docker = Docker::connect_with_http(&format!("http://127.0.0.1:{local_port}"), API_TIMEOUT_SECS, API_DEFAULT_VERSION)
        .map_err(|e| e.to_string())?;
    Ok(Connection { docker, ssh_tunnel: Some(tunnel) })
}

fn ssh_program() -> &'static str {
    "ssh"
}

/// Waits until the tunnel's local port accepts connections, or ssh exits.
fn wait_for_port(tunnel: &mut SshTunnel) -> Result<(), String> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, tunnel.local_port));
    let deadline = Instant::now() + TUNNEL_WAIT;
    loop {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
            return Ok(());
        }
        if let Ok(Some(status)) = tunnel.child.try_wait() {
            return Err(format!("ssh exited before the tunnel opened ({status}); key or agent authentication is required"));
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for the ssh tunnel".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A local port that was free when asked for.
fn free_local_port() -> Result<u16, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| format!("no free local port: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    Ok(port)
}

/// Arguments for the tunnel process. `BatchMode` means keys or an agent only; ssh never prompts.
pub fn ssh_args(host: &str, user: Option<&str>, port: Option<u16>, local_port: u16) -> Vec<String> {
    let mut args = vec![
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "ExitOnForwardFailure=yes".to_string(),
        "-N".to_string(),
        "-L".to_string(),
        format!("127.0.0.1:{local_port}:{REMOTE_SOCKET}"),
    ];
    if let Some(p) = port {
        args.push("-p".to_string());
        args.push(p.to_string());
    }
    args.push(match user {
        Some(u) => format!("{u}@{host}"),
        None => host.to_string(),
    });
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_args_with_user_and_port() {
        let args = ssh_args("nas", Some("marc"), Some(2222), 40123);
        assert_eq!(
            args,
            [
                "-o",
                "BatchMode=yes",
                "-o",
                "ExitOnForwardFailure=yes",
                "-N",
                "-L",
                "127.0.0.1:40123:/var/run/docker.sock",
                "-p",
                "2222",
                "marc@nas",
            ]
        );
    }

    #[test]
    fn ssh_args_minimal() {
        let args = ssh_args("box", None, None, 1);
        assert_eq!(args.last().map(String::as_str), Some("box"));
        assert!(!args.iter().any(|a| a == "-p"));
        assert!(args.iter().any(|a| a == "127.0.0.1:1:/var/run/docker.sock"));
    }

    /// A real ping over a socket that is missing, then present but closed to this user.
    #[cfg(unix)]
    #[test]
    fn unix_socket_failures_are_explained() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tmop-docker-client-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("docker.sock");
        let path_s = path.to_string_lossy().into_owned();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let ping = |ep: &Endpoint| {
            let conn = connect(ep)?;
            rt.block_on(conn.docker.ping()).map(|_| ()).map_err(|e| connect_error(ep, &e))
        };
        let ep = Endpoint::Unix(path_s.clone());
        let err = ping(&ep).unwrap_err();
        assert_eq!(err, format!("no Docker socket at {path_s}: is Docker running?"));
        // A socket file nobody listens on (a stopped engine).
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        let err = ping(&ep).unwrap_err();
        assert_eq!(err, format!("nothing answers on {path_s}: is Docker running?"));
        std::fs::remove_file(&path).unwrap();
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            let err = ping(&ep).unwrap_err();
            assert!(err.starts_with(&format!("permission denied on {path_s}")), "{err}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fake engine on a local TCP port that speaks API 1.41 at most and, like dockerd, refuses
    /// any request whose path names a newer version. Answers `/version` and `/_ping`.
    async fn old_engine(listener: tokio::net::TcpListener) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match sock.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            let head = String::from_utf8_lossy(&buf);
            let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
            let (version, rest) = match path.strip_prefix("/v").and_then(|p| p.split_once('/')) {
                Some((v, rest)) => (Some(v.to_string()), format!("/{rest}")),
                None => (None, path.clone()),
            };
            let too_new = version.as_deref().is_some_and(|v| {
                let (major, minor) = v.split_once('.').unwrap_or((v, "0"));
                (major.parse::<u32>().unwrap_or(0), minor.parse::<u32>().unwrap_or(0)) > (1, 41)
            });
            let (status, body) = if too_new {
                let v = version.unwrap_or_default();
                ("400 Bad Request", format!(r#"{{"message":"client version {v} is too new. Maximum supported API version is 1.41"}}"#))
            } else if rest == "/version" {
                ("200 OK", r#"{"Version":"20.10.24","ApiVersion":"1.41","MinAPIVersion":"1.12","Os":"linux"}"#.to_string())
            } else if rest == "/_ping" {
                ("200 OK", "OK".to_string())
            } else {
                ("404 Not Found", r#"{"message":"page not found"}"#.to_string())
            };
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(reply.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    }

    /// An engine older than bollard's API version still answers once the version is negotiated
    /// (bollard 0.22 names its version in every request path; #264).
    #[test]
    fn an_older_engine_answers_after_negotiation() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(old_engine(listener));
            let conn = connect(&Endpoint::Tcp { host: format!("127.0.0.1:{port}"), tls: None }).unwrap();
            let docker = negotiate(conn.docker).await.expect("negotiate with an API 1.41 engine");
            let v = docker.client_version();
            assert!((v.major_version, v.minor_version) <= (1, 41), "client stays at {v}");
            docker.ping().await.expect("ping after negotiation");
        });
    }

    #[test]
    fn free_port_is_nonzero() {
        assert_ne!(free_local_port().unwrap(), 0);
    }

    #[test]
    fn tls_hosts_are_refused_without_ssl_support() {
        let ep = Endpoint::Tcp {
            host: "h:2376".into(),
            tls: Some(super::super::context::TlsFiles {
                ca: "ca".into(),
                cert: "cert".into(),
                key: "key".into(),
                skip_verify: false,
            }),
        };
        assert!(connect(&ep).is_err());
    }
}
