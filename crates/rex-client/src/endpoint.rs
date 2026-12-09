//! Where a Rex server lives and how to open a byte stream to it.
//!
//! A Rex server speaks HTTP (upgraded to WebSocket) on a Unix socket, on a
//! named pipe on Windows, or behind SSH on another machine. Every WebSocket the
//! client opens (one control connection plus one data connection per visible
//! terminal) needs its own byte stream, so a [`Connector`] can be asked for as
//! many streams as needed.
//!
//! For SSH the client first runs `rex server start --json` on the remote
//! machine to find (and if needed start) the server and learn its socket
//! path, then reaches that socket with
//! `ssh -W <socket>`, which forwards the SSH session's stdin/stdout to the
//! remote Unix socket. Nothing listens locally, so other users of the Windows
//! machine can't borrow the connection.
//!
//! A server can also be reached over TCP (Rex's port is 7297): its own
//! listeners (`tailnet://`, `--tailscale`, `http://` with
//! `--allow-anonymous`), or Tailscale Serve forwarding to a `tailnet-serve://`
//! socket, which is usually HTTPS. Like the `rex` CLI, an address with a port,
//! such as `studio:7297`, means TCP, never SSH; OpenRex tries TLS first and
//! falls back to plain HTTP when the server doesn't speak TLS.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader, ReadBuf};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::OnceCell;

/// A bidirectional byte stream to a Rex server.
pub trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> AsyncStream for T {}

/// A boxed [`AsyncStream`].
pub type BoxedStream = Box<dyn AsyncStream>;

/// The address of a Rex server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Endpoint {
    /// A local Unix socket, written `unix:///path/to/server.sock`.
    Unix(PathBuf),
    /// A local Windows named pipe, written `npipe:////./pipe/<name>` or
    /// `\\.\pipe\<name>`.
    NamedPipe(String),
    /// A server on another machine reached over SSH, written
    /// `ssh://[user@]host[:port]`, or just `[user@]host` (an alias from
    /// `~/.ssh/config` works too).
    Ssh(SshDestination),
    /// A server reached over TCP, written `host:port` or `[ipv6]:port`
    /// (TLS if the server speaks it, else plain), `https://host[:port]` or
    /// `wss://…` (TLS), or `http://host:port`, `ws://…`, `tcp://…` (plain).
    Tcp { host: String, port: u16, tls: Tls },
}

/// Whether a TCP connection uses TLS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tls {
    /// Try TLS, and use plain HTTP if the server doesn't speak TLS.
    Auto,
    On,
    Off,
}

/// Rex's TCP port.
pub const DEFAULT_TCP_PORT: u16 = 7297;

fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

/// Split `host:port` or `[ipv6]:port` when the port is a number.
fn split_host_port(s: &str) -> Option<(String, u16)> {
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (h, p) = rest.split_once("]:")?;
        (h, p)
    } else {
        let (h, p) = s.rsplit_once(':')?;
        if h.contains(':') {
            return None; // an IPv6 address needs brackets
        }
        (h, p)
    };
    if host.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((host.to_string(), port.parse().ok().filter(|&p| p != 0)?))
}

/// An SSH destination, kept in the `ssh://` URI form that OpenSSH accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshDestination {
    /// `ssh://[user@]host[:port]`
    pub uri: String,
}

impl SshDestination {
    /// The host part, for display.
    pub fn display_host(&self) -> &str {
        self.uri.trim_start_matches("ssh://")
    }
}

/// Error parsing an endpoint string.
#[derive(Debug, thiserror::Error)]
#[error("invalid Rex server address {0:?}")]
pub struct ParseEndpointError(String);

impl std::str::FromStr for Endpoint {
    type Err = ParseEndpointError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s.is_empty() {
            return Err(ParseEndpointError(s.into()));
        }
        if let Some(path) = s.strip_prefix("unix://") {
            if path.is_empty() {
                return Err(ParseEndpointError(s.into()));
            }
            return Ok(Endpoint::Unix(PathBuf::from(path)));
        }
        if let Some(rest) = s.strip_prefix("npipe://") {
            // npipe:////./pipe/name -> \\.\pipe\name
            let rest = rest.trim_start_matches('/');
            let name = rest
                .strip_prefix("./pipe/")
                .ok_or_else(|| ParseEndpointError(s.into()))?;
            return Ok(Endpoint::NamedPipe(format!(r"\\.\pipe\{name}")));
        }
        if s.starts_with(r"\\.\pipe\") {
            return Ok(Endpoint::NamedPipe(s.to_string()));
        }
        if let Some(rest) = s.strip_prefix("ssh://") {
            if rest.is_empty() || rest.contains('/') {
                return Err(ParseEndpointError(s.into()));
            }
            return Ok(Endpoint::Ssh(SshDestination { uri: s.to_string() }));
        }
        for (scheme, tls, default_port) in [
            ("https://", Tls::On, 443),
            ("wss://", Tls::On, 443),
            ("http://", Tls::Off, 80),
            ("ws://", Tls::Off, 80),
            ("tcp://", Tls::Off, DEFAULT_TCP_PORT),
        ] {
            let Some(rest) = s.strip_prefix(scheme) else { continue };
            // Ignore a path, such as a pasted https://host/ or …/api/control.
            let rest = rest.split('/').next().unwrap_or_default();
            if let Some((host, port)) = split_host_port(rest) {
                return Ok(Endpoint::Tcp { host, port, tls });
            }
            if !rest.is_empty() && !rest.contains([':', '@', '[']) {
                return Ok(Endpoint::Tcp { host: rest.into(), port: default_port, tls });
            }
            return Err(ParseEndpointError(s.into()));
        }
        if s.contains("://") || s.contains(char::is_whitespace) || s.starts_with('-') {
            return Err(ParseEndpointError(s.into()));
        }
        // As with `rex --server`, a value with a port is always an address.
        if let Some((host, port)) = split_host_port(s) {
            if host.contains('@') {
                // user@host:port: SSH on a non-default port needs ssh://.
                return Err(ParseEndpointError(s.into()));
            }
            return Ok(Endpoint::Tcp { host, port, tls: Tls::Auto });
        }
        if s.rsplit_once(':').is_some_and(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())) {
            return Err(ParseEndpointError(s.into())); // a bad port, such as 0
        }
        // A bare host, user@host, or ssh_config alias.
        Ok(Endpoint::Ssh(SshDestination {
            uri: format!("ssh://{s}"),
        }))
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Endpoint::Unix(p) => write!(f, "unix://{}", p.display()),
            Endpoint::NamedPipe(n) => {
                let name = n.trim_start_matches(r"\\.\pipe\");
                write!(f, "npipe:////./pipe/{name}")
            }
            Endpoint::Ssh(d) => f.write_str(&d.uri),
            Endpoint::Tcp { host, port, tls } => {
                f.write_str(match tls {
                    Tls::Auto => "",
                    Tls::On => "https://",
                    Tls::Off => "http://",
                })?;
                write!(f, "{}", host_port(host, *port))
            }
        }
    }
}

impl Endpoint {
    /// The endpoint of the Rex server on this machine: `REX_SERVER` if it's
    /// set, otherwise the primary endpoint `rex server status --json`
    /// reports (without starting a server). None if neither works.
    pub fn local_default() -> Option<Endpoint> {
        if let Ok(v) = std::env::var("REX_SERVER") {
            if let Ok(ep) = v.parse() {
                return Some(ep);
            }
        }
        let mut cmd = std::process::Command::new("rex");
        cmd.args(["--autostart=false", "server", "status", "--json"])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        // Don't hold up the launcher if rex hangs.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(cmd.output());
        });
        let out = rx.recv_timeout(std::time::Duration::from_secs(3)).ok()?.ok()?;
        parse_status_endpoint(&out.stdout)
    }
}

/// Options for reaching a server over SSH.
#[derive(Clone, Debug)]
pub struct SshOptions {
    /// The ssh program, `ssh` by default (on Windows this finds the OpenSSH
    /// client that ships with the OS).
    pub program: String,
    /// Extra arguments placed before the destination, such as `-i key`.
    pub extra_args: Vec<String>,
    /// Pass `-o BatchMode=yes`, so ssh fails instead of prompting. A GUI app
    /// has no terminal for ssh to prompt on, so this is the default.
    pub batch_mode: bool,
    /// The command that runs `rex` on the remote machine.
    pub remote_rex: String,
    /// Start the remote server if it isn't running.
    pub autostart: bool,
    /// Skip discovery and use this socket path on the remote machine.
    pub remote_socket: Option<String>,
}

impl Default for SshOptions {
    fn default() -> Self {
        SshOptions {
            program: "ssh".into(),
            extra_args: Vec::new(),
            batch_mode: true,
            remote_rex: "rex".into(),
            autostart: true,
            remote_socket: None,
        }
    }
}

/// Errors from opening a stream.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("ssh failed: {0}")]
    Ssh(String),
    #[error("the remote Rex server didn't report a socket: {0}")]
    Discovery(String),
    #[error("{0} isn't supported on this platform")]
    Unsupported(String),
}

/// Opens byte streams to one Rex server.
pub struct Connector {
    endpoint: Endpoint,
    ssh: SshOptions,
    remote_socket: OnceCell<String>,
    /// The last lines ssh wrote to stderr, for error messages.
    ssh_stderr: Arc<Mutex<Vec<String>>>,
    /// For [`Tls::Auto`]: whether the server turned out to speak TLS.
    tls_found: std::sync::OnceLock<bool>,
}

impl fmt::Debug for Connector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connector")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl Connector {
    pub fn new(endpoint: Endpoint) -> Self {
        Self::with_ssh_options(endpoint, SshOptions::default())
    }

    pub fn with_ssh_options(endpoint: Endpoint, ssh: SshOptions) -> Self {
        let remote_socket = OnceCell::new();
        if let Some(sock) = &ssh.remote_socket {
            let _ = remote_socket.set(sock.clone());
        }
        Connector {
            endpoint,
            ssh,
            remote_socket,
            ssh_stderr: Arc::default(),
            tls_found: std::sync::OnceLock::new(),
        }
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// The host to name in HTTP requests: the server's own address over TCP;
    /// over a local socket or SSH forward any name works.
    pub fn http_authority(&self) -> String {
        match &self.endpoint {
            Endpoint::Tcp { host, port, .. } => host_port(host, *port),
            _ => "localhost".into(),
        }
    }

    /// Open a new byte stream to the server.
    pub async fn connect(&self) -> Result<BoxedStream, ConnectError> {
        match &self.endpoint {
            Endpoint::Unix(path) => {
                #[cfg(unix)]
                {
                    let s = tokio::net::UnixStream::connect(path).await?;
                    Ok(Box::new(s))
                }
                #[cfg(not(unix))]
                {
                    let _ = path;
                    Err(ConnectError::Unsupported("unix sockets".into()))
                }
            }
            Endpoint::NamedPipe(name) => {
                #[cfg(windows)]
                {
                    Ok(Box::new(open_named_pipe(name).await?))
                }
                #[cfg(not(windows))]
                {
                    let _ = name;
                    Err(ConnectError::Unsupported("named pipes".into()))
                }
            }
            Endpoint::Ssh(dest) => {
                let socket = self
                    .remote_socket
                    .get_or_try_init(|| self.discover_remote_socket(dest))
                    .await?
                    .clone();
                self.ssh_stdio_forward(dest, &socket).await
            }
            Endpoint::Tcp { host, port, tls } => {
                let use_tls = match tls {
                    Tls::On => true,
                    Tls::Off => false,
                    Tls::Auto => match self.tls_found.get() {
                        Some(&found) => found,
                        None => {
                            let tcp = self.tcp_connect(host, *port).await?;
                            return match tls::wrap(tcp, host).await {
                                Ok(s) => {
                                    let _ = self.tls_found.set(true);
                                    Ok(s)
                                }
                                Err(e) if tls::not_tls(&e) => {
                                    tracing::debug!("{}: no TLS ({e}); using plain HTTP", self.endpoint);
                                    let _ = self.tls_found.set(false);
                                    Ok(Box::new(self.tcp_connect(host, *port).await?))
                                }
                                Err(e) => Err(tls::explain(e, host).into()),
                            };
                        }
                    },
                };
                let tcp = self.tcp_connect(host, *port).await?;
                if use_tls {
                    tls::wrap(tcp, host).await.map_err(|e| tls::explain(e, host).into())
                } else {
                    Ok(Box::new(tcp))
                }
            }
        }
    }

    async fn tcp_connect(&self, host: &str, port: u16) -> io::Result<tokio::net::TcpStream> {
        let s = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tokio::net::TcpStream::connect((host, port)),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, format!("timed out connecting to {}", self.endpoint)))?
        .map_err(|e| io::Error::new(e.kind(), format!("couldn't connect to {}: {e}", self.endpoint)))?;
        let _ = s.set_nodelay(true);
        Ok(s)
    }

    fn base_ssh_command(&self) -> Command {
        let mut cmd = Command::new(&self.ssh.program);
        cmd.arg("-T");
        if self.ssh.batch_mode {
            cmd.args(["-o", "BatchMode=yes"]);
        }
        cmd.args([
            "-o",
            "ForwardAgent=no",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=5",
        ]);
        cmd.args(&self.ssh.extra_args);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            // Don't flash a console window for each ssh.exe.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    /// Run `rex server start --json` (or `status`) remotely and pull out the
    /// server's primary Unix socket.
    async fn discover_remote_socket(&self, dest: &SshDestination) -> Result<String, ConnectError> {
        let sub = if self.ssh.autostart { "start" } else { "status" };
        // Commands over ssh run in a non-login shell, whose PATH often lacks
        // the user's own directories; run rex from a login shell instead, so
        // it's found wherever the user's profile puts it. (Set remote_rex to
        // a full path to skip that.) `sh -c` first, so this works whatever
        // the user's shell is.
        let remote = format!(
            "sh -c 'exec \"${{SHELL:-sh}}\" -l -c \"exec {} server {} --json\"'",
            self.ssh.remote_rex, sub
        );
        let mut cmd = self.base_ssh_command();
        cmd.arg("--").arg(&dest.uri).arg(remote);
        cmd.stdin(Stdio::null());
        tracing::debug!(?cmd, "discovering remote Rex server");
        let out = cmd.output().await?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(ConnectError::Ssh(format!(
                "{} ({})",
                stderr.trim(),
                out.status
            )));
        }
        parse_server_status(&out.stdout)
    }

    async fn ssh_stdio_forward(
        &self,
        dest: &SshDestination,
        socket: &str,
    ) -> Result<BoxedStream, ConnectError> {
        let mut cmd = self.base_ssh_command();
        cmd.arg("-W").arg(socket).arg("--").arg(&dest.uri);
        tracing::debug!(?cmd, "opening ssh stdio forward");
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        if let Some(stderr) = child.stderr.take() {
            let sink = self.ssh_stderr.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "rex_client::ssh", "{line}");
                    let mut v = sink.lock().unwrap();
                    v.push(line);
                    let excess = v.len().saturating_sub(20);
                    v.drain(..excess);
                }
            });
        }
        Ok(Box::new(ChildStream {
            _child: child,
            stdin,
            stdout,
        }))
    }

    /// What ssh last wrote to stderr, to explain a failed connection.
    pub fn ssh_diagnostics(&self) -> Option<String> {
        let v = self.ssh_stderr.lock().unwrap();
        if v.is_empty() {
            None
        } else {
            Some(v.join("\n"))
        }
    }
}

/// The primary endpoint in `rex server status --json` output, of any
/// transport this client can use.
pub fn parse_status_endpoint(stdout: &[u8]) -> Option<Endpoint> {
    let text = String::from_utf8_lossy(stdout);
    let v: serde_json::Value = serde_json::Deserializer::from_str(&text[text.find('{')?..])
        .into_iter()
        .next()?
        .ok()?;
    let primary = v
        .get("listeners")
        .and_then(|l| l.as_array())
        .and_then(|ls| ls.iter().find(|l| l.get("primary").and_then(|p| p.as_bool()) == Some(true)))
        .and_then(|l| l.get("endpoint"))
        .and_then(|e| e.as_str());
    primary
        .into_iter()
        .chain(v.get("endpoint").and_then(|e| e.as_str()))
        .find_map(|e| e.parse().ok())
}

/// Extract the primary Unix socket from `rex server status --json` output.
pub fn parse_server_status(stdout: &[u8]) -> Result<String, ConnectError> {
    let text = String::from_utf8_lossy(stdout);
    // The JSON object may be preceded by a login banner; find the object.
    let start = text
        .find('{')
        .ok_or_else(|| ConnectError::Discovery(text.trim().to_string()))?;
    let v: serde_json::Value = serde_json::Deserializer::from_str(&text[start..])
        .into_iter()
        .next()
        .ok_or_else(|| ConnectError::Discovery("empty output".into()))?
        .map_err(|e| ConnectError::Discovery(e.to_string()))?;

    let from_endpoint = |s: &str| -> Option<String> { s.strip_prefix("unix://").map(str::to_string) };

    if let Some(listeners) = v.get("listeners").and_then(|l| l.as_array()) {
        for l in listeners {
            let primary = l.get("primary").and_then(|p| p.as_bool()).unwrap_or(false);
            let transport = l.get("transport").and_then(|t| t.as_str()).unwrap_or("");
            if primary && transport == "unix" {
                if let Some(p) = l
                    .get("endpoint")
                    .and_then(|e| e.as_str())
                    .and_then(from_endpoint)
                {
                    return Ok(p);
                }
            }
        }
    }
    if let Some(p) = v.get("endpoint").and_then(|e| e.as_str()).and_then(from_endpoint) {
        return Ok(p);
    }
    Err(ConnectError::Discovery(format!(
        "no unix endpoint in server status: {}",
        v.get("endpoint").map(|e| e.to_string()).unwrap_or_default()
    )))
}

/// A child process's stdin and stdout as one stream. Dropping it kills the
/// process.
struct ChildStream {
    _child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

impl AsyncRead for ChildStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdout).poll_read(cx, buf)
    }
}

impl AsyncWrite for ChildStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stdin).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_shutdown(cx)
    }
}

#[cfg(windows)]
async fn open_named_pipe(
    name: &str,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;
    const ERROR_PIPE_BUSY: i32 = 231;
    loop {
        match ClientOptions::new().open(name) {
            Ok(c) => return Ok(c),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

mod tls {
    use std::io;
    use std::sync::{Arc, OnceLock};

    use tokio_rustls::TlsConnector;
    use tokio_rustls::rustls::{self, ClientConfig, RootCertStore, pki_types::ServerName};

    use super::BoxedStream;

    fn config() -> Arc<ClientConfig> {
        static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
        CONFIG
            .get_or_init(|| {
                // The system's trusted roots (the Windows certificate store,
                // or SSL_CERT_FILE), plus Mozilla's in case those are missing.
                let mut roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                let native = rustls_native_certs::load_native_certs();
                let (added, _) = roots.add_parsable_certificates(native.certs);
                tracing::debug!("TLS: {added} system roots, {} load errors", native.errors.len());
                // ring cross-compiles to Windows with only a C compiler;
                // aws-lc-rs (with post-quantum key exchange) needs CMake and NASM.
                #[allow(deprecated)]
                let provider = Arc::new(rustls::crypto::ring::default_provider());
                let mut c = ClientConfig::builder_with_provider(provider)
                    .with_safe_default_protocol_versions()
                    .expect("TLS versions")
                    .with_root_certificates(roots)
                    .with_no_client_auth();
                // WebSockets need HTTP/1.1.
                c.alpn_protocols = vec![b"http/1.1".to_vec()];
                Arc::new(c)
            })
            .clone()
    }

    pub async fn wrap(tcp: tokio::net::TcpStream, host: &str) -> io::Result<BoxedStream> {
        let name = ServerName::try_from(host.to_string())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let s = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            TlsConnector::from(config()).connect(name, tcp),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "timed out in the TLS handshake"))??;
        Ok(Box::new(s))
    }

    fn rustls_error(e: &io::Error) -> Option<&rustls::Error> {
        e.get_ref()?.downcast_ref::<rustls::Error>()
    }

    /// Whether the handshake failed because the server isn't speaking TLS
    /// (a plain HTTP server answers a ClientHello with an HTTP error or
    /// hangs up), as opposed to a TLS problem such as a bad certificate.
    pub fn not_tls(e: &io::Error) -> bool {
        match rustls_error(e) {
            Some(rustls::Error::InvalidMessage(_)) => true,
            Some(_) => false,
            None => matches!(
                e.kind(),
                io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
            ),
        }
    }

    pub fn explain(e: io::Error, host: &str) -> io::Error {
        use rustls::CertificateError as C;
        let hint = match rustls_error(&e) {
            Some(rustls::Error::InvalidCertificate(C::NotValidForName | C::NotValidForNameContext { .. })) => {
                " The certificate is for another name. Tailscale Serve's certificate names the \
                 machine's full name, such as box.your-tailnet.ts.net, so use that."
                    .to_string()
            }
            Some(rustls::Error::InvalidCertificate(_)) => {
                " The certificate isn't trusted by this computer.".to_string()
            }
            _ if not_tls(&e) => " The server doesn't seem to speak TLS; try http:// instead.".to_string(),
            _ => String::new(),
        };
        io::Error::new(e.kind(), format!("TLS with {host} failed: {e}.{hint}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_endpoints() {
        assert_eq!(
            "unix:///run/rex/server.sock".parse::<Endpoint>().unwrap(),
            Endpoint::Unix("/run/rex/server.sock".into())
        );
        assert_eq!(
            "npipe:////./pipe/rex-server".parse::<Endpoint>().unwrap(),
            Endpoint::NamedPipe(r"\\.\pipe\rex-server".into())
        );
        assert_eq!(
            "ssh://bob@example.com:2222".parse::<Endpoint>().unwrap(),
            Endpoint::Ssh(SshDestination {
                uri: "ssh://bob@example.com:2222".into()
            })
        );
        assert_eq!(
            "devbox".parse::<Endpoint>().unwrap(),
            Endpoint::Ssh(SshDestination {
                uri: "ssh://devbox".into()
            })
        );
        let tcp = |h: &str, p, tls| Endpoint::Tcp { host: h.into(), port: p, tls };
        let ep = |s: &str| s.parse::<Endpoint>().unwrap();
        assert_eq!(ep("studio:7297"), tcp("studio", 7297, Tls::Auto));
        assert_eq!(ep("100.64.1.2:7297"), tcp("100.64.1.2", 7297, Tls::Auto));
        assert_eq!(ep("[fd7a::1]:7297"), tcp("fd7a::1", 7297, Tls::Auto));
        assert_eq!(ep("tcp://studio"), tcp("studio", 7297, Tls::Off));
        assert_eq!(ep("https://box.tail1.ts.net"), tcp("box.tail1.ts.net", 443, Tls::On));
        assert_eq!(ep("https://box.tail1.ts.net:7297/"), tcp("box.tail1.ts.net", 7297, Tls::On));
        assert_eq!(ep("wss://box:7297/api/control"), tcp("box", 7297, Tls::On));
        assert_eq!(ep("http://127.0.0.1:7297"), tcp("127.0.0.1", 7297, Tls::Off));
        assert_eq!(tcp("fd7a::1", 7297, Tls::Auto).to_string(), "[fd7a::1]:7297");
        assert_eq!(tcp("box", 7297, Tls::On).to_string(), "https://box:7297");
        for s in ["studio:7297", "https://box.ts.net:7297", "http://h:1"] {
            assert_eq!(ep(&ep(s).to_string()), ep(s), "{s} round-trips");
        }
        assert!("bob@studio:22".parse::<Endpoint>().is_err());
        assert!("studio:0".parse::<Endpoint>().is_err());
        assert!("-oProxyCommand=x".parse::<Endpoint>().is_err());
        assert!("ssh://host/path".parse::<Endpoint>().is_err());
        assert!("ftp://x".parse::<Endpoint>().is_err());
        assert_eq!(
            Endpoint::NamedPipe(r"\\.\pipe\rex".into()).to_string(),
            "npipe:////./pipe/rex"
        );
    }

    #[test]
    fn parses_server_status() {
        let out = br#"Welcome to host!
{"endpoint":"unix:///run/rex/server.sock","listeners":[
 {"endpoint":"login-server:///run/rex/login-server.sock","transport":"unix"},
 {"endpoint":"unix:///home/u/.rex/server.sock","transport":"unix","primary":true}]}
"#;
        assert_eq!(parse_server_status(out).unwrap(), "/home/u/.rex/server.sock");
        let out = br#"{"endpoint":"unix:///tmp/rex.sock"}"#;
        assert_eq!(parse_server_status(out).unwrap(), "/tmp/rex.sock");
        assert!(parse_server_status(b"rex: command not found").is_err());
        assert_eq!(
            parse_status_endpoint(br#"{"endpoint":"unix:///a.sock","listeners":[{"endpoint":"unix:///b.sock","primary":true}]}"#),
            Some(Endpoint::Unix("/b.sock".into()))
        );
        assert_eq!(parse_status_endpoint(b"Error: not running"), None);
    }
}
